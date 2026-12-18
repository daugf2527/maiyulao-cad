//! Extracted from `scene_ir.rs` — pure mechanical move, no behavior change.
#![allow(clippy::all)]
use super::*;

pub(crate) fn normalize_bbox(b: [f64; 4]) -> [f64; 4] {
    [b[0].min(b[2]), b[1].min(b[3]), b[0].max(b[2]), b[1].max(b[3])]
}

pub(crate) fn boxes_intersect(a: [f64; 4], b: [f64; 4]) -> bool {
    !(a[2] < b[0] || a[0] > b[2] || a[3] < b[1] || a[1] > b[3])
}

pub(crate) fn union_box(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

pub(crate) fn bbox_from_points(pts: &[[f64; 2]]) -> Option<[f64; 4]> {
    if pts.is_empty() {
        return None;
    }
    let mut b = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    for &[x, y] in pts {
        if !crate::coord_is_valid(x) || !crate::coord_is_valid(y) {
            return None;
        }
        b[0] = b[0].min(x);
        b[1] = b[1].min(y);
        b[2] = b[2].max(x);
        b[3] = b[3].max(y);
    }
    Some(b)
}

pub(crate) fn polyline_perimeter(pts: &[[f64; 2]], closed: bool) -> f64 {
    if pts.len() < 2 {
        return 0.0;
    }
    use geo::{Euclidean, Length};
    let next = pts.iter().skip(1).chain(closed.then_some(&pts[0]));
    pts.iter().zip(next).map(|(&a, &b)| Euclidean.length(&geo::Line::new(a, b))).sum()
}

pub(crate) fn contour_signed_area(pts: &[[f64; 2]]) -> f64 {
    signed_walk_area(pts.iter().copied())
}

// Keep the first vertex as a local origin for large world coordinates.
pub(crate) fn signed_walk_area(mut vertices: impl Iterator<Item = [f64; 2]>) -> f64 {
    let Some([ox, oy]) = vertices.next() else { return 0. };
    if !ox.is_finite() || !oy.is_finite() {
        return 0.;
    }
    let Some([x, y]) = vertices.next() else { return 0. };
    let (mut ax, mut ay) = (x - ox, y - oy);
    let mut sum = 0.;
    for [x, y] in vertices {
        let (bx, by) = (x - ox, y - oy);
        sum += ax * by - bx * ay;
        (ax, ay) = (bx, by);
    }
    0.5 * sum
}

/// Reuse the closed geo ring across output rows, keeping the world vertices intact.
#[derive(Default)]
pub(crate) struct RingBuffer(pub(crate) Vec<geo::Coord<f64>>);

impl RingBuffer {
    // Input rings omit closure. geo skips coincident neighbors, which must
    // instead send our original ring through the even-odd overlay.
    pub(crate) fn strict_orientation(&mut self, pts: &[[f64; 2]]) -> Option<geo::Orientation> {
        use geo::IsConvex;
        // Bound both products of coordinate differences before calling orient2d.
        let limit = f64::MAX.sqrt() / 4.;
        if pts.len() < 3 || pts.first() == pts.last() || pts.windows(2).any(|w| w[0] == w[1])
            || pts.iter().flatten().any(|v| !v.is_finite() || v.abs() > limit)
        {
            return None;
        }
        self.with_ring(pts, [0.; 2], |poly| {
            poly.exterior().convex_orientation(false, None)
                .filter(|&o| o != geo::Orientation::Collinear)
        })
    }

    pub(crate) fn with_ring<T>(
        &mut self,
        pts: &[[f64; 2]],
        [ox, oy]: [f64; 2],
        measure: impl FnOnce(&geo::Polygon<f64>) -> T,
    ) -> T {
        self.0.clear();
        self.0.reserve(pts.len() + 1);
        self.0.extend(pts.iter().map(|p| geo::Coord { x: p[0] - ox, y: p[1] - oy }));
        let polygon = geo::Polygon::new(geo::LineString(std::mem::take(&mut self.0)), vec![]);
        let result = measure(&polygon);
        let (ring, _) = polygon.into_inner();
        self.0 = ring.0;
        result
    }

    pub(crate) fn center(poly: &geo::Polygon<f64>, n: usize, area: f64, [ox, oy]: [f64; 2]) -> [f64; 2] {
        use geo::Centroid;
        if area > 0.0 && area.is_finite() {
            if let Some(p) = poly.centroid().filter(|p| p.x().is_finite() && p.y().is_finite()) {
                return [p.x() + ox, p.y() + oy];
            }
        }
        // Preserve the original vertex mean for degenerate rings, excluding geo's added closure.
        let pts = &poly.exterior().0[..n];
        let Some(first) = pts.first() else { return [ox, oy] };
        let sx: f64 = pts.iter().map(|p| p.x - first.x).sum();
        let sy: f64 = pts.iter().map(|p| p.y - first.y).sum();
        [first.x + sx / n as f64 + ox, first.y + sy / n as f64 + oy]
    }

    pub(crate) fn compute(&mut self, pts: &[[f64; 2]], origin: [f64; 2]) -> [f64; 2] {
        use geo::Area;
        self.with_ring(pts, origin, |poly| Self::center(poly, pts.len(), poly.unsigned_area(), origin))
    }
}

/// Only used for non-degenerate polygons with known positive unsigned area.
pub(crate) fn polygon_centroid(pts: &[[f64; 2]]) -> [f64; 2] {
    RingBuffer::default().compute(pts, [0.0; 2])
}

/// None denotes boundary contact. For crossings use the robust orientation
/// directly, since constructing a rounded X intercept can lose the entire gap.
#[inline]
pub(crate) fn ring_edge_crosses(
    p: [f64; 2], a: [f64; 2], b: [f64; 2], eps: f64, left: bool,
) -> Option<bool> {
    if p[1] < a[1].min(b[1]) - eps || p[1] > a[1].max(b[1]) + eps {
        return Some(false);
    }
    let straddles = (a[1] > p[1]) != (b[1] > p[1]);
    if p[0] < a[0].min(b[0]) - eps {
        return Some(straddles && !left);
    }
    if p[0] > a[0].max(b[0]) + eps {
        return Some(straddles && left);
    }
    let turn = orient2d_pt(a.into(), b.into(), p.into());
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let eps2 = eps * eps;
    if turn * turn <= eps2 * (dx * dx + dy * dy) {
        // Test the nearer end in its own coordinates, even for tiny edges.
        let (ax, ay) = (p[0] - a[0], p[1] - a[1]);
        let (bx, by) = (p[0] - b[0], p[1] - b[1]);
        let on_edge = if a == b || ax * dx + ay * dy < 0. {
            ax * ax + ay * ay <= eps2
        } else if bx * dx + by * dy > 0. {
            bx * bx + by * by <= eps2
        } else {
            true
        };
        if on_edge {
            return None;
        }
    }
    Some(straddles && ((turn > 0.) == (dy > 0.)) != left)
}

/// Boundary-inclusive query using a scale-relative tolerance derived from `poly`'s extent (#75).
pub fn point_in_polygon(px: f64, py: f64, poly: &[[f64; 2]]) -> bool {
    let eps = super::tol::polygon_boundary_eps(poly);
    point_in_or_on_polygon([px, py], poly, eps)
}

/// Includes segments contained in the rectangle and closed-ring boundary contacts.
pub(crate) fn polygon_edges_intersect_bbox(poly: &[[f64; 2]], bbox: [f64; 4]) -> bool {
    use geo::Intersects;
    let rect = geo::Rect::new([bbox[0], bbox[1]], [bbox[2], bbox[3]]);
    poly.iter().zip(poly.iter().cycle().skip(1))
        .any(|(&a, &b)| rect.intersects(&geo::Line::new(a, b)))
}

/// Fast O(N) check whether `doc` contains any `WIPEOUT` or external XREF block record (whose child
/// drawing may contain `WIPEOUT` masks, `P1-D`).
pub(crate) fn doc_has_any_wipeout_or_xref(doc: &CadDocument) -> bool {
    doc.block_records.iter().any(|br| {
        crate::fidelity_ext::is_xref_block(br)
            || br
                .entity_handles
                .iter()
                .any(|&h| matches!(doc.get_entity(h), Some(EntityType::Wipeout(_))))
    })
}

#[inline]
pub(crate) fn bbox_intersection_area(a: [f64; 4], b: [f64; 4]) -> f64 {
    let w = (a[2].min(b[2]) - a[0].max(b[0])).max(0.0);
    let h = (a[3].min(b[3]) - a[1].max(b[1])).max(0.0);
    w * h
}

/// Mark entities strictly behind higher-draw-order `WIPEOUT` masks (`V6-16`, `P1-7`, `P1-D`).
///
/// Entities in `entities` are ordered in canonical AutoCAD draw order (`SortOrderIndex`),
/// so index `i` is the draw rank. A non-`WIPEOUT` entity `e` at rank `i` is marked
/// `occluded_by_wipeout = true` iff higher-rank same-space `WIPEOUT` mask(s) (either a single
/// polygon or the geometric union of >= 2 adjacent/tiled masks) satisfy the area lower-bound
/// guard AND achieve >= 85% dense interior/segment coverage (immune to tiny corner stickers
/// while remaining seam-safe across tiled WIPEOUT boundaries).
pub(crate) fn apply_wipeout_occlusion(entities: &mut [SceneEntity]) -> usize {
    struct WipeoutMask<'a> {
        rank: usize,
        space: &'a str,
        bbox: [f64; 4],
        area: f64,
        is_axis_aligned_rect: bool,
        is_convex: bool,
        pts: &'a [[f64; 2]],
        clip: std::borrow::Cow<'a, [[f64; 2]]>,
    }
    let mut masks: Vec<WipeoutMask> = Vec::new();
    let mut ring_buffer = RingBuffer::default();
    for (rank, ent) in entities.iter().enumerate() {
        if ent.etype == "WIPEOUT" && ent.points.len() >= 3 {
            let area = contour_signed_area(&ent.points).abs();
            let area_floor = super::tol::area_zero_eps(ent.bbox);
            if area > area_floor {
                let is_convex = ring_buffer.strict_orientation(&ent.points).is_some();
                let bbox_a = (ent.bbox[2] - ent.bbox[0]).max(0.0)
                    * (ent.bbox[3] - ent.bbox[1]).max(0.0);
                let is_axis_aligned_rect = is_convex
                    && bbox_a > area_floor
                    && (area - bbox_a).abs() <= bbox_a * super::tol::REL_LOOP_CONTAINMENT_FRAC;
                masks.push(WipeoutMask {
                    rank,
                    space: &ent.space,
                    bbox: ent.bbox,
                    area,
                    is_axis_aligned_rect,
                    is_convex,
                    pts: &ent.points,
                    clip: ccw_ring(&ent.points),
                });
            }
        }
    }
    if masks.is_empty() {
        return 0;
    }

    let rtree_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = masks
        .iter()
        .enumerate()
        .map(|(mi, m)| {
            GeomWithData::new(
                Rectangle::from_corners([m.bbox[0], m.bbox[1]], [m.bbox[2], m.bbox[3]]),
                mi,
            )
        })
        .collect();
    let mask_tree = RTree::bulk_load(rtree_items);

    let eval_entity_coverage = |ent: &SceneEntity, pt_in_mask: &dyn Fn([f64; 2]) -> bool| -> bool {
        let bb = ent.bbox;
        let bw = (bb[2] - bb[0]).max(0.0);
        let bh = (bb[3] - bb[1]).max(0.0);
        if ent.closed && ent.points.len() >= 3 && ent.text.is_none() {
            // Dense 5x5 interior grid clipped to the closed polygon (with vertex+midpoint fallback for thin shapes)
            let fracs = [0.1, 0.3, 0.5, 0.7, 0.9];
            let poly_eps = super::tol::relative_span_eps(bw.max(bh), super::tol::REL_MASK_BOUNDARY_FRAC);
            let mut total_pts = 0usize;
            let mut inside_pts = 0usize;
            for &fx in &fracs {
                for &fy in &fracs {
                    let p = [bb[0] + bw * fx, bb[1] + bh * fy];
                    if point_in_or_on_polygon(p, &ent.points, poly_eps) {
                        total_pts += 1;
                        if pt_in_mask(p) {
                            inside_pts += 1;
                        }
                    }
                }
            }
            if total_pts >= 4 {
                return inside_pts * 20 >= total_pts * 17; // >= 85%
            }
            // Fallback for very slender/diagonal closed contours: vertices + edge midpoints
            let n = ent.points.len();
            let step = (n / 32).max(1);
            let mut tot = 0usize;
            let mut hit = 0usize;
            for i in (0..n).step_by(step) {
                let p0 = ent.points[i];
                let p1 = ent.points[(i + 1) % n];
                let mid = [0.5 * (p0[0] + p1[0]), 0.5 * (p0[1] + p1[1])];
                tot += 2;
                if pt_in_mask(p0) {
                    hit += 1;
                }
                if pt_in_mask(mid) {
                    hit += 1;
                }
            }
            return tot > 0 && hit * 20 >= tot * 17;
        }
        if ent.points.len() >= 2 && ent.text.is_none() {
            // Open polyline/line: sample both endpoints AND interior segment points so tiny endpoint stickers cannot erase a line
            let n_segs = ent.points.len() - 1;
            let seg_step = (n_segs / 16).max(1);
            let mut tot = 0usize;
            let mut hit = 0usize;
            for i in (0..n_segs).step_by(seg_step) {
                let p0 = ent.points[i];
                let p1 = ent.points[i + 1];
                for &t in &[0.0_f64, 0.25, 0.5, 0.75, 1.0] {
                    let p = [p0[0] + (p1[0] - p0[0]) * t, p0[1] + (p1[1] - p0[1]) * t];
                    tot += 1;
                    if pt_in_mask(p) {
                        hit += 1;
                    }
                }
            }
            return tot > 0 && hit * 20 >= tot * 17;
        }
        // Text / point-like entity: 5x5 dense interior grid (seam-safe, no brittle single-center veto)
        let fracs = [0.1, 0.3, 0.5, 0.7, 0.9];
        let mut inside = 0usize;
        for &fx in &fracs {
            for &fy in &fracs {
                let p = [bb[0] + bw * fx, bb[1] + bh * fy];
                if pt_in_mask(p) {
                    inside += 1;
                }
            }
        }
        inside >= 22 // >= 88%
    };

    let eval_entity_coverage_exact = |ent: &SceneEntity, clips: &[&[[f64; 2]]]| -> Option<bool> {
        if ent.text.is_some() || clips.is_empty() {
            return None;
        }
        if let Some(paths) = ent.hatch_paths.as_deref() {
            let filled = ent.filled_rings(paths);
            let total = filled.iter().map(|r| contour_signed_area(r)).sum::<f64>().abs();
            if total == 0. { return Some(false); }
            let covered = filled.overlay_as::<i64>(&clips, OverlayRule::Intersect, FillRule::NonZero);
            return Some(shapes_net_area_local(&covered) >= total * 0.85);
        }
        if ent.closed && ent.points.len() >= 3 {
            let total_area = contour_signed_area(&ent.points).abs();
            if total_area <= super::tol::area_zero_eps(ent.bbox) {
                return None;
            }
            // Exact i64 boolean intersection of entity polygon with union of higher-rank WIPEOUT masks
            let inter_shapes = clip_polygon_shapes_by_contours(&ent.points, clips);
            let covered_area = shapes_net_area_local(&inter_shapes);
            return Some(covered_area >= total_area * 0.85);
        }
        if ent.points.len() >= 2 {
            let total_len = polyline_perimeter(&ent.points, false);
            let span = (ent.bbox[2] - ent.bbox[0]).abs().max((ent.bbox[3] - ent.bbox[1]).abs());
            if total_len <= super::tol::relative_span_eps(span, super::tol::NUM_ZERO_EPS) {
                return None;
            }
            let covered_chains = clip_open_polyline_by_contours(&ent.points, clips);
            let covered_len: f64 = covered_chains
                .iter()
                .map(|c| polyline_perimeter(c, false))
                .sum();
            return Some(covered_len >= total_len * 0.85);
        }
        None
    };

    let mut occluded = Vec::new();
    let mut higher_cands: Vec<usize> = Vec::new();
    for (rank, ent) in entities.iter().enumerate() {
        if ent.etype == "WIPEOUT" || ent.etype == "VIEWPORT" {
            continue;
        }
        let bb = ent.bbox;
        let bw = (bb[2] - bb[0]).max(0.0);
        let bh = (bb[3] - bb[1]).max(0.0);
        let bbox_area = bw * bh;
        let ent_area = if ent.closed && ent.area.is_finite() && ent.area > 0.0 {
            ent.area
        } else {
            0.0
        };
        let env = AABB::from_corners([bb[0], bb[1]], [bb[2], bb[3]]);
        higher_cands.clear();
        let mut is_occluded = false;
        for cand in mask_tree.locate_in_envelope_intersecting(env) {
            let m = &masks[cand.data];
            if m.rank <= rank || m.space != ent.space {
                continue;
            }
            higher_cands.push(cand.data);
            let eps = super::tol::relative_span_eps(
                (m.bbox[2] - m.bbox[0]).max(m.bbox[3] - m.bbox[1]),
                super::tol::REL_MASK_BOUNDARY_FRAC,
            );
            if !bbox_contained_in(bb, m.bbox, eps) {
                continue;
            }
            if ent_area > 0.0 && m.area < ent_area * 0.85 {
                continue;
            }
            // O(1) exact geometric certificate: a convex axis-aligned rectangle containing `ent.bbox`
            // covers 100% of `ent`, and any convex polygon containing all 4 corners of `ent.bbox`
            // covers 100% of `ent` by convexity.
            if m.is_axis_aligned_rect {
                is_occluded = true;
                break;
            }
            if m.is_convex
                && point_in_or_on_polygon([bb[0], bb[1]], m.pts, eps)
                && point_in_or_on_polygon([bb[2], bb[1]], m.pts, eps)
                && point_in_or_on_polygon([bb[2], bb[3]], m.pts, eps)
                && point_in_or_on_polygon([bb[0], bb[3]], m.pts, eps)
            {
                is_occluded = true;
                break;
            }
            if let Some(exact) = eval_entity_coverage_exact(ent, &[m.clip.as_ref()]) {
                if exact {
                    is_occluded = true;
                    break;
                }
            } else {
                let pt_in_single = |p: [f64; 2]| -> bool { point_in_or_on_polygon(p, m.pts, eps) };
                if eval_entity_coverage(ent, &pt_in_single) {
                    is_occluded = true;
                    break;
                }
            }
        }
        // Multi-tile union check (`P1-7`, `P1-D`): exact i64 union clip for geometry, dense 5x5 grid for text
        if !is_occluded && higher_cands.len() >= 2 {
            let overlap_area_ub: f64 = higher_cands
                .iter()
                .map(|&mi| {
                    let m = &masks[mi];
                    m.area.min(bbox_intersection_area(bb, m.bbox))
                })
                .sum();
            let area_guard_ok = if ent_area > 0.0 {
                overlap_area_ub >= ent_area * 0.85
            } else if ent.text.is_some() && bbox_area > super::tol::area_zero_eps(bb) {
                overlap_area_ub >= bbox_area * 0.75
            } else {
                true
            };
            if area_guard_ok {
                let mask_slices: Vec<&[[f64; 2]]> = higher_cands
                    .iter()
                    .map(|&mi| masks[mi].clip.as_ref())
                    .collect();
                if let Some(exact) = eval_entity_coverage_exact(ent, &mask_slices) {
                    is_occluded = exact;
                } else {
                    let pt_in_union = |p: [f64; 2]| -> bool {
                        higher_cands.iter().any(|&mi| {
                            let m = &masks[mi];
                            let eps = super::tol::relative_span_eps(
                                (m.bbox[2] - m.bbox[0]).max(m.bbox[3] - m.bbox[1]),
                                super::tol::REL_MASK_BOUNDARY_FRAC,
                            );
                            p[0] >= m.bbox[0] - eps
                                && p[0] <= m.bbox[2] + eps
                                && p[1] >= m.bbox[1] - eps
                                && p[1] <= m.bbox[3] + eps
                                && point_in_or_on_polygon(p, m.pts, eps)
                        })
                    };
                    if eval_entity_coverage(ent, &pt_in_union) {
                        is_occluded = true;
                    }
                }
            }
        }
        if is_occluded {
            occluded.push(rank);
        }
    }
    let mask_count = masks.len();
    drop(masks);
    let occluded_cnt = occluded.len();
    for rank in occluded {
        entities[rank].occluded_by_wipeout = true;
    }
    crate::cad_trace!(
        "wipeout.occlude",
        "masks" => mask_count,
        "occluded_entities" => occluded_cnt
    );
    occluded_cnt
}

