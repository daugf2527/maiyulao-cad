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

/// Axis-oriented double-line wall thickness strip (`u` tangent, `n` normal).
#[derive(Clone)]
pub(crate) struct WallStrip {
    pub u: [f64; 2],
    pub n: [f64; 2],
    pub t_min: f64,
    pub t_max: f64,
    pub n_min: f64,
    pub n_max: f64,
}

impl WallStrip {
    pub(crate) fn contains_point(&self, p: [f64; 2], margin: f64) -> bool {
        let t = p[0] * self.u[0] + p[1] * self.u[1];
        let nv = p[0] * self.n[0] + p[1] * self.n[1];
        t >= self.t_min - margin
            && t <= self.t_max + margin
            && nv >= self.n_min - margin
            && nv <= self.n_max + margin
    }

    pub(crate) fn to_ccw_poly(&self) -> Vec<[f64; 2]> {
        let p = |t: f64, nv: f64| -> [f64; 2] {
            [
                t * self.u[0] + nv * self.n[0],
                t * self.u[1] + nv * self.n[1],
            ]
        };
        let mut pts = vec![
            p(self.t_min, self.n_min),
            p(self.t_max, self.n_min),
            p(self.t_max, self.n_max),
            p(self.t_min, self.n_max),
        ];
        if crate::scene_ir::contour_signed_area(&pts) < 0.0 {
            pts.reverse();
        }
        pts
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
    col_segs: &[([f64; 2], [f64; 2])],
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
        let (ca, cb) = col_segs[nb.data];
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
                let d_end = (sa[0] - p0[0])
                    .hypot(sa[1] - p0[1])
                    .min((sa[0] - p1[0]).hypot(sa[1] - p1[1]))
                    .min((sb[0] - p0[0]).hypot(sb[1] - p0[1]))
                    .min((sb[0] - p1[0]).hypot(sb[1] - p1[1]));
                let d_mid = (oh.center[0] - mid[0]).hypot(oh.center[1] - mid[1]);
                d_end <= end_tol && d_mid <= reach + oh.radius
            } else {
                dist_pt_seg(oh.center, p0, p1) <= w_max + oh.radius
            }
        })
}

/// Pure geometric structural-gridline overhang filter (works with ZERO layer names / ZERO lexicons):
///
/// A structural axis/gridline drawn across a single-line plan cuts transversely through >= 2
/// non-parallel wall segments AND protrudes beyond the outermost crossings as free dangling tails
/// on BOTH ends (length >= `min_overhang`, e.g. 300mm). Genuine interior partition walls terminate
/// at perimeter walls without overhanging freely on both sides.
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
        // Check whether BOTH endpoints are free (not touching any other segment within snap_tol)
        let endpoint_free = |pt: [f64; 2]| -> bool {
            let env = AABB::from_corners(
                [pt[0] - snap_tol, pt[1] - snap_tol],
                [pt[0] + snap_tol, pt[1] + snap_tol],
            );
            !sl_tree.locate_in_envelope_intersecting(env).any(|nb| {
                let oi = nb.data;
                oi != si && dist_pt_seg(pt, cand_segs[oi].a, cand_segs[oi].b) <= snap_tol
            })
        };
        if !endpoint_free(s.a) || !endpoint_free(s.b) {
            kept.push(si);
            continue;
        }
        // Find transverse crossings along `s` in parameter `t ∈ (0, 1)`
        let env = AABB::from_corners(
            [s.a[0].min(s.b[0]) - snap_tol, s.a[1].min(s.b[1]) - snap_tol],
            [s.a[0].max(s.b[0]) + snap_tol, s.a[1].max(s.b[1]) + snap_tol],
        );
        let mut t_hits: Vec<f64> = Vec::new();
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
                t_hits.push(t);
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

    // Collect degree-1 free endpoints (not touching any other wall segment within `sl_snap`).
    let mut free_ends: Vec<(usize, [f64; 2], [f64; 2])> = Vec::new();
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
            let touches_other = sl_tree.locate_in_envelope_intersecting(env).any(|nb| {
                let oi = nb.data;
                if oi == si {
                    return false;
                }
                let os = &cand_segs[oi];
                dist_pt_seg(pt, os.a, os.b) <= sl_snap
            });
            if !touches_other {
                free_ends.push((si, pt, out_dir));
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

    // Pass 1: Facing free wall ends (arbitrary angle within `cos_face`)
    let mut pairs: Vec<(f64, usize, usize)> = Vec::new();
    for i in 0..free_ends.len() {
        let (sa, pa, da) = free_ends[i];
        for j in (i + 1)..free_ends.len() {
            let (sb, pb, db) = free_ends[j];
            if sa == sb {
                continue;
            }
            let vx = pb[0] - pa[0];
            let vy = pb[1] - pa[1];
            let dist = vx.hypot(vy);
            if dist < sl_g_min || dist > g_max {
                continue;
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
