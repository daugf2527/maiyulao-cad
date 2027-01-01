//! Pure-geometric wall bridging, strip interior-overlap pruning, and gridline-overhang
//! filtering for semantic room extraction (Issue #203).
//!
//! Strictly domain-lexicon-free (ZERO CJK/EN strings, ZERO production `.unwrap()`).
//! All geometric thresholds derive from `RoomClosureRules` (physical mm) and Euclidean
//! rigid-motion-invariant predicates (`dist_pt_seg`, dot products, interior point sampling).

use crate::scene_ir::point_in_polygon;
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};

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
        let mut t_hits: Vec<f64> = Vec::new();
        let mut crossed: Vec<usize> = Vec::new();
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
                let seen = crossed.iter().any(|&ci| {
                    let cs = &cand_segs[ci];
                    is_collinear_overlap(cs, os, snap_tol)
                        || is_collinear_overlap(os, cs, snap_tol)
                });
                if !seen {
                    crossed.push(oi);
                    t_hits.push(t);
                }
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

/// Whether `os` redraws part of the wall stroke `rep` in place, so it adds no wall of its own.
///
/// Both ends of `os` must lie within `tol` of the carrier line through `rep`, and `os` must either
/// be a collinear overlap of `rep` (`is_collinear_overlap`, the rule #1433 uses for gridline
/// copies) or, when it is too short to carry a direction of its own, lie inside `rep`'s span (up
/// to `tol`) and run along it rather than across it. This is a tolerance test, not an exact
/// endpoint test: a copy with jitter, a small lateral offset or a hair of rotation (all within
/// `tol`) repeats the wall exactly like a bit-identical one (#1374).
///
/// Not repeats: a stroke that only continues `rep` end to end (overlap `<= tol`), a branch, a
/// transverse stub, a parallel line further than `tol` away, a degenerate (zero-length) stroke,
/// and anything compared against a `rep` too short to carry a direction (`<= 2 * tol`).
fn repeats_stroke(rep: &RawSeg, os: &RawSeg, tol: f64) -> bool {
    if is_collinear_overlap(rep, os, tol) {
        return true;
    }
    let dx = rep.b[0] - rep.a[0];
    let dy = rep.b[1] - rep.a[1];
    let len = dx.hypot(dy);
    if len <= tol * 2.0 {
        return false;
    }
    let (ux, uy) = (dx / len, dy / len);
    let mut along = [0.0; 2];
    let mut across = [0.0; 2];
    for (k, q) in [os.a, os.b].into_iter().enumerate() {
        let rx = q[0] - rep.a[0];
        let ry = q[1] - rep.a[1];
        across[k] = rx * uy - ry * ux;
        along[k] = rx * ux + ry * uy;
        if across[k].abs() > tol {
            return false;
        }
    }
    let (lo, hi) = (along[0].min(along[1]), along[0].max(along[1]));
    lo >= -tol && hi <= len + tol && hi - lo > (across[0] - across[1]).abs()
}

/// Groups the single-line strokes into walls: every stroke joins the longest (then lowest-index)
/// stroke it repeats in place (`repeats_stroke`). Returns each wall's members, representative
/// first, and the wall index of every stroke in `sl_indices` (`usize::MAX` elsewhere).
///
/// A wall is measured once however many times it is drawn, so a COPY left in place, a partial or
/// reversed redraw, or a near-coincident duplicate changes nothing downstream (#1374).
fn group_repeated_strokes(
    cand_segs: &[RawSeg],
    sl_indices: &[usize],
    sl_tree: &RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    tol: f64,
) -> (Vec<Vec<usize>>, Vec<usize>) {
    let seg_len = |si: usize| {
        let s = &cand_segs[si];
        (s.b[0] - s.a[0]).hypot(s.b[1] - s.a[1])
    };
    let mut order: Vec<usize> = sl_indices.to_vec();
    order.sort_by(|&i, &j| seg_len(j).total_cmp(&seg_len(i)).then_with(|| i.cmp(&j)));
    let mut wall_of = vec![usize::MAX; cand_segs.len()];
    let mut walls: Vec<Vec<usize>> = Vec::new();
    for si in order {
        if wall_of[si] != usize::MAX {
            continue;
        }
        let w = walls.len();
        wall_of[si] = w;
        let rep = &cand_segs[si];
        let env = AABB::from_corners(
            [rep.a[0].min(rep.b[0]) - tol, rep.a[1].min(rep.b[1]) - tol],
            [rep.a[0].max(rep.b[0]) + tol, rep.a[1].max(rep.b[1]) + tol],
        );
        let mut copies: Vec<usize> = sl_tree
            .locate_in_envelope_intersecting(env)
            .map(|nb| nb.data)
            .filter(|&oi| wall_of[oi] == usize::MAX && repeats_stroke(rep, &cand_segs[oi], tol))
            .collect();
        copies.sort_unstable();
        let mut members = Vec::with_capacity(copies.len() + 1);
        members.push(si);
        for oi in copies {
            wall_of[oi] = w;
            members.push(oi);
        }
        walls.push(members);
    }
    (walls, wall_of)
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
    if sl_indices.len() < 2 {
        return;
    }
    let sl_snap = snap_tol.max(1e-9);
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

    // Collect degree-1 free endpoints of each wall (not touching any other wall within `sl_snap`).
    // A wall drawn several times in place is one wall: its ends are the outermost ends of its
    // copies, and its own copies are no junction there (#1374).
    let (walls, wall_of) = group_repeated_strokes(cand_segs, sl_indices, &sl_tree, sl_snap);
    let mut free_ends: Vec<(usize, [f64; 2], [f64; 2])> = Vec::new();
    for (w, members) in walls.iter().enumerate() {
        let s = &cand_segs[members[0]];
        let dx = s.b[0] - s.a[0];
        let dy = s.b[1] - s.a[1];
        let len = dx.hypot(dy);
        if len <= sl_snap * 2.0 {
            continue;
        }
        let ux = dx / len;
        let uy = dy / len;
        // The wall's ends lie on the representative's carrier line. A copy only moves an end when
        // it reaches past it by more than rounding, and then the end is its projection onto that
        // line: a near-coincident copy (laterally offset by up to `sl_snap`) flush with the
        // wall's end projects a rounding error past it far from the origin, and taking the copy's
        // own point there shifted the doorway by the copy's offset (#1374, #1385 CI).
        let mag = s.a[0].abs().max(s.a[1].abs()).max(s.b[0].abs()).max(s.b[1].abs());
        let slack = 64.0 * f64::EPSILON * (mag + len);
        let mut ends = [(0.0, s.a, [-ux, -uy]), (len, s.b, [ux, uy])];
        for &mi in &members[1..] {
            let m = &cand_segs[mi];
            for q in [m.a, m.b] {
                let along = (q[0] - s.a[0]) * ux + (q[1] - s.a[1]) * uy;
                let on_line = [s.a[0] + ux * along, s.a[1] + uy * along];
                if along < ends[0].0 - slack {
                    ends[0] = (along, on_line, ends[0].2);
                } else if along > ends[1].0 + slack {
                    ends[1] = (along, on_line, ends[1].2);
                }
            }
        }
        for (_, pt, out_dir) in ends {
            let env = AABB::from_corners(
                [pt[0] - sl_snap, pt[1] - sl_snap],
                [pt[0] + sl_snap, pt[1] + sl_snap],
            );
            let touches_other = sl_tree.locate_in_envelope_intersecting(env).any(|nb| {
                let oi = nb.data;
                let os = &cand_segs[oi];
                wall_of[oi] != w && dist_pt_seg(pt, os.a, os.b) <= sl_snap
            });
            if !touches_other {
                free_ends.push((w, pt, out_dir));
            }
        }
    }
    if free_ends.is_empty() {
        return;
    }

    free_ends.sort_by(|a, b| {
        a.1[0]
            .total_cmp(&b.1[0])
            .then_with(|| a.1[1].total_cmp(&b.1[1]))
            .then_with(|| a.2[0].total_cmp(&b.2[0]))
            .then_with(|| a.2[1].total_cmp(&b.2[1]))
    });

    let sl_g_min = g_min * 0.85;

    let seg_crosses_open_interior =
        |p0: [f64; 2], p1: [f64; 2], skip_a: usize, skip_b: usize| -> bool {
            // `skip_a` / `skip_b` are wall indices: every copy of the bridged walls is skipped.
            let env = AABB::from_corners(
                [p0[0].min(p1[0]) - sl_snap, p0[1].min(p1[1]) - sl_snap],
                [p0[0].max(p1[0]) + sl_snap, p0[1].max(p1[1]) + sl_snap],
            );
            let d = [p1[0] - p0[0], p1[1] - p0[1]];
            sl_tree.locate_in_envelope_intersecting(env).any(|nb| {
                let oi = nb.data;
                if wall_of[oi] == skip_a || wall_of[oi] == skip_b {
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
        let (sa, pa, da) = free_ends[i];
        let (sb, pb, db) = free_ends[j];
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
                .map(|(idx, &(_, pt, _))| GeomWithData::new(pt, idx))
                .collect(),
        );
        for (i, &(_, pa, _)) in free_ends.iter().enumerate() {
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
        out_bridges.push((free_ends[i].1, free_ends[j].1));
    }

    // Pass 2: Corner doorway ray-cast from remaining unused free wall ends into another wall
    for (idx, &(sa, pa, da)) in free_ends.iter().enumerate() {
        if used[idx] {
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
            if wall_of[oi] == sa {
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
            if !seg_crosses_open_interior(pa, hit, sa, wall_of[oi]) {
                used[idx] = true;
                out_bridges.push((pa, hit));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    const TOL: f64 = 10.0;

    #[test]
    fn repeats_stroke_accepts_exact_and_near_coincident_copies() {
        // A 2000 mm wall along +x; its jamb is at x = 2000.
        let wall = seg([0.0, 0.0], [2000.0, 0.0]);
        for copy in [
            seg([0.0, 0.0], [2000.0, 0.0]),       // bit-identical
            seg([2000.0, 0.0], [0.0, 0.0]),       // reversed
            seg([1000.0, 0.0], [2000.0, 0.0]),    // partial, sharing the jamb
            seg([0.0, 0.0], [2000.000_001, 0.0]), // endpoint jitter past the jamb
            seg([0.0, 0.0], [1999.999_999, 0.0]), // endpoint jitter short of the jamb
            seg([0.0, 0.5], [2000.0, 0.5]),       // 0.5 mm lateral offset
            seg([0.0, 0.0], [2000.0, 3.0]),       // a hair of rotation, still within TOL
            seg([1985.0, 0.0], [2000.0, 0.0]),    // 15 mm stub, too short for a direction
            seg([2000.0, 0.0], [2008.0, 0.0]),    // 8 mm blip past the jamb, within TOL
            seg([-100.0, 0.0], [2100.0, 0.0]),    // longer copy (the rep is not always longest)
        ] {
            assert!(repeats_stroke(&wall, &copy, TOL), "{:?} {:?}", copy.a, copy.b);
        }
    }

    #[test]
    fn repeats_stroke_rejects_junctions_and_other_walls() {
        let wall = seg([0.0, 0.0], [2000.0, 0.0]);
        for other in [
            seg([2000.0, 0.0], [2900.0, 0.0]),     // continuation end to end
            seg([1995.0, 0.0], [2900.0, 0.0]),     // continuation overlapping by <= TOL
            seg([2000.0, 0.0], [2000.0, 1000.0]),  // perpendicular wall at the jamb
            seg([2000.0, -5.0], [2000.0, 5.0]),    // 10 mm transverse tick at the jamb
            seg([1990.0, -8.0], [1996.0, 8.0]),    // short stub running across, not along
            seg([0.0, 0.0], [2000.0, 500.0]),      // branch
            seg([0.0, 30.0], [2000.0, 30.0]),      // parallel line 30 mm away
            seg([2000.0, 0.0], [2000.0, 0.0]),     // degenerate
        ] {
            assert!(!repeats_stroke(&wall, &other, TOL), "{:?} {:?}", other.a, other.b);
        }
        // A rep too short to carry a direction repeats nothing.
        let tick = seg([0.0, 0.0], [15.0, 0.0]);
        assert!(!repeats_stroke(&tick, &seg([0.0, 0.0], [15.0, 0.0]), TOL));
    }

    #[test]
    fn repeats_stroke_is_rigid_motion_invariant_far_from_the_origin() {
        for deg in [0.0_f64, 17.0, 45.0, 90.0, 137.0, 271.3] {
            let (s, c) = deg.to_radians().sin_cos();
            let t = |x: f64, y: f64| [x * c - y * s + 1.0e7, x * s + y * c - 1.0e7];
            let wall = seg(t(5000.0, 0.0), t(5000.0, 2000.0));
            assert!(repeats_stroke(&wall, &seg(t(5000.0, 2000.0), t(5000.0, 1000.0)), TOL), "{deg}");
            assert!(repeats_stroke(&wall, &seg(t(5000.5, 0.0), t(5000.5, 2000.0)), TOL), "{deg}");
            assert!(repeats_stroke(&wall, &seg(t(5000.0, 1990.0), t(5000.0, 2000.0)), TOL), "{deg}");
            assert!(!repeats_stroke(&wall, &seg(t(5000.0, 2000.0), t(5000.0, 2900.0)), TOL), "{deg}");
            assert!(!repeats_stroke(&wall, &seg(t(5000.0, 2000.0), t(4000.0, 2000.0)), TOL), "{deg}");
        }
    }

    #[test]
    fn group_repeated_strokes_keeps_distinct_walls_apart() {
        let segs = vec![
            seg([0.0, 0.0], [1000.0, 0.0]),      // 0: wall A
            seg([1000.0, 0.0], [0.0, 0.0]),      // 1: A reversed
            seg([1000.0, 0.0], [1900.0, 0.0]),   // 2: B, continues A end to end
            seg([0.0, 0.3], [600.0, 0.3]),       // 3: A, partial near-coincident
            seg([1000.0, 0.0], [1000.0, 900.0]), // 4: C, perpendicular at A's end
            seg([1000.0, 900.0], [1000.0, 0.0]), // 5: C reversed
        ];
        let idx: Vec<usize> = (0..segs.len()).collect();
        let tree = RTree::bulk_load(
            idx.iter()
                .map(|&i| {
                    let s = &segs[i];
                    GeomWithData::new(
                        Rectangle::from_corners(
                            [s.a[0].min(s.b[0]), s.a[1].min(s.b[1])],
                            [s.a[0].max(s.b[0]), s.a[1].max(s.b[1])],
                        ),
                        i,
                    )
                })
                .collect::<Vec<_>>(),
        );
        let (walls, wall_of) = group_repeated_strokes(&segs, &idx, &tree, TOL);
        assert_eq!(walls, vec![vec![0, 1, 3], vec![2], vec![4, 5]]);
        assert_eq!(wall_of, vec![0, 0, 1, 0, 2, 2]);
    }
}
