//! Pure-geometric wall bridging, strip interior-overlap pruning, and gridline-overhang
//! filtering for semantic room extraction (Issue #203).
//!
//! Strictly domain-lexicon-free (ZERO CJK/EN strings, ZERO production `.unwrap()`).
//! All geometric thresholds derive from `RoomClosureRules` (physical mm) and Euclidean
//! rigid-motion-invariant predicates (`dist_pt_seg`, dot products, interior point sampling).

use crate::scene_ir::point_in_polygon;
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use std::collections::{HashMap, HashSet};

/// Normalized wall-candidate segment carrying entity provenance for evidence traceability.
#[derive(Clone)]
pub(crate) struct RawSeg {
    pub scene_row: Option<usize>,
    pub a: [f64; 2],
    pub b: [f64; 2],
    pub layer: String,
    pub handle_hex: String,
    pub lineweight_mm: Option<f64>,
    pub in_small_repeated_block: bool,
    pub is_wall_layer: bool,
    pub from_line: bool,
    pub curved_wall: bool,
}

/// Pure CAD-property stroke-weight clustering for single-line walls when no explicit wall
/// layers are available (e.g., 0-layer drawings or lexicon-ablated mode).
///
/// When candidate segments span distinct CAD lineweights (`max_lw >= 0.30 mm`, `min_lw <= 0.18 mm`,
/// and `max_lw / min_lw >= 2.0`), walls are drafted in the heavy pen class (`>= 0.65 * max_lw`)
/// while interior furniture/fixtures use light pens. Returns `Some(heavy_indices)` when such a
/// bimodal pen split exists and keeps at least 3 segments; otherwise `None`.
pub(crate) fn cluster_heavy_lineweight_indices(
    cand_segs: &[RawSeg],
    sl_indices: &[usize],
) -> Option<Vec<usize>> {
    let mut min_lw = f64::INFINITY;
    let mut max_lw = 0.0_f64;
    let mut count_with_lw = 0usize;
    for &i in sl_indices {
        if let Some(lw) = cand_segs[i].lineweight_mm.filter(|v| v.is_finite() && *v > 0.0) {
            min_lw = min_lw.min(lw);
            max_lw = max_lw.max(lw);
            count_with_lw += 1;
        }
    }
    if count_with_lw < 4 || max_lw < 0.30 || min_lw > 0.18 || max_lw / min_lw.max(1e-6) < 2.0 {
        return None;
    }
    let thresh = max_lw * 0.65;
    let heavy: Vec<usize> = sl_indices
        .iter()
        .copied()
        .filter(|&i| {
            cand_segs[i]
                .lineweight_mm
                .is_some_and(|lw| lw.is_finite() && lw >= thresh)
        })
        .collect();
    (heavy.len() >= 3 && heavy.len() < sl_indices.len()).then_some(heavy)
}

/// Rotation-invariant opening hint (door leaf, window frame, INSERT, or decoded TArch opening).
#[derive(Clone)]
pub(crate) struct OpeningHint {
    pub bbox: [f64; 4],
    pub center: [f64; 2],
    pub radius: f64,
    pub seg: Option<([f64; 2], [f64; 2])>,
    pub span: Option<f64>,
}

/// Recover short piers only inside a run of double-line doorways (#1117).
/// A square pier alone gives no evidence of which pair of edges is the wall.
/// Both ends of the run must already be walls, with a complete jamb across
/// each side of every opening. Leave the actual bridging to the track pass.
pub(crate) fn door_piers(
    candidates: Vec<(usize, usize, WallStrip)>,
    walls: &[WallStrip],
    segs: &[RawSeg],
    door: std::ops::RangeInclusive<f64>,
    inv: f64,
) -> Vec<(usize, usize, WallStrip)> {
    if candidates.is_empty() || walls.len() < 2 {
        return Vec::new();
    }
    let key = |p: [f64; 2]| ((p[0] * inv).round() as i64, (p[1] * inv).round() as i64);
    // Index both endpoints of each jamb together. A rounded cell boundary
    // must not split a door when the entire drawing moves by a fraction of
    // the strip resolution. Check both directions of the same physical edge.
    let strokes = RTree::bulk_load(segs.iter()
        .filter(|s| s.is_wall_layer && !s.curved_wall && !s.in_small_repeated_block)
        .map(|s| [s.a[0], s.a[1], s.b[0], s.b[1]])
        .collect());
    let tol = inv.recip();
    let cap = |s: &WallStrip, t| {
        let p = |n: f64| [s.u[0] * t + s.n[0] * n, s.u[1] * t + s.n[1] * n];
        let a = p(s.n_min);
        let b = p(s.n_max);
        let covers = |q: [f64; 4]| {
            strokes.nearest_neighbor(q).is_some_and(|edge| {
                edge.iter().zip(q).map(|(v, w)| (v - w).powi(2)).sum::<f64>() <= tol * tol
            })
        };
        covers([a[0], a[1], b[0], b[1]]) || covers([b[0], b[1], a[0], a[1]])
    };

    // Use the same direction and offset resolution as wall tracks and strip
    // deduplication. Index only the two bounded strip lists, never all pairs.
    let track = |s: &WallStrip| (quant_dir(s.u), key([s.n_min, s.n_max]));
    let mut spans: Vec<_> = walls.iter().map(|s| (track(s), s, None)).collect();
    spans.extend(candidates.iter().enumerate().map(|(i, (_, _, s))| (track(s), s, Some(i))));
    spans.sort_unstable_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.t_min.total_cmp(&b.1.t_min))
            .then_with(|| a.1.t_max.total_cmp(&b.1.t_max))
            .then_with(|| a.2.is_some().cmp(&b.2.is_some()))
    });
    let mut keep = vec![false; candidates.len()];
    let mut anchor = None;
    for (k, &(track_id, s, candidate)) in spans.iter().enumerate() {
        if k > 0 {
            let (prior_id, prior, _) = spans[k - 1];
            // Coincident strokes are the same pier, not a negative-width
            // opening. Keep every copy so none can reappear as an island.
            if track_id == prior_id && key([s.t_min, s.t_max]) == key([prior.t_min, prior.t_max]) {
                continue;
            }
            if track_id != prior_id || !door.contains(&(s.t_min - prior.t_max))
                || !cap(prior, prior.t_max) || !cap(s, s.t_min)
            {
                anchor = None;
            }
        }
        if candidate.is_none() {
            if let Some(left) = anchor {
                for &(_, _, index) in &spans[left + 1..k] {
                    if let Some(i) = index {
                        keep[i] = true;
                    }
                }
            }
            anchor = Some(k);
        }
    }
    candidates.into_iter().zip(keep).filter_map(|(pier, yes)| yes.then_some(pier)).collect()
}

pub(crate) fn quant_dir(u: [f64; 2]) -> (i32, i32) {
    ((u[0] * 10_000.0).round() as i32, (u[1] * 10_000.0).round() as i32)
}

/// Axis-oriented double-line wall thickness strip (`u` tangent, `n` normal).
#[derive(Clone)]
pub(crate) struct WallStrip {
    pub source_pair: Option<[Option<usize>; 2]>,
    pub u: [f64; 2],
    pub n: [f64; 2],
    pub t_min: f64,
    pub t_max: f64,
    pub n_min: f64,
    pub n_max: f64,
}

impl WallStrip {
    pub(crate) fn geometry(&self) -> crate::area_evidence::StripGeometry {
        crate::area_evidence::StripGeometry {
            u: self.u,
            n: self.n,
            t_min: self.t_min,
            t_max: self.t_max,
            n_min: self.n_min,
            n_max: self.n_max,
        }
    }

    /// The overlap must span both straight wall faces, not just a sliver
    /// where longer, staggered lines pass one another.
    pub(crate) fn pier_faces(&self, a: &RawSeg, b: &RawSeg, inv: f64) -> bool {
        [a, b].iter().all(|s| {
            let len = (s.b[0] - s.a[0]).hypot(s.b[1] - s.a[1]);
            s.is_wall_layer && !s.curved_wall && !s.in_small_repeated_block
                && (len - (self.t_max - self.t_min)).abs() * inv <= 1.0
        })
    }

    /// True ONLY when this wall strip's interior genuinely penetrates the interior of `face_pts`
    /// (not merely tangent along the exterior perimeter of the room!).
    ///
    /// Samples 3 points along the strip centerline (`t = 0.25, 0.50, 0.75`) plus 2 slight normal
    /// offsets inside the strip width. An exterior boundary wall strip has its entire centerline
    /// `0.5 * wall_thick` OUTSIDE the room and is rejected cleanly without touching `FloatOverlay`.
    pub(crate) fn has_strict_interior_overlap(&self, face_pts: &[[f64; 2]]) -> bool {
        let n_mid = 0.5 * (self.n_min + self.n_max);
        let t_span = self.t_max - self.t_min;
        let n_span = (self.n_max - self.n_min).abs();
        let probes_t = [
            self.t_min + 0.5 * t_span,
            self.t_min + 0.25 * t_span,
            self.t_min + 0.75 * t_span,
        ];
        for t in probes_t {
            let p = [t * self.u[0] + n_mid * self.n[0], t * self.u[1] + n_mid * self.n[1]];
            if point_in_polygon(p[0], p[1], face_pts) {
                return true;
            }
        }
        if n_span > 0.0 {
            let t_mid = self.t_min + 0.5 * t_span;
            for frac in [0.25, 0.75] {
                let nv = self.n_min + frac * n_span;
                let p = [t_mid * self.u[0] + nv * self.n[0], t_mid * self.u[1] + nv * self.n[1]];
                if point_in_polygon(p[0], p[1], face_pts) {
                    return true;
                }
            }
        }
        false
    }
}

#[inline]
pub(crate) fn dist_pt_seg(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len2 = dx * dx + dy * dy;
    if len2 <= 1e-18 {
        return (p[0] - a[0]).hypot(p[1] - a[1]);
    }
    let t = (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len2).clamp(0.0, 1.0);
    let qx = a[0] + t * dx;
    let qy = a[1] + t * dy;
    (p[0] - qx).hypot(p[1] - qy)
}

/// Rotation-invariant check whether any column segment intersects or sits within `tol` of `(p0, p1)`.
pub(crate) fn has_col_seg_near(
    col_segs: &[([f64; 2], [f64; 2], Option<usize>)],
    col_seg_tree: &RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    p0: [f64; 2],
    p1: [f64; 2],
    tol: f64,
    broad_pad: f64,
) -> bool {
    let env = AABB::from_corners(
        [p0[0].min(p1[0]) - broad_pad, p0[1].min(p1[1]) - broad_pad],
        [p0[0].max(p1[0]) + broad_pad, p0[1].max(p1[1]) + broad_pad],
    );
    col_seg_tree.locate_in_envelope_intersecting(env).any(|nb| {
        let (ca, cb, _) = col_segs[nb.data];
        let cm = [0.5 * (ca[0] + cb[0]), 0.5 * (ca[1] + cb[1])];
        dist_pt_seg(ca, p0, p1) <= tol
            || dist_pt_seg(cb, p0, p1) <= tol
            || dist_pt_seg(cm, p0, p1) <= tol
            || dist_pt_seg(p0, ca, cb) <= tol
            || dist_pt_seg(p1, ca, cb) <= tol
    })
}

/// Rotation-invariant check whether an opening hint (door leaf, window frame, INSERT, or TArch
/// opening) corroborates a wall gap `(p0, p1)` of length `g`.
pub(crate) fn has_opening_hint_near(
    opening_hints: &[OpeningHint],
    opening_hint_tree: &RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    p0: [f64; 2],
    p1: [f64; 2],
    g: f64,
    w_max: f64,
) -> bool {
    if g <= 1e-6 {
        return false;
    }
    let ux = (p1[0] - p0[0]) / g;
    let uy = (p1[1] - p0[1]) / g;
    let mid = [0.5 * (p0[0] + p1[0]), 0.5 * (p0[1] + p1[1])];
    let reach = g * 0.55 + w_max;
    let broad_pad = reach.max(w_max * 1.5);
    let env = AABB::from_corners(
        [p0[0].min(p1[0]) - broad_pad, p0[1].min(p1[1]) - broad_pad],
        [p0[0].max(p1[0]) + broad_pad, p0[1].max(p1[1]) + broad_pad],
    );
    opening_hint_tree
        .locate_in_envelope_intersecting(env)
        .any(|nb| {
            let oh = &opening_hints[nb.data];
            if let Some(sp) = oh.span {
                if sp < g * 0.42 || sp > g * 1.45 {
                    return false;
                }
            }
            if let Some((sa, sb)) = oh.seg {
                let end_tol = w_max * 1.2;
                let da0 = (sa[0] - p0[0]).hypot(sa[1] - p0[1]);
                let da1 = (sa[0] - p1[0]).hypot(sa[1] - p1[1]);
                let db0 = (sb[0] - p0[0]).hypot(sb[1] - p0[1]);
                let db1 = (sb[0] - p1[0]).hypot(sb[1] - p1[1]);
                let (d_end, hinge, tip, at_p0) = [
                    (da0, sa, sb, true),
                    (da1, sa, sb, false),
                    (db0, sb, sa, true),
                    (db1, sb, sa, false),
                ]
                .into_iter()
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .unwrap_or((f64::INFINITY, sa, sb, true));
                if d_end > end_tol {
                    return false;
                }
                let d_mid = (oh.center[0] - mid[0]).hypot(oh.center[1] - mid[1]);
                if d_mid > reach + oh.radius {
                    return false;
                }
                // Orientation guard: a door leaf or window sill anchored at `p0` (or `p1`)
                // must project forward/orthogonally into the doorway gap (`<= 98°`), never
                // backward (`120°..180°`) into an adjacent room across a corner wall.
                let lx = tip[0] - hinge[0];
                let ly = tip[1] - hinge[1];
                let llen = lx.hypot(ly);
                if llen > 1e-6 {
                    let inward = if at_p0 { 1.0 } else { -1.0 };
                    let proj_cos = ((lx * ux + ly * uy) / llen) * inward;
                    if proj_cos < -0.15 {
                        return false;
                    }
                    let center_t = (oh.center[0] - p0[0]) * ux + (oh.center[1] - p0[1]) * uy;
                    let t_pad = g * 0.20 + w_max * 0.5;
                    if center_t < -t_pad || center_t > g + t_pad {
                        return false;
                    }
                }
                true
            } else {
                // Point-only opening hint (INSERT / decoded TArch opening): must project onto
                // the doorway span `[0..g]` and sit within wall-thickness clearance perpendicularly
                // (prevents an adjacent room's door block 500mm away from falsely bridging a corridor).
                let dx_c = oh.center[0] - p0[0];
                let dy_c = oh.center[1] - p0[1];
                let t_along = dx_c * ux + dy_c * uy;
                let d_perp = (dx_c * -uy + dy_c * ux).abs();
                let t_pad = w_max * 0.25;
                let perp_tol = (w_max * 0.75).max(oh.radius * 0.8);
                t_along >= -t_pad && t_along <= g + t_pad && d_perp <= perp_tol
            }
        })
}

/// Pure-geometric obstruction check (ZERO lexicons): returns `true` when candidate gap `(p0, p1)`
/// strictly crosses the interior of any non-parallel confirmed wall segment away from its own
/// endpoints (`end_margin < t * len < len - end_margin`).
///
/// A genuine doorway cuts through open air between facing jambs and never punches transversely
/// through a solid perpendicular corridor wall (which otherwise chops open corridors at aligned
/// cross-wall partitions and open L/T junctions).
pub(crate) fn gap_crosses_confirmed_wall(
    p0: [f64; 2],
    p1: [f64; 2],
    cand_segs: &[RawSeg],
    confirmed_wall: &[bool],
    seg_dirs: &[Option<([f64; 2], [f64; 2], f64)>],
    seg_tree: &RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    end_margin: f64,
) -> bool {
    let dx = p1[0] - p0[0];
    let dy = p1[1] - p0[1];
    let len = dx.hypot(dy);
    if !len.is_finite() || len <= end_margin * 2.0 {
        return false;
    }
    let ux = dx / len;
    let uy = dy / len;
    let pad = end_margin * 0.5;
    let env = AABB::from_corners(
        [p0[0].min(p1[0]) - pad, p0[1].min(p1[1]) - pad],
        [p0[0].max(p1[0]) + pad, p0[1].max(p1[1]) + pad],
    );
    seg_tree.locate_in_envelope_intersecting(env).any(|nb| {
        let k = nb.data;
        if !confirmed_wall[k] {
            return false;
        }
        let Some((uk, _, klen)) = seg_dirs[k] else {
            return false;
        };
        if (ux * uk[0] + uy * uk[1]).abs() > 0.70 {
            return false;
        }
        let sk = &cand_segs[k];
        let sx = sk.b[0] - sk.a[0];
        let sy = sk.b[1] - sk.a[1];
        let denom = dx * sy - dy * sx;
        if denom.abs() <= 1e-10 {
            return false;
        }
        let qpx = sk.a[0] - p0[0];
        let qpy = sk.a[1] - p0[1];
        let t_gap = (qpx * sy - qpy * sx) / denom;
        let u_seg = (qpx * dy - qpy * dx) / denom;
        t_gap * len > end_margin
            && (1.0 - t_gap) * len > end_margin
            && u_seg * klen > end_margin
            && (1.0 - u_seg) * klen > end_margin
    })
}

/// Pure-geometric Tier-3 door-leaf & window-sill detector (ZERO lexicons).
///
/// Recovers opening hints on drawings whose door/window layers carry non-English/arbitrary names
/// or when `MAIYULAO_DISABLE_DOMAIN_LEXICONS=1`:
/// 1. **Swinging door leaf**: non-wall `LINE` (`len ∈ [0.45*g_min, 1.25*g_max]`) with one end
///    anchored at a confirmed wall/jamb endpoint at a `20°..90°` swing angle (`|dot| <= 0.94`)
///    and its free tip floating in open room space (touching neither a confirmed wall nor a
///    perpendicular line on its own layer).
/// 2. **Window sill / threshold frame**: non-wall `LINE` whose both ends anchor collinearly
///    (`|dot| >= 0.97`) to confirmed wall endpoints across a doorway/window opening.
#[allow(clippy::too_many_arguments)]
pub(crate) fn detect_geometric_opening_hints(
    leaf_cands: &[([f64; 2], [f64; 2], String)],
    wall_layers: &std::collections::HashSet<String>,
    cand_segs: &[RawSeg],
    confirmed_wall: &[bool],
    is_jamb_cap: &[bool],
    seg_dirs: &[Option<([f64; 2], [f64; 2], f64)>],
    seg_tree: &RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    g_min: f64,
    g_max: f64,
    jamb_snap: f64,
) -> Vec<OpeningHint> {
    const MAX_GEO_LEAF_CANDS: usize = 12_000;
    let min_l = g_min * 0.45;
    let max_l = g_max * 1.25;
    let allow_layer0 = wall_layers.len() == 1 && wall_layers.contains("0");

    let mut named_eligible: Vec<([f64; 2], [f64; 2], String, f64, [f64; 2])> = Vec::new();
    let mut layer0_eligible: Vec<([f64; 2], [f64; 2], String, f64, [f64; 2])> = Vec::new();
    for (a, b, ly) in leaf_cands {
        let lk = ly.to_ascii_lowercase();
        if !allow_layer0 && wall_layers.contains(&lk) {
            continue;
        }
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let len = dx.hypot(dy);
        if !len.is_finite() || len < min_l || len > max_l {
            continue;
        }
        let item = (*a, *b, lk, len, [dx / len, dy / len]);
        if item.2 == "0" {
            if layer0_eligible.len() < MAX_GEO_LEAF_CANDS {
                layer0_eligible.push(item);
            }
        } else if named_eligible.len() < MAX_GEO_LEAF_CANDS {
            named_eligible.push(item);
        }
    }
    let rem = MAX_GEO_LEAF_CANDS.saturating_sub(named_eligible.len());
    named_eligible.extend(layer0_eligible.into_iter().take(rem));
    let eligible = named_eligible;

    if eligible.is_empty() {
        return Vec::new();
    }

    let cand_tree = RTree::bulk_load(
        eligible
            .iter()
            .enumerate()
            .map(|(i, (a, b, _, _, _))| {
                GeomWithData::new(
                    Rectangle::from_corners(
                        [a[0].min(b[0]), a[1].min(b[1])],
                        [a[0].max(b[0]), a[1].max(b[1])],
                    ),
                    i,
                )
            })
            .collect::<Vec<_>>(),
    );

    let anchor_tol = jamb_snap * 2.5;
    let free_wall_tol = jamb_snap * 3.0;
    let tip_sib_tol = jamb_snap * 1.5;

    // Returns `(touches_wall_end, has_oblique_wall_angle, has_colinear_wall_angle)`
    let inspect_wall_anchor = |pt: [f64; 2], u_leaf: [f64; 2]| -> (bool, bool, bool) {
        let env = AABB::from_corners(
            [pt[0] - anchor_tol, pt[1] - anchor_tol],
            [pt[0] + anchor_tol, pt[1] + anchor_tol],
        );
        let mut touches_end = false;
        let mut has_oblique = false;
        let mut has_colinear = false;
        for nb in seg_tree.locate_in_envelope_intersecting(env) {
            let k = nb.data;
            if !(confirmed_wall[k] || is_jamb_cap[k]) {
                continue;
            }
            let sk = &cand_segs[k];
            let da = (pt[0] - sk.a[0]).hypot(pt[1] - sk.a[1]);
            let db = (pt[0] - sk.b[0]).hypot(pt[1] - sk.b[1]);
            if da <= anchor_tol || db <= anchor_tol {
                touches_end = true;
                if let Some((uk, _, _)) = seg_dirs[k] {
                    let dot = (u_leaf[0] * uk[0] + u_leaf[1] * uk[1]).abs();
                    if confirmed_wall[k] && dot <= 0.94 {
                        has_oblique = true;
                    }
                    if confirmed_wall[k] && dot >= 0.97 {
                        has_colinear = true;
                    }
                }
            }
        }
        (touches_end, has_oblique, has_colinear)
    };

    let touches_any_confirmed_wall = |pt: [f64; 2], tol: f64| -> bool {
        let env = AABB::from_corners([pt[0] - tol, pt[1] - tol], [pt[0] + tol, pt[1] + tol]);
        seg_tree.locate_in_envelope_intersecting(env).any(|nb| {
            let k = nb.data;
            confirmed_wall[k] && dist_pt_seg(pt, cand_segs[k].a, cand_segs[k].b) <= tol
        })
    };

    let tip_meets_sibling = |tip: [f64; 2], self_idx: usize, lk: &str, u_leaf: [f64; 2]| -> bool {
        let env = AABB::from_corners(
            [tip[0] - tip_sib_tol, tip[1] - tip_sib_tol],
            [tip[0] + tip_sib_tol, tip[1] + tip_sib_tol],
        );
        cand_tree.locate_in_envelope_intersecting(env).any(|nb| {
            let j = nb.data;
            if j == self_idx {
                return false;
            }
            let (ja, jb, ref jlk, _, ju) = eligible[j];
            if jlk != lk {
                return false;
            }
            let dot = (u_leaf[0] * ju[0] + u_leaf[1] * ju[1]).abs();
            dot <= 0.85 && dist_pt_seg(tip, ja, jb) <= tip_sib_tol
        })
    };

    let mut out = Vec::new();
    for (idx, (a, b, lk, len, u)) in eligible.iter().enumerate() {
        let (a_end, a_obl, a_col) = inspect_wall_anchor(*a, *u);
        let (b_end, b_obl, b_col) = inspect_wall_anchor(*b, *u);
        let is_swing_leaf = (a_end
            && a_obl
            && !b_end
            && !touches_any_confirmed_wall(*b, free_wall_tol)
            && !tip_meets_sibling(*b, idx, lk, *u))
            || (b_end
                && b_obl
                && !a_end
                && !touches_any_confirmed_wall(*a, free_wall_tol)
                && !tip_meets_sibling(*a, idx, lk, *u));
        let is_window_sill = a_end && b_end && a_col && b_col;
        if is_swing_leaf || is_window_sill {
            out.push(OpeningHint {
                bbox: [
                    a[0].min(b[0]),
                    a[1].min(b[1]),
                    a[0].max(b[0]),
                    a[1].max(b[1]),
                ],
                center: [0.5 * (a[0] + b[0]), 0.5 * (a[1] + b[1])],
                radius: 0.5 * *len,
                seg: Some((*a, *b)),
                span: Some(*len),
            });
        }
    }
    out
}

/// Whether `os` is another stroke of the same line as `s`: both endpoints of `os` lie within
/// `tol` of the carrier line through `s`, and the two spans overlap along it by more than `tol`.
///
/// A gridline copied in place (or reversed, or drawn twice with slightly different lengths) is
/// one line, so the copy is not a junction at either end of `s` (#1433). Collinear strokes that
/// only meet end to end (overlap `<= tol`), transverse strokes, and strokes too short to carry a
/// direction (`<= 2 * tol`) are not exempt and still count as a junction.
fn is_collinear_overlap(s: &RawSeg, os: &RawSeg, tol: f64) -> bool {
    let dx = s.b[0] - s.a[0];
    let dy = s.b[1] - s.a[1];
    let len = dx.hypot(dy);
    if len <= tol * 2.0 {
        return false;
    }
    let (ux, uy) = (dx / len, dy / len);
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for q in [os.a, os.b] {
        let rx = q[0] - s.a[0];
        let ry = q[1] - s.a[1];
        if (rx * uy - ry * ux).abs() > tol {
            return false;
        }
        let along = rx * ux + ry * uy;
        lo = lo.min(along);
        hi = hi.max(along);
    }
    hi - lo > tol * 2.0 && hi.min(len) - lo.max(0.0) > tol
}

/// Pure geometric structural-gridline overhang filter (works with ZERO layer names / ZERO lexicons):
///
/// A structural axis/gridline drawn across a single-line plan cuts transversely through >= 2
/// distinct non-parallel wall segments (in-place copies of one wall count once) AND protrudes
/// beyond the outermost crossings as free dangling tails on BOTH ends (length >= `min_overhang`,
/// e.g. 300mm). Genuine interior partition walls terminate at perimeter walls without overhanging
/// freely on both sides.
pub(crate) fn filter_overhanging_gridlines(
    cand_segs: &[RawSeg],
    sl_indices: &[usize],
    snap_tol: f64,
    min_overhang: f64,
) -> Vec<usize> {
    if sl_indices.len() < 4 {
        return sl_indices.to_vec();
    }
    let sl_tree = RTree::bulk_load(
        sl_indices
            .iter()
            .map(|&si| {
                let s = &cand_segs[si];
                GeomWithData::new(
                    Rectangle::from_corners(
                        [s.a[0].min(s.b[0]), s.a[1].min(s.b[1])],
                        [s.a[0].max(s.b[0]), s.a[1].max(s.b[1])],
                    ),
                    si,
                )
            })
            .collect::<Vec<_>>(),
    );

    let mut kept = Vec::with_capacity(sl_indices.len());
    for &si in sl_indices {
        let s = &cand_segs[si];
        let dx = s.b[0] - s.a[0];
        let dy = s.b[1] - s.a[1];
        let len = dx.hypot(dy);
        if len <= min_overhang * 2.5 {
            kept.push(si);
            continue;
        }
        // Check whether BOTH endpoints are free (not touching any other segment within snap_tol).
        // Another stroke of the same line (an in-place copy) is not a junction (#1433).
        let endpoint_free = |pt: [f64; 2]| -> bool {
            let env = AABB::from_corners(
                [pt[0] - snap_tol, pt[1] - snap_tol],
                [pt[0] + snap_tol, pt[1] + snap_tol],
            );
            !sl_tree.locate_in_envelope_intersecting(env).any(|nb| {
                let oi = nb.data;
                let os = &cand_segs[oi];
                oi != si
                    && dist_pt_seg(pt, os.a, os.b) <= snap_tol
                    && !is_collinear_overlap(s, os, snap_tol)
            })
        };
        if !endpoint_free(s.a) || !endpoint_free(s.b) {
            kept.push(si);
            continue;
        }
        // Find transverse crossings along `s` in parameter `t ∈ (0, 1)`. An in-place copy of a
        // crossed wall is the same wall, so it adds no second crossing (#1433, #1374).
        let env = AABB::from_corners(
            [s.a[0].min(s.b[0]) - snap_tol, s.a[1].min(s.b[1]) - snap_tol],
            [s.a[0].max(s.b[0]) + snap_tol, s.a[1].max(s.b[1]) + snap_tol],
        );
        let mut hits: Vec<(f64, usize, f64, [f64; 2], [f64; 2])> = Vec::new();
        for nb in sl_tree.locate_in_envelope_intersecting(env) {
            let oi = nb.data;
            if oi == si {
                continue;
            }
            let os = &cand_segs[oi];
            let ox = os.b[0] - os.a[0];
            let oy = os.b[1] - os.a[1];
            let olen = ox.hypot(oy);
            if olen <= snap_tol {
                continue;
            }
            let cos_par = (dx * ox + dy * oy).abs() / (len * olen);
            if cos_par > 0.7 {
                continue;
            }
            let denom = dx * oy - dy * ox;
            if denom.abs() <= 1e-12 {
                continue;
            }
            let qpx = os.a[0] - s.a[0];
            let qpy = os.a[1] - s.a[1];
            let t = (qpx * oy - qpy * ox) / denom;
            let u = (qpx * dy - qpy * dx) / denom;
            if t > 0.01 && t < 0.99 && (-0.01..=1.01).contains(&u) {
                let (p0, p1) = if (os.a[0], os.a[1]) <= (os.b[0], os.b[1]) {
                    (os.a, os.b)
                } else {
                    (os.b, os.a)
                };
                hits.push((t, oi, olen, p0, p1));
            }
        }
        // Sort longest crossing stroke first (ties: canonical endpoints) so a bridge segment
        // overlapping two shorter collinear pieces always becomes the representative regardless
        // of R-tree or entity order.
        hits.sort_by(|a, b| {
            b.2.total_cmp(&a.2)
                .then_with(|| a.3[0].total_cmp(&b.3[0]))
                .then_with(|| a.3[1].total_cmp(&b.3[1]))
                .then_with(|| a.4[0].total_cmp(&b.4[0]))
                .then_with(|| a.4[1].total_cmp(&b.4[1]))
        });
        let mut t_hits: Vec<f64> = Vec::new();
        let mut hit_lines: Vec<usize> = Vec::new();
        for (t, oi, _, _, _) in hits {
            let os = &cand_segs[oi];
            // Several strokes of one transverse line (a wall or mark drawn twice in place,
            // `is_collinear_overlap`) are one crossing, not several.
            if !hit_lines.iter().any(|&hj| {
                let hs = &cand_segs[hj];
                is_collinear_overlap(hs, os, snap_tol) || is_collinear_overlap(os, hs, snap_tol)
            }) {
                t_hits.push(t);
                hit_lines.push(oi);
            }
        }
        if t_hits.len() >= 2 {
            let t_min = t_hits.iter().copied().fold(f64::INFINITY, f64::min);
            let t_max = t_hits.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let left_overhang = t_min * len;
            let right_overhang = (1.0 - t_max) * len;
            if left_overhang >= min_overhang && right_overhang >= min_overhang {
                // Pure geometric axis/construction gridline overhanging freely on BOTH sides
                continue;
            }
        }
        kept.push(si);
    }
    kept
}

/// Whether both endpoints of `os` lie within `tol` of the infinite carrier line through
/// `(pt, out_dir)` (covering both overlapping copies and end-to-end collinear continuations).
fn is_same_carrier_line(pt: [f64; 2], out_dir: [f64; 2], os: &RawSeg, tol: f64) -> bool {
    if (os.b[0] - os.a[0]).hypot(os.b[1] - os.a[1]) <= tol * 2.0 {
        return false;
    }
    [os.a, os.b].iter().all(|q| {
        let rx = q[0] - pt[0];
        let ry = q[1] - pt[1];
        (rx * out_dir[1] - ry * out_dir[0]).abs() <= tol
    })
}

/// Whether `os` is a collinear backing stroke of the wall end at `pt` (outward unit direction
/// `out_dir`): both of its endpoints lie on that wall's carrier line and none runs past `pt`.
///
/// Such a stroke is the same wall drawn twice (an un-OVERKILLed copy, a PDF double stroke) and
/// adds no junction at `pt`. A stroke that continues past `pt`, meets it at an angle, or is too
/// short to carry a direction (`<= 2 * tol`) is not a backing stroke; see
/// `is_backing_fragment` for the short ones.
fn is_collinear_backing(pt: [f64; 2], out_dir: [f64; 2], os: &RawSeg, tol: f64) -> bool {
    if (os.b[0] - os.a[0]).hypot(os.b[1] - os.a[1]) <= tol * 2.0 {
        return false;
    }
    [os.a, os.b].iter().all(|q| {
        let rx = q[0] - pt[0];
        let ry = q[1] - pt[1];
        let along = rx * out_dir[0] + ry * out_dir[1];
        let across = (rx * out_dir[1] - ry * out_dir[0]).abs();
        across <= tol && along <= tol
    })
}

/// Whether `os` is a fragment of the wall end at `pt` too short to carry a direction of its own
/// (`0 < len <= 2 * tol`): both ends lie within `tol` of the wall's carrier line, neither runs past
/// `pt` by more than `tol`, and it runs along the wall rather than across it.
///
/// Such a sliver is a partial copy of the wall (a 15 mm piece left over from a trimmed or
/// re-drawn stroke), so like `is_collinear_backing` it is neither a junction nor an anchor at `pt`:
/// otherwise one leftover sliver on a jamb closes the doorway while the same wall drawn once keeps
/// it (#1374, #1385 review). A short transverse tick (running across), a sliver past the end, and
/// a degenerate point are still real contacts.
fn is_backing_fragment(pt: [f64; 2], out_dir: [f64; 2], os: &RawSeg, tol: f64) -> bool {
    let len = (os.b[0] - os.a[0]).hypot(os.b[1] - os.a[1]);
    if !(len > 0.0 && len <= tol * 2.0) {
        return false;
    }
    let mut along = [0.0; 2];
    let mut across = [0.0; 2];
    for (k, q) in [os.a, os.b].into_iter().enumerate() {
        let rx = q[0] - pt[0];
        let ry = q[1] - pt[1];
        along[k] = rx * out_dir[0] + ry * out_dir[1];
        across[k] = rx * out_dir[1] - ry * out_dir[0];
        if across[k].abs() > tol || along[k] > tol {
            return false;
        }
    }
    (along[0] - along[1]).abs() > (across[0] - across[1]).abs()
}

/// Degree-1 free end record used internally by `single_line_door_bridges`.
/// `anchored` is `true` only when the segment touches a non-collinear wall segment at either end
/// (or any member collapsed into the same group does), distinguishing real wall jambs from floating
/// symbol strokes drawn on a wall layer.
#[derive(Clone, Copy, Debug)]
struct FreeEnd {
    seg: usize,
    pt: [f64; 2],
    dir: [f64; 2],
    anchored: bool,
}

fn direct_backing_pair(cand_segs: &[RawSeg], a: &FreeEnd, b: &FreeEnd, tol: f64) -> bool {
    if a.seg == b.seg {
        return false;
    }
    let dx = b.pt[0] - a.pt[0];
    let dy = b.pt[1] - a.pt[1];
    if dx.hypot(dy) > tol {
        return false;
    }
    is_collinear_backing(a.pt, a.dir, &cand_segs[b.seg], tol)
        || is_collinear_backing(b.pt, b.dir, &cand_segs[a.seg], tol)
}

/// Collapse the free ends that the copies of one doubled wall all report at that wall's end, so a
/// jamb yields one free end and an extra copy cannot pair or ray-cast a second bridge (#1374).
///
/// Grouping is strictly non-transitive: every dropped end must directly satisfy
/// `direct_backing_pair` with a surviving keeper (never chained through a dropped intermediate).
/// Ends that are not strictly beaten along their outward direction by a direct neighbor are
/// processed first so the outermost drawn end wins; keepers inherit `anchored` from any member
/// they absorb.
fn dedup_backed_free_ends(cand_segs: &[RawSeg], free_ends: &mut Vec<FreeEnd>, tol: f64) {
    let n = free_ends.len();
    if n < 2 {
        return;
    }
    let fe_tree = RTree::bulk_load(
        free_ends
            .iter()
            .enumerate()
            .map(|(k, fe)| GeomWithData::new(fe.pt, k))
            .collect::<Vec<_>>(),
    );
    let mut neighbors: Vec<Vec<usize>> = vec![Vec::new(); n];
    for k in 0..n {
        let pk = free_ends[k].pt;
        let env = AABB::from_corners([pk[0] - tol, pk[1] - tol], [pk[0] + tol, pk[1] + tol]);
        for nb in fe_tree.locate_in_envelope_intersecting(env) {
            let j = nb.data;
            if j > k && direct_backing_pair(cand_segs, &free_ends[k], &free_ends[j], tol) {
                neighbors[k].push(j);
                neighbors[j].push(k);
            }
        }
    }
    for list in &mut neighbors {
        list.sort_unstable();
    }
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|&k| {
        let fe = free_ends[k];
        let beaten = neighbors[k].iter().any(|&j| {
            let pj = free_ends[j].pt;
            (pj[0] - fe.pt[0]) * fe.dir[0] + (pj[1] - fe.pt[1]) * fe.dir[1] > 0.0
        });
        (beaten, k)
    });
    let mut keep_flag = vec![false; n];
    for k in order {
        let mut absorbed = false;
        for &r in &neighbors[k] {
            if keep_flag[r] {
                free_ends[r].anchored |= free_ends[k].anchored;
                absorbed = true;
            }
        }
        if !absorbed {
            keep_flag[k] = true;
        }
    }
    let mut k = 0;
    free_ends.retain(|_| {
        let keep = keep_flag[k];
        k += 1;
        keep
    });
}

/// R-tree of the single-line wall segments' bounding boxes, keyed by index into `cand_segs`.
fn single_line_seg_tree(
    cand_segs: &[RawSeg],
    sl_indices: &[usize],
) -> RTree<GeomWithData<Rectangle<[f64; 2]>, usize>> {
    RTree::bulk_load(
        sl_indices
            .iter()
            .map(|&si| {
                let s = &cand_segs[si];
                GeomWithData::new(
                    Rectangle::from_corners(
                        [s.a[0].min(s.b[0]), s.a[1].min(s.b[1])],
                        [s.a[0].max(s.b[0]), s.a[1].max(s.b[1])],
                    ),
                    si,
                )
            })
            .collect::<Vec<_>>(),
    )
}

/// Degree-1 free endpoints `(segment, point, outward unit direction)` of the single-line walls
/// `sl_indices`: ends not touching any other wall segment within `sl_snap`, sorted canonically by
/// coordinates, with the ends reported by the copies of one doubled wall collapsed to one
/// (`dedup_backed_free_ends`).
///
/// Overlapping collinear copies of the same wall (`is_collinear_backing`) and slivers of it too
/// short to carry a direction (`is_backing_fragment`) are one stroke, not a junction, so a doorway
/// jamb drawn twice keeps its free end (#1374).
fn single_line_free_ends_with_anchor(
    cand_segs: &[RawSeg],
    sl_indices: &[usize],
    sl_tree: &RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    sl_snap: f64,
) -> Vec<FreeEnd> {
    let mut free_ends: Vec<FreeEnd> = Vec::new();
    let mut direct_anchored: HashSet<usize> = HashSet::new();
    let mut carrier_adj: HashMap<usize, Vec<usize>> = HashMap::new();
    for &si in sl_indices {
        let s = &cand_segs[si];
        let dx = s.b[0] - s.a[0];
        let dy = s.b[1] - s.a[1];
        let len = dx.hypot(dy);
        if len <= sl_snap * 2.0 {
            continue;
        }
        let ux = dx / len;
        let uy = dy / len;
        for (pt, out_dir) in [(s.a, [-ux, -uy]), (s.b, [ux, uy])] {
            let env = AABB::from_corners(
                [pt[0] - sl_snap, pt[1] - sl_snap],
                [pt[0] + sl_snap, pt[1] + sl_snap],
            );
            let mut touches_other = false;
            // Inspect every contact within `sl_snap` (no early break) so a collinear continuation
            // can never mask a transverse wall contact depending on R-tree order.
            for nb in sl_tree.locate_in_envelope_intersecting(env) {
                let oi = nb.data;
                if oi == si {
                    continue;
                }
                let os = &cand_segs[oi];
                if dist_pt_seg(pt, os.a, os.b) > sl_snap
                    || is_backing_fragment(pt, out_dir, os, sl_snap)
                {
                    continue;
                }
                if is_same_carrier_line(pt, out_dir, os, sl_snap) {
                    carrier_adj.entry(si).or_default().push(oi);
                    carrier_adj.entry(oi).or_default().push(si);
                    if is_collinear_backing(pt, out_dir, os, sl_snap) {
                        continue;
                    }
                    touches_other = true;
                } else {
                    direct_anchored.insert(si);
                    touches_other = true;
                }
            }
            if !touches_other {
                free_ends.push(FreeEnd { seg: si, pt, dir: out_dir, anchored: false });
            }
        }
    }
    // Propagate transverse anchoring along connected collinear-carrier chains (e.g. a wall copy
    // that runs past an anchored jamb into an opening), while leaving unanchored collinear chains
    // floating.
    let mut anchored_segs = direct_anchored.clone();
    let mut stack: Vec<usize> = direct_anchored.into_iter().collect();
    while let Some(cur) = stack.pop() {
        if let Some(adj) = carrier_adj.get(&cur) {
            for &nxt in adj {
                if anchored_segs.insert(nxt) {
                    stack.push(nxt);
                }
            }
        }
    }
    for fe in &mut free_ends {
        if anchored_segs.contains(&fe.seg) {
            fe.anchored = true;
        }
    }
    free_ends.sort_by(|a, b| {
        a.pt[0]
            .total_cmp(&b.pt[0])
            .then_with(|| a.pt[1].total_cmp(&b.pt[1]))
            .then_with(|| a.dir[0].total_cmp(&b.dir[0]))
            .then_with(|| a.dir[1].total_cmp(&b.dir[1]))
    });
    dedup_backed_free_ends(cand_segs, &mut free_ends, sl_snap);
    free_ends
}

#[cfg(test)]
fn single_line_free_ends(
    cand_segs: &[RawSeg],
    sl_indices: &[usize],
    sl_tree: &RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    sl_snap: f64,
) -> Vec<(usize, [f64; 2], [f64; 2])> {
    single_line_free_ends_with_anchor(cand_segs, sl_indices, sl_tree, sl_snap)
        .into_iter()
        .map(|fe| (fe.seg, fe.pt, fe.dir))
        .collect()
}

/// Insert doorway bridges across free endpoints of single-line architectural walls
/// (arbitrary orientation end-to-end facing pairs + corner ray-cast).
pub(crate) fn single_line_door_bridges(
    cand_segs: &[RawSeg],
    sl_indices: &[usize],
    snap_tol: f64,
    g_min: f64,
    g_max: f64,
    cos_face: f64,
    out_bridges: &mut Vec<([f64; 2], [f64; 2])>,
) {
    if sl_indices.len() < 2 || !snap_tol.is_finite() || snap_tol <= 0.0 {
        return;
    }
    let sl_snap = snap_tol;
    // Narrowest gap ever bridged: facing pairs and corner rays both accept `[sl_g_min, g_max]`.
    let sl_g_min = g_min * 0.85;
    let sl_tree = single_line_seg_tree(cand_segs, sl_indices);
    let free_ends = single_line_free_ends_with_anchor(cand_segs, sl_indices, &sl_tree, sl_snap);
    if free_ends.is_empty() {
        return;
    }

    let seg_crosses_open_interior =
        |p0: [f64; 2], p1: [f64; 2], skip_a: usize, skip_b: usize| -> bool {
            let env = AABB::from_corners(
                [p0[0].min(p1[0]) - sl_snap, p0[1].min(p1[1]) - sl_snap],
                [p0[0].max(p1[0]) + sl_snap, p0[1].max(p1[1]) + sl_snap],
            );
            let d = [p1[0] - p0[0], p1[1] - p0[1]];
            sl_tree.locate_in_envelope_intersecting(env).any(|nb| {
                let oi = nb.data;
                if oi == skip_a || oi == skip_b {
                    return false;
                }
                let os = &cand_segs[oi];
                let s = [os.b[0] - os.a[0], os.b[1] - os.a[1]];
                let denom = d[0] * s[1] - d[1] * s[0];
                if denom.abs() < 1e-8 {
                    return false;
                }
                let qp = [os.a[0] - p0[0], os.a[1] - p0[1]];
                let t = (qp[0] * s[1] - qp[1] * s[0]) / denom;
                let u = (qp[0] * d[1] - qp[1] * d[0]) / denom;
                t > 0.05 && t < 0.95 && (-0.02..=1.02).contains(&u)
            })
        };

    // Pass 1: Facing free wall ends (arbitrary angle within `cos_face`).
    // Use an L1-cache-friendly direct scan for small rooms (`<= 64` free ends) and switch to an
    // `rstar::RTree` proximity index (`O(N log N)`) on dense drawings to eliminate `O(N^2)` scans.
    const FREE_END_RTREE_THRESHOLD: usize = 64;
    let mut pairs: Vec<(f64, usize, usize)> = Vec::new();
    let mut try_pair = |i: usize, j: usize| {
        let FreeEnd { seg: sa, pt: pa, dir: da, .. } = free_ends[i];
        let FreeEnd { seg: sb, pt: pb, dir: db, .. } = free_ends[j];
        if sa == sb {
            return;
        }
        let vx = pb[0] - pa[0];
        let vy = pb[1] - pa[1];
        let dist = vx.hypot(vy);
        if dist < sl_g_min || dist > g_max {
            return;
        }
        let inv_d = 1.0 / dist;
        let ux = vx * inv_d;
        let uy = vy * inv_d;
        if da[0] * ux + da[1] * uy >= cos_face
            && -(db[0] * ux + db[1] * uy) >= cos_face
            && !seg_crosses_open_interior(pa, pb, sa, sb)
        {
            pairs.push((dist, i, j));
        }
    };
    if free_ends.len() <= FREE_END_RTREE_THRESHOLD {
        for i in 0..free_ends.len() {
            for j in (i + 1)..free_ends.len() {
                try_pair(i, j);
            }
        }
    } else {
        let end_tree: RTree<GeomWithData<[f64; 2], usize>> = RTree::bulk_load(
            free_ends
                .iter()
                .enumerate()
                .map(|(idx, fe)| GeomWithData::new(fe.pt, idx))
                .collect(),
        );
        for (i, fe) in free_ends.iter().enumerate() {
            let pa = fe.pt;
            let env = AABB::from_corners(
                [pa[0] - g_max, pa[1] - g_max],
                [pa[0] + g_max, pa[1] + g_max],
            );
            for nb in end_tree.locate_in_envelope_intersecting(env) {
                let j = nb.data;
                if j > i {
                    try_pair(i, j);
                }
            }
        }
    }
    pairs.sort_by(|a, b| {
        a.0.total_cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });

    let mut used = vec![false; free_ends.len()];
    for (_, i, j) in pairs {
        if used[i] || used[j] {
            continue;
        }
        used[i] = true;
        used[j] = true;
        out_bridges.push((free_ends[i].pt, free_ends[j].pt));
    }

    // Pass 2: Corner doorway ray-cast from remaining unused anchored free wall ends into another
    // wall. Floating strokes (both ends free of non-collinear contacts) never cast corner bridges,
    // independent of length or copy count.
    for (idx, &FreeEnd { seg: sa, pt: pa, dir: da, anchored }) in free_ends.iter().enumerate() {
        if used[idx] || !anchored {
            continue;
        }
        let r1 = [pa[0] + da[0] * g_max, pa[1] + da[1] * g_max];
        let pad = sl_snap * 2.0;
        let ray_env = AABB::from_corners(
            [pa[0].min(r1[0]) - pad, pa[1].min(r1[1]) - pad],
            [pa[0].max(r1[0]) + pad, pa[1].max(r1[1]) + pad],
        );
        let mut best: Option<(f64, usize, [f64; 2])> = None;
        for nb in sl_tree.locate_in_envelope_intersecting(ray_env) {
            let oi = nb.data;
            if oi == sa {
                continue;
            }
            let os = &cand_segs[oi];
            let s = [os.b[0] - os.a[0], os.b[1] - os.a[1]];
            let slen = s[0].hypot(s[1]);
            if slen <= 1e-6 {
                continue;
            }
            let cos_par = (da[0] * s[0] + da[1] * s[1]).abs() / slen;
            if cos_par > 0.7 {
                continue;
            }
            let denom = da[0] * s[1] - da[1] * s[0];
            if denom.abs() < 1e-8 {
                continue;
            }
            let qp = [os.a[0] - pa[0], os.a[1] - pa[1]];
            let t = (qp[0] * s[1] - qp[1] * s[0]) / denom;
            let u = (qp[0] * da[1] - qp[1] * da[0]) / denom;
            if t >= sl_g_min && t <= g_max && (-0.02..=1.02).contains(&u) {
                let hit = [pa[0] + da[0] * t, pa[1] + da[1] * t];
                if best.map(|b| t < b.0).unwrap_or(true) {
                    best = Some((t, oi, hit));
                }
            }
        }
        if let Some((_, oi, hit)) = best {
            if !seg_crosses_open_interior(pa, hit, sa, oi) {
                used[idx] = true;
                out_bridges.push((pa, hit));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SNAP: f64 = 10.0;
    const G_MIN: f64 = 500.0;
    const G_MAX: f64 = 2000.0;
    const COS_FACE: f64 = 0.98;

    fn seg(a: [f64; 2], b: [f64; 2]) -> RawSeg {
        RawSeg {
            scene_row: None,
            a,
            b,
            layer: "WALL".into(),
            handle_hex: "L".into(),
            lineweight_mm: None,
            in_small_repeated_block: false,
            is_wall_layer: true,
            from_line: true,
            curved_wall: false,
        }
    }

    /// Rigid motion: rotate by `deg` about the origin, then move far from it.
    fn rigid(deg: f64, off: [f64; 2]) -> impl Fn([f64; 2]) -> [f64; 2] {
        let (s, c) = deg.to_radians().sin_cos();
        move |p: [f64; 2]| [p[0] * c - p[1] * s + off[0], p[0] * s + p[1] * c + off[1]]
    }

    /// Absolute tolerance for coordinates and lengths read back from a plan moved by
    /// `rigid(_, off)`: rounding grows with the largest coordinate magnitude (the ~1e4 mm plan
    /// plus the offset), so allow a few thousand ulps of it (about 1e-8 at the origin, 1e-5 at
    /// 1e7) rather than one fixed absolute bound.
    fn coord_tol(off: [f64; 2]) -> f64 {
        1e-12 * (1.0e4 + off[0].abs().max(off[1].abs()))
    }

    const MOTIONS: [(f64, [f64; 2]); 4] = [
        (0.0, [0.0, 0.0]),
        (33.3, [-2.5e6, 4.0e6]),
        (137.0, [1.0e7, -1.0e7]),
        (271.3, [3.0e6, 3.0e6]),
    ];

    type Line = ([f64; 2], [f64; 2]);

    fn bridges(lines: &[Line], deg: f64, off: [f64; 2]) -> Vec<Line> {
        let t = rigid(deg, off);
        let segs: Vec<RawSeg> = lines.iter().map(|&(a, b)| seg(t(a), t(b))).collect();
        let idx: Vec<usize> = (0..segs.len()).collect();
        let mut out = Vec::new();
        single_line_door_bridges(&segs, &idx, SNAP, G_MIN, G_MAX, COS_FACE, &mut out);
        out
    }

    const HALL: [([f64; 2], [f64; 2]); 4] = [
        ([0.0, 0.0], [10000.0, 0.0]),
        ([10000.0, 0.0], [10000.0, 8000.0]),
        ([10000.0, 8000.0], [0.0, 8000.0]),
        ([0.0, 8000.0], [0.0, 0.0]),
    ];

    fn hall_with_cross(half: f64, copies: usize) -> Vec<([f64; 2], [f64; 2])> {
        let mut lines = HALL.to_vec();
        for _ in 0..copies {
            lines.push(([2000.0 - half, 2000.0], [2000.0 + half, 2000.0]));
            lines.push(([2000.0, 2000.0 - half], [2000.0, 2000.0 + half]));
        }
        lines
    }

    #[test]
    fn repeated_floating_cross_shorter_than_a_doorway_casts_no_bridge() {
        // A 300 mm symbol cross drawn 1, 2 or 3 times in place: neither end of any arm touches a
        // non-collinear wall, so Pass 2 casts no corner bridge regardless of copy count or length.
        for (deg, off) in MOTIONS {
            for copies in [1, 2, 3] {
                let out = bridges(&hall_with_cross(150.0, copies), deg, off);
                assert!(out.is_empty(), "deg={deg} copies={copies} bridges={out:?}");
            }
        }
    }

    #[test]
    fn repeating_a_doorway_long_free_stroke_changes_nothing() {
        // Strokes at least a doorway long stay walls: two or three copies bridge exactly like one.
        for (deg, off) in MOTIONS {
            for half in [300.0, 1000.0] {
                let single = bridges(&hall_with_cross(half, 1), deg, off).len();
                for copies in [2, 3] {
                    let n = bridges(&hall_with_cross(half, copies), deg, off).len();
                    assert_eq!(n, single, "deg={deg} half={half} copies={copies}");
                }
            }
        }
    }

    #[test]
    fn repeated_short_jamb_stub_tied_to_a_wall_keeps_its_doorway() {
        // A 400 mm (< `g_min`) jamb stub hanging from a cross wall, drawn twice: one end is tied to
        // the wall, so it is a real jamb and the 900 mm doorway below it is still bridged once.
        for (deg, off) in MOTIONS {
            let t = rigid(deg, off);
            let base = vec![
                ([0.0, 0.0], [0.0, 2000.0]),
                ([-1000.0, 3300.0], [1000.0, 3300.0]),
                ([0.0, 2900.0], [0.0, 3300.0]),
            ];
            for copies in [1, 2, 3] {
                let mut lines = base.clone();
                for _ in 1..copies {
                    lines.push(([0.0, 3300.0], [0.0, 2900.0]));
                }
                let out = bridges(&lines, deg, off);
                assert_eq!(out.len(), 1, "deg={deg} copies={copies} bridges={out:?}");
                let (p, q) = out[0];
                let (lo, hi) = (t([0.0, 2000.0]), t([0.0, 2900.0]));
                let tol = coord_tol(off);
                let near = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]) < tol;
                assert!(
                    (near(p, lo) && near(q, hi)) || (near(p, hi) && near(q, lo)),
                    "deg={deg} copies={copies} bridges={out:?}"
                );
            }
        }
    }

    fn two_rooms(extra: &[([f64; 2], [f64; 2])]) -> Vec<([f64; 2], [f64; 2])> {
        let mut lines = vec![
            ([0.0, 0.0], [10000.0, 0.0]),
            ([10000.0, 0.0], [10000.0, 5000.0]),
            ([10000.0, 5000.0], [0.0, 5000.0]),
            ([0.0, 5000.0], [0.0, 0.0]),
            ([5000.0, 0.0], [5000.0, 2000.0]),
            ([5000.0, 2900.0], [5000.0, 5000.0]),
        ];
        lines.extend_from_slice(extra);
        lines
    }

    #[test]
    fn repeated_jamb_copies_bridge_the_doorway_once_under_rigid_motion() {
        let cases: [&[([f64; 2], [f64; 2])]; 6] = [
            &[],
            &[([5000.0, 2000.0], [5000.0, 1000.0])],
            &[([5000.0, 0.0], [5000.0, 2000.0])],
            // Short-and-full: a 50 mm copy at the jamb plus a full copy.
            &[([5000.0, 1950.0], [5000.0, 2000.0]), ([5000.0, 0.0], [5000.0, 2000.0])],
            &[([5000.0, 1000.0], [5000.0, 2000.0]), ([5000.0, 2900.0], [5000.0, 4000.0])],
            // Many: both jambs, one of them copied twice in opposite directions.
            &[
                ([5000.0, 5000.0], [5000.0, 2900.0]),
                ([5000.0, 0.0], [5000.0, 2000.0]),
                ([5000.0, 2000.0], [5000.0, 0.0]),
            ],
        ];
        for (deg, off) in MOTIONS {
            for extra in cases {
                let out = bridges(&two_rooms(extra), deg, off);
                assert_eq!(out.len(), 1, "deg={deg} extra={extra:?} bridges={out:?}");
                let (p, q) = out[0];
                let w = (q[0] - p[0]).hypot(q[1] - p[1]);
                assert!((w - 900.0).abs() < coord_tol(off), "deg={deg} extra={extra:?} width={w}");
            }
        }
    }

    #[test]
    fn short_stroke_with_a_partial_copy_matches_single_stroke_ends() {
        // Adding a partial collinear copy on top of a dangling stroke is idempotent: the copy's
        // interior end is blocked, its outer tip collapses into the stroke's tip, and the same
        // two ends survive as for the single stroke alone.
        let stroke = ([0.0, 2900.0], [0.0, 3300.0]);
        for (deg, off) in MOTIONS {
            let t = rigid(deg, off);
            let tol = coord_tol(off);
            let near = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]) < tol;
            let single_segs = vec![seg(t(stroke.0), t(stroke.1))];
            let single_tree = single_line_seg_tree(&single_segs, &[0]);
            let single_ends = single_line_free_ends(&single_segs, &[0], &single_tree, SNAP);
            assert_eq!(single_ends.len(), 2);
            for copy in [([0.0, 2900.0], [0.0, 3000.0]), ([0.0, 3300.0], [0.0, 3200.0])] {
                for order in [[stroke, copy], [copy, stroke]] {
                    let segs: Vec<RawSeg> = order.iter().map(|&(a, b)| seg(t(a), t(b))).collect();
                    let idx: Vec<usize> = (0..segs.len()).collect();
                    let tree = single_line_seg_tree(&segs, &idx);
                    let ends = single_line_free_ends(&segs, &idx, &tree, SNAP);
                    assert_eq!(ends.len(), 2, "deg={deg} order={order:?} ends={ends:?}");
                    for want in &single_ends {
                        assert!(
                            ends.iter().any(|got| {
                                near(got.1, want.1)
                                    && (got.2[0] - want.2[0]).hypot(got.2[1] - want.2[1]) < 1e-9
                            }),
                            "deg={deg} order={order:?} want={want:?} ends={ends:?}"
                        );
                    }
                }
            }
        }
        let copy = ([0.0, 2900.0], [0.0, 3000.0]);
        for (deg, off) in MOTIONS {
            let t = rigid(deg, off);
            let tol = coord_tol(off);
            let near = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]) < tol;
            let out = bridges(&[([0.0, 0.0], [0.0, 2000.0]), stroke, copy], deg, off);
            assert_eq!(out.len(), 1, "deg={deg} bridges={out:?}");
            let (p, q) = out[0];
            let (lo, hi) = (t([0.0, 2000.0]), t([0.0, 2900.0]));
            assert!(
                (near(p, lo) && near(q, hi)) || (near(p, hi) && near(q, lo)),
                "deg={deg} bridges={out:?}"
            );
        }
    }

    #[test]
    fn non_transitive_backing_chain_keeps_distant_ends_apart() {
        // Three parallel wall ends shifted laterally by 0.8 * SNAP each: A-B and B-C satisfy
        // direct backing, but A-C are 1.6 * SNAP (> SNAP) apart. Non-transitive dedup keeps two
        // distinct ends in both forward and reverse entity orders.
        let a = ([0.0, 0.0], [1000.0, 0.0]);
        let b = ([0.0, 8.0], [1000.0, 8.0]);
        let c = ([0.0, 16.0], [1000.0, 16.0]);
        for lines in [[a, b, c], [c, b, a], [b, a, c]] {
            let segs: Vec<RawSeg> = lines.iter().map(|&(p, q)| seg(p, q)).collect();
            let idx = [0, 1, 2];
            let tree = single_line_seg_tree(&segs, &idx);
            let ends = single_line_free_ends(&segs, &idx, &tree, SNAP);
            let right_ends: Vec<[f64; 2]> =
                ends.iter().filter(|e| e.2[0] > 0.5).map(|e| e.1).collect();
            assert_eq!(right_ends.len(), 2, "lines={lines:?} ends={ends:?}");
            assert!(
                (right_ends[0][1] - right_ends[1][1]).abs() > SNAP,
                "lines={lines:?} right_ends={right_ends:?}"
            );
        }
    }

    #[test]
    fn end_to_end_collinear_floating_segments_stay_unanchored() {
        // Two collinear segments meeting end-to-end inside a hall have no transverse contact, so
        // their outer tips remain unanchored and cast no corner bridges.
        let mut lines = HALL.to_vec();
        lines.push(([1000.0, 2000.0], [2000.0, 2000.0]));
        lines.push(([2000.0, 2000.0], [3000.0, 2000.0]));
        for (deg, off) in MOTIONS {
            assert!(bridges(&lines, deg, off).is_empty(), "deg={deg}");
        }
    }

    #[test]
    fn collinear_extension_never_masks_transverse_anchor_or_order() {
        // A jamb touching the bottom wall AND overlapped by a collinear extension running past its
        // doorway end keeps both segments anchored regardless of entity order.
        let bottom = ([0.0, 0.0], [10000.0, 0.0]);
        let jamb = ([5000.0, 0.0], [5000.0, 2000.0]);
        let ext = ([5000.0, 1000.0], [5000.0, 2500.0]);
        for order in [[bottom, jamb, ext], [ext, jamb, bottom], [jamb, ext, bottom]] {
            let segs: Vec<RawSeg> = order.iter().map(|&(p, q)| seg(p, q)).collect();
            let idx = [0, 1, 2];
            let tree = single_line_seg_tree(&segs, &idx);
            let ends = single_line_free_ends_with_anchor(&segs, &idx, &tree, SNAP);
            let tip = ends.iter().find(|fe| (fe.pt[1] - 2500.0).abs() < 1e-6).unwrap();
            assert!(tip.anchored, "order={order:?} tip={tip:?}");
        }
    }

    #[test]
    fn filter_overhanging_gridlines_is_order_independent_for_overlapping_chain() {
        // Three collinear crossing pieces A=[-0.1,30], B=[-30,30], C=[-30,-0.1] over a free axis
        // with SNAP=10: A-B and B-C overlap, A-C do not. Sorting longest-first keeps the count at
        // 1 crossing for every permutation so the axis is never dropped as a gridline.
        let axis = ([0.0, 0.0], [2000.0, 0.0]);
        let a = ([1000.0, -0.1], [1000.0, 30.0]);
        let b = ([1000.0, -30.0], [1000.0, 30.0]);
        let c = ([1000.0, -30.0], [1000.0, -0.1]);
        for perms in [
            [a, b, c],
            [a, c, b],
            [b, a, c],
            [b, c, a],
            [c, a, b],
            [c, b, a],
        ] {
            let mut segs = vec![seg(axis.0, axis.1)];
            segs.extend(perms.iter().map(|&(p, q)| seg(p, q)));
            let idx = [0, 1, 2, 3];
            let kept = filter_overhanging_gridlines(&segs, &idx, SNAP, 300.0);
            assert!(kept.contains(&0), "perms={perms:?} kept={kept:?}");
        }
    }

    #[test]
    fn zero_or_non_finite_snap_tol_returns_no_bridges() {
        let lines = two_rooms(&[]);
        let segs: Vec<RawSeg> = lines.iter().map(|&(a, b)| seg(a, b)).collect();
        let idx: Vec<usize> = (0..segs.len()).collect();
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let mut out = Vec::new();
            single_line_door_bridges(&segs, &idx, bad, G_MIN, G_MAX, COS_FACE, &mut out);
            assert!(out.is_empty(), "snap_tol={bad} out={out:?}");
        }
    }

    #[test]
    fn a_stroke_that_is_not_a_backing_copy_still_closes_or_blocks_the_jamb() {
        for (deg, off) in MOTIONS {
            // Closing the doorway, running past the jamb, or branching off it down to the outer
            // wall: each is a real junction at the jamb, so no doorway is left to bridge.
            for extra in [
                ([5000.0, 2000.0], [5000.0, 2900.0]),
                ([5000.0, 1000.0], [5000.0, 2500.0]),
                ([5000.0, 2000.0], [4000.0, 0.0]),
            ] {
                let out = bridges(&two_rooms(&[extra]), deg, off);
                assert!(out.is_empty(), "deg={deg} extra={extra:?} bridges={out:?}");
            }
        }
    }

    #[test]
    fn collinear_backing_is_rigid_motion_invariant_far_from_the_origin() {
        for (deg, off) in MOTIONS {
            let t = rigid(deg, off);
            let (foot, jamb) = (t([5000.0, 0.0]), t([5000.0, 2000.0]));
            let (dx, dy) = (jamb[0] - foot[0], jamb[1] - foot[1]);
            let len = dx.hypot(dy);
            let out = [dx / len, dy / len];
            let backs =
                |a: [f64; 2], b: [f64; 2]| is_collinear_backing(jamb, out, &seg(t(a), t(b)), SNAP);
            assert!(backs([5000.0, 1000.0], [5000.0, 2000.0]), "{deg}");
            assert!(backs([5000.0, 2000.0], [5000.0, 0.0]), "{deg}");
            assert!(backs([5000.0, -500.0], [5000.0, 1950.0]), "{deg}");
            assert!(!backs([5000.0, 2000.0], [5000.0, 2900.0]), "{deg}");
            assert!(!backs([5000.0, 1000.0], [5000.0, 2500.0]), "{deg}");
            assert!(!backs([5000.0, 2000.0], [4000.0, 2000.0]), "{deg}");
            assert!(!backs([5000.0, 2000.0], [4500.0, 1000.0]), "{deg}");
        }
    }

    #[test]
    fn doubled_jamb_keeps_the_outermost_end_whatever_the_entity_order() {
        // The copy stops 8 mm (< SNAP) past or short of the jamb at y=2000. The bridge must start
        // where the drawn wall really ends, the outermost of the two, in either entity order.
        let jamb = ([5000.0, 0.0], [5000.0, 2000.0]);
        for (copy, start_y) in [
            (([5000.0, 500.0], [5000.0, 2008.0]), 2008.0),
            (([5000.0, 1992.0], [5000.0, 800.0]), 2000.0),
        ] {
            for (deg, off) in MOTIONS {
                let t = rigid(deg, off);
                let (lo, hi) = (t([5000.0, start_y]), t([5000.0, 2900.0]));
                let tol = coord_tol(off);
                let near = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]) < tol;
                for order in [[jamb, copy], [copy, jamb]] {
                    let mut lines = two_rooms(&[]);
                    let _jamb = lines.remove(4);
                    lines.insert(0, order[0]);
                    lines.push(order[1]);
                    let out = bridges(&lines, deg, off);
                    assert_eq!(out.len(), 1, "deg={deg} order={order:?} bridges={out:?}");
                    let (p, q) = out[0];
                    assert!(
                        (near(p, lo) && near(q, hi)) || (near(p, hi) && near(q, lo)),
                        "deg={deg} order={order:?} bridges={out:?}"
                    );
                }
            }
        }
    }

    fn gridline_kept(extra: &[Line], deg: f64, off: [f64; 2]) -> Vec<usize> {
        let t = rigid(deg, off);
        let mut lines = HALL.to_vec();
        lines.extend_from_slice(extra);
        let segs: Vec<RawSeg> = lines.iter().map(|&(a, b)| seg(t(a), t(b))).collect();
        let idx: Vec<usize> = (0..segs.len()).collect();
        let mut kept = filter_overhanging_gridlines(&segs, &idx, SNAP, 300.0);
        kept.sort_unstable();
        kept
    }

    #[test]
    fn a_gridline_drawn_twice_is_still_filtered_as_a_gridline() {
        // A vertical axis crossing the hall and overhanging 1 m past both walls. Its copies (full,
        // reversed, or off by less than SNAP at both ends) must not shield each other's ends.
        let axis = ([4000.0, -1000.0], [4000.0, 9000.0]);
        for (deg, off) in MOTIONS {
            for extra in [
                vec![axis],
                vec![axis, axis],
                vec![axis, (axis.1, axis.0)],
                vec![axis, ([4000.0, -1005.0], [4000.0, 8995.0])],
                vec![axis, axis, (axis.1, axis.0)],
            ] {
                let kept = gridline_kept(&extra, deg, off);
                assert_eq!(kept, vec![0, 1, 2, 3], "deg={deg} extra={extra:?}");
            }
        }
    }

    #[test]
    fn a_doubled_crossing_stroke_counts_as_one_gridline_crossing() {
        // A 2 m cross of free wall strokes drawn 1-3 times in place: each arm is crossed only by
        // the other arm (and its copies), i.e. by one line, so it is never a gridline and every
        // copy stays in the wall set, as the single cross does.
        for (deg, off) in MOTIONS {
            for copies in 1..=3usize {
                let mut extra = Vec::new();
                for _ in 0..copies {
                    extra.push(([1000.0, 2000.0], [3000.0, 2000.0]));
                    extra.push(([2000.0, 1000.0], [2000.0, 3000.0]));
                }
                let kept = gridline_kept(&extra, deg, off);
                let all: Vec<usize> = (0..4 + extra.len()).collect();
                assert_eq!(kept, all, "deg={deg} copies={copies}");
            }
            // A free stub crossing only the bottom wall, which is drawn twice: still one crossing.
            let stub = ([4000.0, -1000.0], [4000.0, 1000.0]);
            let kept = gridline_kept(&[([0.0, 0.0], [10000.0, 0.0]), stub], deg, off);
            assert_eq!(kept, vec![0, 1, 2, 3, 4, 5], "deg={deg}");
            // A real axis crossing both the doubled bottom wall and the top wall is still dropped.
            let axis = ([4000.0, -1000.0], [4000.0, 9000.0]);
            let kept = gridline_kept(&[([0.0, 0.0], [10000.0, 0.0]), axis], deg, off);
            assert_eq!(kept, vec![0, 1, 2, 3, 4], "deg={deg}");
        }
    }

    #[test]
    fn a_doubled_partition_ending_on_walls_is_not_a_gridline() {
        // Negative: a partition wall drawn twice that ends on the perimeter walls, and a doubled
        // axis with one end tied to a short transverse wall, stay walls.
        for (deg, off) in MOTIONS {
            let part = ([4000.0, 0.0], [4000.0, 8000.0]);
            let kept = gridline_kept(&[part, part], deg, off);
            assert_eq!(kept, vec![0, 1, 2, 3, 4, 5], "deg={deg}");
            let axis = ([4000.0, -1000.0], [4000.0, 9000.0]);
            let tie = ([3700.0, 9000.0], [4300.0, 9000.0]);
            let kept = gridline_kept(&[axis, axis, tie], deg, off);
            assert_eq!(kept, vec![0, 1, 2, 3, 4, 5, 6], "deg={deg}");
        }
    }

    #[test]
    fn a_sliver_left_on_a_jamb_is_a_copy_not_a_junction() {
        for (deg, off) in MOTIONS {
            let t = rigid(deg, off);
            let (foot, jamb) = (t([5000.0, 0.0]), t([5000.0, 2000.0]));
            let (dx, dy) = (jamb[0] - foot[0], jamb[1] - foot[1]);
            let len = dx.hypot(dy);
            let out = [dx / len, dy / len];
            let frag =
                |a: [f64; 2], b: [f64; 2]| is_backing_fragment(jamb, out, &seg(t(a), t(b)), SNAP);
            // Slivers on the wall at the jamb: flush, reversed, 0.5 mm off the line, 4 mm past.
            assert!(frag([5000.0, 1985.0], [5000.0, 2000.0]), "{deg}");
            assert!(frag([5000.0, 2000.0], [5000.0, 1982.0]), "{deg}");
            assert!(frag([5000.5, 1990.0], [5000.5, 2004.0]), "{deg}");
            // Not slivers: a transverse tick, one running past the jamb, a point, a long stroke.
            assert!(!frag([4995.0, 2000.0], [5005.0, 2000.0]), "{deg}");
            assert!(!frag([5000.0, 1995.0], [5000.0, 2012.0]), "{deg}");
            assert!(!frag([5000.0, 2000.0], [5000.0, 2000.0]), "{deg}");
            assert!(!frag([5000.0, 1000.0], [5000.0, 2000.0]), "{deg}");

            // End to end: a sliver on the jamb leaves the single 900 mm doorway exactly as it is
            // without it; a sliver running past the jamb still closes it.
            let single = bridges(&two_rooms(&[]), deg, off);
            assert_eq!(single.len(), 1, "deg={deg}");
            for sliver in [
                ([5000.0, 1985.0], [5000.0, 2000.0]),
                ([5000.4, 2000.0], [5000.4, 1990.0]),
                ([5000.0, 2900.0], [5000.0, 2915.0]),
            ] {
                let out = bridges(&two_rooms(&[sliver]), deg, off);
                assert_eq!(out, single, "deg={deg} sliver={sliver:?}");
            }
            let past = ([5000.0, 1995.0], [5000.0, 2012.0]);
            let out = bridges(&two_rooms(&[past]), deg, off);
            assert!(out.is_empty(), "deg={deg} bridges={out:?}");
        }
    }
}
