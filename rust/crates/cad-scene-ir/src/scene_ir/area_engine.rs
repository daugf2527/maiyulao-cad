//! Extracted from `scene_ir.rs` — pure mechanical move, no behavior change.
use super::*;
pub(super) use cad_kernel::point_in_or_on_polygon;

/// Share the solver between components while reusing a caller-owned `FloatOverlay` allocation
/// across multiple entities (zero `thread_local!`, thread-safe).
pub(super) fn overlay_components_with_buf(
    rings: Vec<std::borrow::Cow<'_, [[f64; 2]]>>,
    style: acadrust::entities::HatchStyleType,
    solver: &mut Option<FloatOverlay<[f64; 2], i64>>,
) -> (f64, usize) {
    solve_components_inner(rings, style, true, solver, |_, _| {})
}

/// Keep the solver's opposite windings for shells and holes. Move output
/// buffers into the drawing or clipping pass, restoring world coordinates.
pub fn hatch_fill_paths(
    rings: Vec<std::borrow::Cow<'_, [[f64; 2]]>>,
    style: acadrust::entities::HatchStyleType,
) -> Vec<Vec<[f64; 2]>> {
    let mut out = Vec::new();
    let mut solver = None;
    solve_components_inner(rings, style, false, &mut solver, |bb, shapes| {
        for mut ring in shapes.into_iter().flatten() {
            for [x, y] in &mut ring {
                *x += bb[0];
                *y += bb[1];
            }
            out.push(ring);
        }
    });
    out
}

pub(super) fn solve_components(
    rings: Vec<std::borrow::Cow<'_, [[f64; 2]]>>,
    style: acadrust::entities::HatchStyleType,
    emit: impl FnMut([f64; 4], Vec<Vec<Vec<[f64; 2]>>>),
) -> (f64, usize) {
    let mut solver = None;
    solve_components_inner(rings, style, false, &mut solver, emit)
}

#[inline]
fn robust_turn(p0: [f64; 2], p1: [f64; 2], p2: [f64; 2]) -> f64 {
    robust::orient2d(
        robust::Coord { x: p0[0], y: p0[1] },
        robust::Coord { x: p1[0], y: p1[1] },
        robust::Coord { x: p2[0], y: p2[1] },
    )
}

#[inline]
fn is_collinear_backtrack(prev: [f64; 2], curr: [f64; 2]) -> bool {
    (prev[0] > 0.0 && curr[0] < 0.0)
        || (prev[0] < 0.0 && curr[0] > 0.0)
        || (prev[1] > 0.0 && curr[1] < 0.0)
        || (prev[1] < 0.0 && curr[1] > 0.0)
}

#[inline]
fn update_axis_reversals(d: f64, first: &mut i8, prev: &mut i8, changes: &mut usize) {
    if d == 0.0 {
        return;
    }
    let s = if d > 0.0 { 1 } else { -1 };
    if *first == 0 {
        *first = s;
    } else if *prev != s {
        *changes += 1;
    }
    *prev = s;
}

/// Exact O(n), zero-allocation check for a single non-self-intersecting convex polygon
/// (winding == 1) using Shewchuk's adaptive `robust::orient2d` predicate.
/// Returns false on any non-finite coordinate, concavity, collinear backtrack, or
/// multi-revolution loop (such as a pentagram), letting callers fall back to `i_overlay`.
pub(super) fn is_simple_convex_ring(pts: &[[f64; 2]]) -> bool {
    let mut end = pts.len();
    while end > 1 && pts[end - 1] == pts[0] {
        end -= 1;
    }
    if end < 3 {
        return false;
    }
    let (mut first_seg, mut prev_seg): (Option<([f64; 2], [f64; 2])>, Option<([f64; 2], [f64; 2])>) =
        (None, None);
    let (mut first_x, mut prev_x, mut x_changes) = (0i8, 0i8, 0usize);
    let (mut first_y, mut prev_y, mut y_changes) = (0i8, 0i8, 0usize);
    let (mut turn_sign, mut edge_count) = (0i8, 0usize);
    let mut step = |seg0: ([f64; 2], [f64; 2]), seg1: ([f64; 2], [f64; 2])| -> bool {
        let orient = robust_turn(seg0.0, seg0.1, seg1.1);
        if !orient.is_finite() {
            return false;
        }
        if orient == 0.0 {
            let prev_d = [seg0.1[0] - seg0.0[0], seg0.1[1] - seg0.0[1]];
            let curr_d = [seg1.1[0] - seg1.0[0], seg1.1[1] - seg1.0[1]];
            return !is_collinear_backtrack(prev_d, curr_d);
        }
        let s = if orient > 0.0 { 1 } else { -1 };
        if turn_sign == 0 {
            turn_sign = s;
            true
        } else {
            turn_sign == s
        }
    };
    for i in 0..end {
        let (a, b) = (pts[i], pts[(i + 1) % end]);
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        if !a[0].is_finite() || !a[1].is_finite() || !b[0].is_finite() || !b[1].is_finite()
            || !dx.is_finite() || !dy.is_finite()
        {
            return false;
        }
        if a == b {
            continue;
        }
        let seg = (a, b);
        edge_count += 1;
        if let Some(prev) = prev_seg {
            if !step(prev, seg) {
                return false;
            }
        } else {
            first_seg = Some(seg);
        }
        prev_seg = Some(seg);
        update_axis_reversals(dx, &mut first_x, &mut prev_x, &mut x_changes);
        update_axis_reversals(dy, &mut first_y, &mut prev_y, &mut y_changes);
    }
    let (Some(first), Some(last)) = (first_seg, prev_seg) else {
        return false;
    };
    if edge_count < 3 || !step(last, first) || turn_sign == 0 {
        return false;
    }
    if first_x != 0 && prev_x != first_x { x_changes += 1; }
    if first_y != 0 && prev_y != first_y { y_changes += 1; }
    x_changes <= 2 && y_changes <= 2
}

fn solve_components_inner(
    mut rings: Vec<std::borrow::Cow<'_, [[f64; 2]]>>,
    style: acadrust::entities::HatchStyleType,
    fast_area_only: bool,
    solver: &mut Option<FloatOverlay<[f64; 2], i64>>,
    mut emit: impl FnMut([f64; 4], Vec<Vec<Vec<[f64; 2]>>>),
) -> (f64, usize) {
    use acadrust::entities::HatchStyleType;
    let mut boxes = Vec::with_capacity(rings.len());
    rings.retain(|ring| {
        if let Some(b) = bbox_from_points(ring) {
            boxes.push(b);
            true
        } else {
            false
        }
    });
    let mut total = 0.;
    let mut count = 0;
    for group in partition_disjoint_bbox_components(&boxes, 1e-4) {
        let Some(bb) = group.iter().map(|&i| boxes[i]).reduce(union_box) else {
            continue;
        };
        if fast_area_only && group.len() == 1 {
            let ring = rings[group[0]].as_ref();
            if is_simple_convex_ring(ring) {
                let area = contour_signed_area(ring).abs();
                let eps = (bb[2] - bb[0]).hypot(bb[3] - bb[1]) * 1e-6;
                let (_, floor) = ring_tolerances(bb, eps);
                if area.is_finite() && area > floor {
                    total += area;
                    count += 1;
                    continue;
                }
                if style == HatchStyleType::Outer {
                    continue;
                }
            }
        }
        let mut local = Vec::with_capacity(group.len());
        for i in group {
            let mut pts = std::mem::take(&mut rings[i]);
            if bb[0] != 0. || bb[1] != 0. {
                for [x, y] in pts.to_mut() {
                    *x -= bb[0];
                    *y -= bb[1];
                }
            }
            if style != HatchStyleType::Normal && contour_signed_area(&pts) < 0. {
                pts.to_mut().reverse();
            }
            local.push(pts);
        }
        let solver = solver.get_or_insert_with(|| {
            FloatOverlay::<[f64; 2], i64>::new_empty(Default::default(), Default::default(), 0)
        });
        let shapes = match style {
            HatchStyleType::Normal | HatchStyleType::Ignore => {
                crate::cad_trace!("area.component_buffers",
                    "rings" => local.len(),
                    "borrowed_points" => local.iter().filter(|r| matches!(r, std::borrow::Cow::Borrowed(_)))
                        .map(|r| r.len()).sum::<usize>());
                let paths: Vec<&[_]> = local.iter().map(|r| r.as_ref()).collect();
                solver.reinit_with_subj(&paths);
                let rule = if style == HatchStyleType::Normal { FillRule::EvenOdd } else { FillRule::NonZero };
                solver.overlay(OverlayRule::Subject, rule)
            }
            HatchStyleType::Outer => {
                let eps = (bb[2] - bb[0]).hypot(bb[3] - bb[1]) * 1e-6;
                let mut ring_buffer = RingBuffer::default();
                let nodes: Vec<_> = local.into_iter().filter_map(|pts| {
                    let b = bbox_from_points(&pts)?;
                    let (tol, floor) = ring_tolerances(b, eps);
                    let area = contour_signed_area(&pts).abs();
                    (area.is_finite() && area > floor).then(|| {
                        ContourNode::from_ring(pts.into_owned(), b, area, None, tol, &mut ring_buffer)
                    })
                }).collect();
                let Some(depths) = compute_strict_containment_depths(&nodes, eps) else {
                    continue;
                };
                let mut layers = [Vec::new(), Vec::new()];
                for (node, depth) in nodes.into_iter().zip(depths) {
                    if let Some(layer) = layers.get_mut(depth) {
                        layer.push(node.pts);
                    }
                }
                if layers[0].is_empty() {
                    continue;
                }
                solver.reinit_with_subj_and_clip(&layers[0], &layers[1]);
                solver.overlay(OverlayRule::Difference, FillRule::NonZero)
            }
        };
        total += shapes_net_area_local(&shapes);
        count += shapes.len();
        emit(bb, shapes);
    }
    (total, count)
}

#[derive(Clone)]
pub(super) struct ContourNode {
    pub(super) input: usize,
    pub(super) origin_mag: f64,
    pub(super) spline_partition: Option<usize>,
    pub(super) sampled_bound: Option<Result<f64, &'static str>>,
    pub(super) pts: Vec<[f64; 2]>,
    pub(super) bbox: [f64; 4],
    pub(super) area: f64,
    pub(super) arc: Option<crate::transform::ProjectedArc>,
    pub(super) curve_segments: Option<Vec<PolyCurveSeg>>,
    pub(super) is_curved: bool,
    pub(super) is_convex: bool,
    pub(super) convex_ccw: bool,
    pub(super) is_axis_aligned_rect: bool,
    pub(super) faces: region_area::RingFaces,
}

impl ContourNode {
    #[cfg(test)]
    pub(super) fn new(
        pts: Vec<[f64; 2]>,
        bbox: [f64; 4],
        area: f64,
        arc: Option<crate::transform::ProjectedArc>,
        eps: f64,
    ) -> Self {
        Self::from_ring(pts, bbox, area, arc, eps, &mut RingBuffer::default())
    }

    pub(super) fn from_ring(
        pts: Vec<[f64; 2]>,
        bbox: [f64; 4],
        area: f64,
        arc: Option<crate::transform::ProjectedArc>,
        eps: f64,
        buffer: &mut RingBuffer,
    ) -> Self {
        let orientation = buffer.strict_orientation(&pts);
        let is_convex = orientation.is_some();
        let convex_ccw = orientation == Some(geo::Orientation::CounterClockwise);
        let b_area = (bbox[2] - bbox[0]) * (bbox[3] - bbox[1]);
        let corner_tol = (eps * 1e-3).max(1e-12);
        let is_axis_aligned_rect = is_convex
            && pts.len() == 4
            && b_area > 0.0
            && (area - b_area).abs() <= b_area * 1e-9
            && pts.iter().all(|&[x, y]| {
                ((x - bbox[0]).abs() <= corner_tol || (x - bbox[2]).abs() <= corner_tol)
                    && ((y - bbox[1]).abs() <= corner_tol || (y - bbox[3]).abs() <= corner_tol)
            });
        let is_curved = arc.is_some();
        Self {
            input: 0,
            origin_mag: 0.0,
            spline_partition: None,
            sampled_bound: None,
            pts,
            bbox,
            area,
            arc,
            curve_segments: None,
            is_curved,
            is_convex,
            convex_ccw,
            is_axis_aligned_rect,
            faces: Default::default(),
        }
    }

    #[inline]
    pub(super) fn with_curved(mut self, curved: bool) -> Self {
        self.is_curved |= curved;
        self
    }

    #[inline]
    pub(super) fn with_curve_segments(mut self, segs: Option<Vec<PolyCurveSeg>>) -> Self {
        if segs.is_some() {
            self.is_curved = true;
        }
        self.curve_segments = segs;
        self
    }
}

/// Single-threaded `i_overlay` solver for small 2-polygon predicates called inside outer Rayon
/// loops, avoiding nested Rayon `par_sort` futex contention.
pub(super) const SINGLE_THREAD_OVERLAY_SOLVER: Solver = Solver {
    strategy: Strategy::Auto,
    precision: Precision::HIGH,
    multithreading: None,
};

pub(super) type EdgeRTree = RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>;

pub(super) fn build_polygon_edge_rtree(pts: &[[f64; 2]]) -> EdgeRTree {
    let n = pts.len();
    let items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = (0..n)
        .map(|i| {
            let a = pts[i];
            let b = pts[if i + 1 == n { 0 } else { i + 1 }];
            GeomWithData::new(
                Rectangle::from_corners(
                    [a[0].min(b[0]), a[1].min(b[1])],
                    [a[0].max(b[0]), a[1].max(b[1])],
                ),
                i,
            )
        })
        .collect();
    RTree::bulk_load(items)
}

#[inline]
pub(super) fn indexed_point_test(
    p: [f64; 2],
    outer: &ContourNode,
    tree: &EdgeRTree,
    eps: f64,
) -> bool {
    use std::ops::ControlFlow;
    let [px, py] = p;
    if px < outer.bbox[0] - eps || px > outer.bbox[2] + eps
        || py < outer.bbox[1] - eps || py > outer.bbox[3] + eps
    {
        return false;
    }
    // Query the shorter horizontal ray. The complementary half-open
    // comparison assigns vertex hits to the same side in both directions.
    let left = px - outer.bbox[0] < outer.bbox[2] - px;
    let (lo, hi) = if left { (outer.bbox[0], px) } else { (px, outer.bbox[2]) };
    let env = AABB::from_corners([lo - eps, py - eps], [hi + eps, py + eps]);
    let mut inside = false;
    let on_edge = tree.locate_in_envelope_intersecting_int(env, |cand| {
        let idx = cand.data;
        let a = outer.pts[idx];
        let b = outer.pts[if idx + 1 == outer.pts.len() { 0 } else { idx + 1 }];
        let Some(crosses) = ring_edge_crosses(p, a, b, eps, left) else {
            return ControlFlow::Break(());
        };
        inside ^= crosses;
        ControlFlow::Continue(())
    });
    on_edge.is_break() || inside
}

#[inline]
pub(super) fn point_in_or_on_polygon_fast(
    p: [f64; 2],
    outer: &ContourNode,
    eps: f64,
    tree: Option<&EdgeRTree>,
) -> bool {
    match tree {
        Some(t) => indexed_point_test(p, outer, t, eps),
        None => point_in_or_on_polygon(p, &outer.pts, eps),
    }
}

#[inline]
pub(super) fn in_convex_halfspaces<const STRICT: bool>(p: [f64; 2], outer: &ContourNode) -> bool {
    let n = outer.pts.len();
    let mut a = outer.pts[n - 1];
    for &b in &outer.pts {
        let l = (b[0] - a[0]) * (p[1] - a[1]);
        let r = (b[1] - a[1]) * (p[0] - a[0]);
        let inward = if outer.convex_ccw { l - r } else { r - l };
        if !inward.is_finite() || inward < 0.0
            || (STRICT && inward <= 8.0 * f64::EPSILON * (l.abs() + r.abs()))
        {
            return false;
        }
        a = b;
    }
    true
}

/// A segment outside a supporting line cannot cross the interior of a convex face.
/// Shared vertices are exact in the noded graph. For other points require a
/// rounding margin, leaving ambiguous intersections to the overlay solver.
pub(super) fn outside_convex_face(a: [f64; 2], b: [f64; 2], face: &ContourNode) -> bool {
    let mut u = face.pts[face.pts.len() - 1];
    for &v in &face.pts {
        let separated = |p: [f64; 2]| {
            if p == u || p == v {
                return true;
            }
            let left = (v[0] - u[0]) * (p[1] - u[1]);
            let right = (v[1] - u[1]) * (p[0] - u[0]);
            let cross = if face.convex_ccw { left - right } else { right - left };
            cross < -8.0 * f64::EPSILON * (left.abs() + right.abs())
        };
        if separated(a) && separated(b) {
            return true;
        }
        u = v;
    }
    false
}

/// True iff `inner` is strictly contained within `outer` (allowing shared/touching boundaries
/// inward, NEVER partial overlap sticking outside `outer`). Uses O(1) axis-aligned rect,
/// exact Jordan Curve Theorem zero-edge-intersection, and exact convex half-space certificates
/// before measuring the uncovered area with a reusable single-threaded overlay.
pub(super) fn polygon_strictly_contained_in_with_tree(
    inner: &ContourNode,
    outer: &ContourNode,
    eps: f64,
    outer_edge_tree: Option<&EdgeRTree>,
    overlay: &mut FloatOverlay<[f64; 2], i64>,
) -> bool {
    if outer.area <= inner.area {
        return false;
    }
    if !bbox_contained_in(inner.bbox, outer.bbox, eps) {
        return false;
    }
    // Certificate 1 (O(1)): exact axis-aligned rectangle outer containing inner's bbox strictly.
    if outer.is_axis_aligned_rect
        && inner.bbox[0] >= outer.bbox[0]
        && inner.bbox[1] >= outer.bbox[1]
        && inner.bbox[2] <= outer.bbox[2]
        && inner.bbox[3] <= outer.bbox[3]
    {
        return true;
    }
    // Certificate 2 (Jordan Curve Theorem — works for ANY arbitrarily complex concave outer):
    // If NO edge of `outer` intersects `inner.bbox ± eps`, then `inner` is completely disjoint
    // from `∂outer`, so even-odd parity is constant across `inner` -> 1 point test is 100% exact!
    let min_x = inner.bbox[0] - eps;
    let min_y = inner.bbox[1] - eps;
    let max_x = inner.bbox[2] + eps;
    let max_y = inner.bbox[3] + eps;
    let boundary_near = if let Some(tree) = outer_edge_tree {
        use geo::Intersects;
        let rect = geo::Rect::new([min_x, min_y], [max_x, max_y]);
        let env = AABB::from_corners([min_x, min_y], [max_x, max_y]);
        let n = outer.pts.len();
        tree.locate_in_envelope_intersecting_int(env, |cand| {
            let idx = cand.data;
            let a = outer.pts[idx];
            let b = outer.pts[if idx + 1 == n { 0 } else { idx + 1 }];
            if rect.intersects(&geo::Line::new(a, b)) {
                std::ops::ControlFlow::Break(())
            } else {
                std::ops::ControlFlow::Continue(())
            }
        }).is_break()
    } else {
        polygon_edges_intersect_bbox(&outer.pts, [min_x, min_y, max_x, max_y])
    };
    if !boundary_near {
        return inner
            .pts
            .first()
            .is_some_and(|&p0| point_in_or_on_polygon_fast(p0, outer, eps, outer_edge_tree));
    }

    let any_nearby_edge = |test: &dyn Fn(usize) -> bool| {
        if let Some(tree) = outer_edge_tree {
            let env = AABB::from_corners([min_x, min_y], [max_x, max_y]);
            tree.locate_in_envelope_intersecting_int(env, |e| {
                if test(e.data) {
                    std::ops::ControlFlow::Break(())
                } else {
                    std::ops::ControlFlow::Continue(())
                }
            }).is_break()
        } else {
            (0..outer.pts.len()).any(test)
        }
    };

    // An inscribed display chord can hide a protruding cap. A straight
    // boundary entering the open unit disk rules out containment. Only
    // allow world-coordinate + change-of-basis roundoff, not the drafting gap.
    if let Some(arc) = inner.support().filter(|_| !outer.is_curved) {
        use geo::{Distance, Euclidean};
        use nalgebra::{Matrix2, Vector2};
        let axes = Matrix2::new(arc.u.0, arc.v.0, arc.u.1, arc.v.1);
        if let Some(inv) = axes.try_inverse() {
            let coord_mag = inner.origin_mag.max(outer.origin_mag)
                + arc.center.0.hypot(arc.center.1)
                + axes.norm();
            let margin = 8192. * f64::EPSILON * coord_mag * inv.norm();
            let local = |[x, y]: [f64; 2]| {
                let p = inv * Vector2::new(x - arc.center.0, y - arc.center.1);
                geo::Coord { x: p.x, y: p.y }
            };
            if margin < 0.5 && any_nearby_edge(&|i| {
                let a = local(outer.pts[i]);
                let b = local(outer.pts[(i + 1) % outer.pts.len()]);
                Euclidean.distance(&geo::Point::new(0., 0.), &geo::Line::new(a, b)) < 1. - margin
            }) {
                crate::cad_trace!("area.conic_boundary_crossing",
                    "inner" => inner.input, "outer" => outer.input, "unit_margin" => margin);
                return false;
            }
            if margin < 0.5 {
                return point_in_or_on_polygon_fast(arc.center.into(), outer, 0., outer_edge_tree);
            }
        }
    }

    // Boundary-touching/crossing candidate: reject outside vertices before overlay.
    if inner
        .pts
        .iter()
        .any(|&p| !point_in_or_on_polygon_fast(p, outer, eps, outer_edge_tree))
    {
        return false;
    }
    // Certificate 3 (Convexity): if `outer` is strictly convex and every vertex of `inner`
    // lies in all inward half-spaces of `outer`, then by convexity the entire `inner` lies in `outer`.
    if outer.is_convex
        && inner
            .pts
            .iter()
            .all(|&p| in_convex_halfspaces::<false>(p, outer))
    {
        return true;
    }

    // Adjacent faces in a planar subdivision often share every vertex. If
    // no outer edge can enter the convex interior, parity is constant there.
    let allowance = inner.area * CONTAINMENT_ALLOWANCE;
    if inner.is_convex && inner.pts.len() <= 16 {
        let clear = |i: usize| outside_convex_face(
            outer.pts[i], outer.pts[(i + 1) % outer.pts.len()], inner,
        );
        let separated = !any_nearby_edge(&|i| !clear(i));
        if separated && contour_signed_area(&inner.pts).abs() > allowance {
            let p = polygon_centroid(&inner.pts);
            if in_convex_halfspaces::<true>(p, inner) {
                // Every outer edge was separated from the open interior.
                // The graph's snap tolerance may exceed this face's width.
                // Use parity at the certified interior witness without snapping.
                return point_in_or_on_polygon_fast(p, outer, 0.0, outer_edge_tree);
            }
        }
    }
    // CAD arc/chord drafting rounding can leave a microscopic sliver (e.g. 1e-7) of an inner hole
    // outside a shared curved boundary; accept containment iff `Area(inner \ outer) <= 1e-4 * inner.area`
    // (all vertices were already verified within `eps` of `outer` above).
    overlay.reinit_with_subj_and_clip(&inner.pts, &outer.pts);
    let diff_shapes = overlay.overlay(OverlayRule::Difference, FillRule::EvenOdd);
    shapes_net_area_local(&diff_shapes) <= allowance
}

/// Whether `inner` nests in the larger `outer`, or `None` when their curves leave that open.
pub(super) fn strictly_contains(
    outer: &ContourNode,
    inner: &ContourNode,
    eps: f64,
    outer_edge_tree: Option<&EdgeRTree>,
    overlay: &mut FloatOverlay<[f64; 2], i64>,
) -> Option<bool> {
    // An overlay's uncovered-area allowance can exceed the entire
    // annulus. A failed containment proof is not proof of overlap.
    let origin_mag = inner.origin_mag.max(outer.origin_mag);
    match (inner.support(), outer.support()) {
        (Some(a), Some(b)) => {
            contour_identity::inside_conic(a, b, inner.area, outer.area, origin_mag)
        }
        (None, Some(b)) if !inner.is_curved => {
            contour_identity::contains_polygon(b, &inner.pts, inner.area, outer.area, origin_mag)
        }
        // The allowance below cannot mistake a face in a hole for a second copy of it.
        _ if outer.area <= inner.area * (1. + CONTAINMENT_ALLOWANCE)
            && !inner.faces.opposes(&outer.faces) =>
        {
            narrow_containment(inner, outer)
        }
        _ => Some(polygon_strictly_contained_in_with_tree(inner, outer, eps, outer_edge_tree, overlay)),
    }
}

/// Compute longest-path nesting depth in the strict-containment DAG for a set of local contours:
/// `depth(i) = 0` if no contour strictly contains `i`, else `1 + max_{j strictly contains i} depth(j)`.
/// Overlapping outer contours both have `depth = 0`; a hole inside their intersection has `depth = 1`.
pub(super) fn compute_strict_containment_depths(nodes: &[ContourNode], eps: f64) -> Option<Vec<usize>> {
    compute_strict_containment_depths_budgeted(nodes, eps, None)
}

pub(super) fn compute_strict_containment_depths_budgeted(
    nodes: &[ContourNode],
    eps: f64,
    loop_budget: Option<&overlay_budget::LoopWorkBudget>,
) -> Option<Vec<usize>> {
    let k = nodes.len();
    if k == 0 {
        return Some(Vec::new());
    }
    if let Some(lb) = loop_budget {
        if !lb.charge_work(k as u64, "containment_nesting") {
            return None;
        }
    }
    // Process in area-descending order (topological order of strict containment DAG).
    let mut order: Vec<usize> = (0..k).collect();
    order.sort_by(|&a, &b| nodes[b].area.total_cmp(&nodes[a].area));

    // A parent must have strictly larger area, even when its box matches.
    // Index that monotone condition so entire subtrees can be discarded.
    type ParentBox = GeomWithData<Rectangle<[f64; 3]>, usize>;
    let items: Vec<ParentBox> = (0..k)
        .map(|i| {
            let b = nodes[i].bbox;
            let a = nodes[i].area;
            GeomWithData::new(Rectangle::from_corners([b[0], b[1], a], [b[2], b[3], a]), i)
        })
        .collect();
    let tree = RTree::bulk_load(items);

    // Lazy per-outer-node edge R*-Trees (built on demand only when a polygon with >= 16 vertices
    // is actually queried as a candidate parent).
    let mut outer_edge_trees: Vec<Option<EdgeRTree>> = vec![None; k];
    let mut depths = vec![0usize; k];
    struct PossibleParent([f64; 4], f64, f64);
    impl rstar::SelectionFunction<ParentBox> for PossibleParent {
        fn should_unpack_parent(&self, env: &AABB<[f64; 3]>) -> bool {
            let [x0, y0, _] = env.lower();
            let [x1, y1, max_area] = env.upper();
            max_area > self.2 && bbox_contained_in(self.0, [x0, y0, x1, y1], self.1)
        }
    }
    let mut cands: Vec<usize> = Vec::new();
    let mut overlay = FloatOverlay::new_empty(Default::default(), SINGLE_THREAD_OVERLAY_SOLVER, 0);
    let mut candidates = 0usize;
    let mut tested = 0usize;
    let mut visits = 0usize;
    for (rank, &i) in order.iter().enumerate() {
        if rank.is_multiple_of(128) && cad_kernel::request_ctx::request_cancelled() {
            if let Some(lb) = loop_budget {
                lb.mark_cancelled();
            }
            return None;
        }
        if rank > 0 && rank % 10000 == 0 {
            crate::cad_trace!("area.nesting_progress", "done" => rank, "total" => k,
                "visits" => visits, "candidates" => candidates, "tested" => tested);
        }
        let bi = nodes[i].bbox;
        let area_i = nodes[i].area;
        cands.clear();
        let mut step_visits = 0u64;
        for cand in tree.locate_with_selection_function(PossibleParent(bi, eps, area_i)) {
            visits += 1;
            step_visits += 1;
            let j = cand.data;
            if j != i && nodes[j].area > area_i && bbox_contained_in(bi, nodes[j].bbox, eps) {
                cands.push(j);
            }
        }
        if let Some(lb) = loop_budget {
            if step_visits > 0 && !lb.charge_work(step_visits, "containment_nesting") {
                return None;
            }
        }
        candidates += cands.len();
        if cands.is_empty() {
            continue;
        }
        // Sort candidates by already-computed `depths[j]` descending (tie-break smallest area first):
        // the FIRST containing parent is guaranteed to maximize `best_parent_depth` -> immediate break!
        if cands.len() > 1 {
            cands.sort_unstable_by(|&a, &b| {
                depths[b]
                    .cmp(&depths[a])
                    .then_with(|| nodes[a].area.total_cmp(&nodes[b].area))
                    .then_with(|| a.cmp(&b))
            });
        }
        for &j in &cands {
            tested += 1;
            if tested.is_multiple_of(32) && cad_kernel::request_ctx::request_cancelled() {
                if let Some(lb) = loop_budget {
                    lb.mark_cancelled();
                }
                return None;
            }
            if let Some(lb) = loop_budget {
                let test_cost = if nodes[j].is_axis_aligned_rect {
                    4
                } else {
                    ((nodes[i].pts.len() + nodes[j].pts.len()) as u64 / 2).max(8)
                };
                if !lb.charge_work(test_cost, "containment_nesting") {
                    return None;
                }
            }
            if !nodes[j].is_axis_aligned_rect
                && nodes[j].pts.len() >= 16
                && outer_edge_trees[j].is_none()
            {
                outer_edge_trees[j] = Some(build_polygon_edge_rtree(&nodes[j].pts));
            }
            if strictly_contains(&nodes[j], &nodes[i], eps, outer_edge_trees[j].as_ref(), &mut overlay)? {
                depths[i] = depths[j] + 1;
                break;
            }
        }
    }
    Some(depths)
}

/// Input points are already posed in the active space. Keep exact conic / bulge-polyline
/// curve sources and whether the contour originates from curved geometry until Boolean union,
/// where the scale, conflicting contours, and unified `AREA_REL_ERROR` discretization are known.
pub(super) type AreaContour = (
    Vec<[f64; 2]>,
    Option<f64>,
    Option<crate::transform::ProjectedArc>,
    Option<Vec<PolyCurveSeg>>,
    bool,
    region_area::RingFaces,
);

pub(super) const AREA_REL_ERROR: f64 = 8e-7;
pub(super) const MAX_OVERLAY_CONIC_POINTS: usize = 1_048_576;

/// An inscribed affine n-gon loses the fraction 1 - sin(t)/t <= t²/6,
/// t = 2π/n. Bound the sum of deficits by a share of the largest known area.
pub(super) fn overlay_steps(area_ratio: f64) -> usize {
    ((TAU * (area_ratio / (6.0 * AREA_REL_ERROR)).sqrt()).ceil() as usize).max(8)
}

pub(super) fn overlay_conic(arc: &crate::transform::ProjectedArc, steps: usize) -> Vec<[f64; 2]> {
    arc.samples(steps, false).map(|(x, y)| [x, y]).collect()
}

pub(super) fn poly_curve_arc_area(segs: &[PolyCurveSeg]) -> f64 {
    segs.iter()
        .filter_map(|seg| match seg {
            PolyCurveSeg::Arc(a) | PolyCurveSeg::Shallow(a, _) => Some(0.5 * a.sweep.abs() * a.det().abs()),
            PolyCurveSeg::Line(_, _) => None,
        })
        .sum()
}

pub(super) fn poly_curve_bbox(segs: &[PolyCurveSeg]) -> Option<[f64; 4]> {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for seg in segs {
        match *seg {
            PolyCurveSeg::Line(p0, p1) => {
                for [x, y] in [p0, p1] {
                    if x.is_finite() && y.is_finite() {
                        min_x = min_x.min(x);
                        min_y = min_y.min(y);
                        max_x = max_x.max(x);
                        max_y = max_y.max(y);
                    }
                }
            }
            PolyCurveSeg::Shallow(a, ends) => {
                let [x0, y0, x1, y1] = shallow::ChordArc::new(a, ends).bbox(ends);
                min_x = min_x.min(x0);
                min_y = min_y.min(y0);
                max_x = max_x.max(x1);
                max_y = max_y.max(y1);
            }
            PolyCurveSeg::Arc(a) => {
                if let Some((x0, y0, x1, y1)) = a.bbox() {
                    min_x = min_x.min(x0);
                    min_y = min_y.min(y0);
                    max_x = max_x.max(x1);
                    max_y = max_y.max(y1);
                }
            }
        }
    }
    if min_x.is_finite() && min_y.is_finite() && max_x.is_finite() && max_y.is_finite() {
        Some([min_x, min_y, max_x, max_y])
    } else {
        None
    }
}

pub(super) fn area_contour_exact_bbox(contour: &AreaContour) -> Option<[f64; 4]> {
    let (pts, _, arc, segs_opt, ..) = contour;
    if let Some(a) = arc {
        if let Some((x0, y0, x1, y1)) = a.bbox() {
            return Some([x0, y0, x1, y1]);
        }
    }
    if let Some(segs) = segs_opt {
        if let Some(bb) = poly_curve_bbox(segs) {
            return Some(bb);
        }
    }
    bbox_from_points(pts)
}

#[derive(Clone, Copy)]
pub(super) struct OverlaySampling {
    pub(super) uniform: usize,
    pub(super) weighted: Option<f64>,
    pub(super) estimated: usize,
}

impl OverlaySampling {
    // Each chord sweeps an affine circular segment. The symmetric difference
    // of a union is bounded by the sum even when errors overlap or cancel.
    pub(super) fn sampling_bound(self, nodes: &[&ContourNode]) -> Result<f64, &'static str> {
        let mut bound = 0.;
        for node in nodes {
            if let Some(arc) = &node.arc {
                if arc.sweep.abs() != TAU {
                    return Err("incomplete_disk");
                }
                let angle = TAU / self.arc_steps(arc, true) as f64;
                bound += PI * arc.det().abs() * (angle * angle / 6.);
            } else if let Some(parts) = &node.curve_segments {
                // A mixed boundary can contain both lifted arcs and sampled
                // spline chords. The arc-only discretization bound misses the latter.
                if let Some(extra) = node.sampled_bound {
                    bound += extra?;
                }
                if parts.is_empty() {
                    return Err("missing_segments");
                }
                let start = |s: &PolyCurveSeg| match s {
                    PolyCurveSeg::Line(p, _) => (*p).into(),
                    PolyCurveSeg::Shallow(_, [p, _]) => (*p).into(),
                    PolyCurveSeg::Arc(a) => a.point(a.start),
                };
                for (part, next) in parts.iter().zip(parts.iter().cycle().skip(1)) {
                    let (last, end) = match part {
                        PolyCurveSeg::Line(p, q) => ((*p).into(), (*q).into()),
                        PolyCurveSeg::Shallow(a, ends) => {
                            let n = self.arc_steps(a, false) as f64;
                            let chord = shallow::ChordArc::new(*a, *ends);
                            bound += a.det().abs() * a.sweep.abs().powi(3) / (12. * n * n);
                            (chord.sample(1. - 1./n).into(), ends[1].into())
                        }
                        PolyCurveSeg::Arc(a) => {
                            let sweep = a.sweep.abs();
                            if !(sweep > 0. && sweep <= TAU) {
                                return Err("invalid_arc_span");
                            }
                            let n = self.arc_steps(a, false);
                            let angle = sweep / n as f64;
                            bound += a.det().abs() * sweep * angle * angle / 12.;
                            (a.point(a.start + a.sweep * (n - 1) as f64 / n as f64),
                             a.point(a.start + a.sweep))
                        }
                    };
                    // The sampler omits each endpoint. Compare the last chord
                    // with the explicit endpoint and its straight join to next.
                    let next = start(next);
                    if end != next {
                        bound += 0.5 * orient2d_pt(last, end, next).abs();
                    }
                }
            } else if node.is_curved {
                bound += node.sampled_bound.ok_or("sampled_curve_without_segments")??;
            }
        }
        bound.is_finite().then_some(bound).ok_or("nonfinite_sampling_bound")
    }

    pub(super) fn arc_steps(self, arc: &crate::transform::ProjectedArc, full: bool) -> usize {
        let angle = if full { TAU } else { arc.sweep.abs() };
        let density = match self.weighted {
            Some(factor) => arc.det().abs().cbrt() * factor,
            None if full => return self.uniform,
            None => self.uniform as f64 / TAU,
        };
        ((density * angle).ceil() as usize).max(if full { 8 } else { 4 })
    }

    /// Length of the ring that `materialize_contour_node_for_overlay` returns.
    pub(super) fn sample_count(self, node: &ContourNode) -> usize {
        if let Some(arc) = &node.arc {
            self.arc_steps(arc, true)
        } else if let Some(segs) = &node.curve_segments {
            segs.iter().map(|seg| match seg {
                PolyCurveSeg::Line(..) => 1,
                PolyCurveSeg::Arc(a) | PolyCurveSeg::Shallow(a, _) => self.arc_steps(a, false),
            }).fold(0, usize::saturating_add)
        } else {
            node.pts.len()
        }
    }

    /// Points that materializing every ring with this plan produces, saturating.
    pub(super) fn total_samples(self, nodes: &[&ContourNode]) -> usize {
        nodes.iter().fold(0, |sum, node| sum.saturating_add(self.sample_count(node)))
    }
}

pub(super) fn materialize_contour_node_for_overlay<'a>(
    node: &'a ContourNode,
    sampling: OverlaySampling,
    point_budget: &mut usize,
) -> Option<(std::borrow::Cow<'a, [[f64; 2]]>, bool)> {
    use std::borrow::Cow;
    let (mut pts, used_approx) = if let Some(arc) = &node.arc {
        let steps = sampling.arc_steps(arc, true);
        *point_budget = point_budget.checked_sub(steps)?;
        (Cow::Owned(overlay_conic(arc, steps)), true)
    } else if let Some(ref segs) = node.curve_segments {
        let p = overlay_poly_curve_segments(segs, sampling, point_budget)?;
        (Cow::Owned(p), true)
    } else {
        (Cow::Borrowed(node.pts.as_slice()), node.is_curved)
    };
    if contour_signed_area(&pts) < 0.0 {
        pts.to_mut().reverse();
    }
    Some((pts, used_approx))
}

pub(super) fn local_length_tolerance(diag: f64) -> f64 {
    (diag * 1e-6).max(f64::EPSILON * diag * 1024.0)
}

pub(super) fn ring_tolerances(bb: [f64; 4], eps_len: f64) -> (f64, f64) {
    let diag = (bb[2] - bb[0]).hypot(bb[3] - bb[1]);
    let roundoff = bb.iter().map(|v| v.abs()).fold(0., f64::max) * (16. * f64::EPSILON);
    let eps = (diag * 1e-6).min(eps_len).max(roundoff);
    (eps, (eps * eps).max(roundoff * diag))
}

pub(super) const CONTAINMENT_ALLOWANCE: f64 = 1e-4;

pub(super) fn area_floor(contour: &AreaContour, polygon_floor: f64) -> f64 {
    // A drafting tolerance squared is not an error estimate for an integral.
    if contour.1.is_some_and(|a| a.is_finite() && a > 0.) {
        0.
    } else {
        polygon_floor
    }
}

pub(super) fn same_ring_bounds(a: [f64; 4], b: [f64; 4]) -> bool {
    let span = |bb: [f64; 4]| (bb[2] - bb[0]).max(bb[3] - bb[1]);
    let tol = 32. * f64::EPSILON * span(a).max(span(b));
    a.iter().zip(b).all(|(x, y)| (x - y).abs() <= tol)
}

pub(super) fn narrow_containment(inner: &ContourNode, outer: &ContourNode) -> Option<bool> {
    if !bbox_contained_in(inner.bbox, outer.bbox, 0.) || same_ring_bounds(inner.bbox, outer.bbox) {
        return Some(false);
    }
    // Snapping also marks straight walks approximate. If the represented
    // boundaries touch, they are not a proper narrow hole. Never use the
    // chord test to certify a hole in an unresolved curve.
    if [inner, outer].iter().any(|n| n.arc.is_some() || n.curve_segments.is_some()) {
        return None;
    }
    use geo::Relate;
    let polygon = |points: &[[f64; 2]]| {
        geo::Polygon::new(geo::LineString::from_iter(points.iter().copied()), vec![])
    };
    let relation = polygon(&outer.pts).relate(&polygon(&inner.pts));
    if inner.is_curved || outer.is_curved {
        return (!relation.is_contains_properly() && inner.bbox.iter().zip(outer.bbox)
            .any(|(a, b)| *a == b)).then_some(false);
    }
    Some(relation.is_contains_properly())
}

pub(super) fn deduplicate_area_contours_local(
    contours: impl ExactSizeIterator<Item = AreaContour>,
    eps_len: f64,
    _component_area_floor: f64,
    mut duplicate: impl FnMut(usize, usize),
    #[cfg(any(test, feature = "test-probes"))] mut trace: Option<&mut area_trace::Component>,
) -> Vec<ContourNode> {
    let mut seen: HashMap<(u128, usize), Vec<usize>> = HashMap::with_capacity(contours.len());
    let mut unique: Vec<ContourNode> = Vec::with_capacity(contours.len());
    let mut ring_buffer = RingBuffer::default();
    for (_input, contour) in contours.enumerate() {
        let c = &contour.0;
        if c.len() < 3 {
            continue;
        }
        let Some(bb) = area_contour_exact_bbox(&contour) else {
            #[cfg(any(test, feature = "test-probes"))]
            if let Some(t) = trace.as_deref_mut() {
                t.excluded.push(area_trace::Exclusion {
                    input: t.inputs[_input], reason: "invalid_bbox",
                    area: None, threshold: _component_area_floor,
                });
            }
            continue;
        };
        // Match the displayed ring's own scale. A distant enclosing frame
        // must not set the area floor of all its small holes.
        let (local_eps, eps_area) = ring_tolerances(bb, eps_len);
        let eps_area = area_floor(&contour, eps_area);
        let dedup_eps = (local_eps * 10.).max(f64::MIN_POSITIVE);
        let poly_area = contour_signed_area(c).abs();
        let curved_analytic = contour.1
            .filter(|a| a.is_finite() && *a > eps_area)
            .filter(|a| contour.2.is_some() || contour.3.is_some()
                || (poly_area > eps_area && (*a - poly_area).abs() / *a > 1e-7));
        let eff_area = curved_analytic.unwrap_or(poly_area);
        if !eff_area.is_finite() || eff_area <= eps_area {
            #[cfg(any(test, feature = "test-probes"))]
            if let Some(t) = trace.as_deref_mut() {
                t.excluded.push(area_trace::Exclusion {
                    input: t.inputs[_input],
                    reason: if eff_area.is_finite() { "area_threshold" } else { "nonfinite" },
                    area: eff_area.is_finite().then_some(eff_area),
                    threshold: eps_area,
                });
            }
            continue;
        }
        let (points, _, arc, segments, curved, faces) = contour;
        let mut node = ContourNode::from_ring(points, bb, eff_area, arc, local_eps, &mut ring_buffer)
            .with_curved(curved || curved_analytic.is_some())
            .with_curve_segments(segments);
        node.input = _input;
        node.faces = faces;
        let sig = node.candidate_key(dedup_eps);
        let bucket_bbs = seen.entry(sig).or_default();
        if let Some(id) = bucket_bbs.iter().copied().find(|&id| node.same_boundary(&unique[id])) {
            let prior = &mut unique[id];
            prior.faces.merge(&node.faces);
            duplicate(_input, prior.input);
            #[cfg(any(test, feature = "test-probes"))]
            if let Some(t) = trace.as_deref_mut() {
                t.duplicates.push([t.inputs[_input], t.inputs[prior.input]]);
            }
        } else {
            bucket_bbs.push(unique.len());
            unique.push(node);
        }
    }
    region_area::merge_shared_rings(&mut unique, eps_len, |node, prior| {
        duplicate(node.input, prior.input);
        #[cfg(any(test, feature = "test-probes"))]
        if let Some(t) = trace.as_deref_mut() {
            t.duplicates.push([t.inputs[node.input], t.inputs[prior.input]]);
        }
    });
    if unique.len() >= 128 {
        crate::cad_trace!("area.local_buffers", "nodes" => unique.len(),
            "points" => unique.iter().map(|n| n.pts.len()).sum::<usize>(),
            "segments" => unique.iter().filter_map(|n| n.curve_segments.as_ref())
                .map(Vec::len).sum::<usize>());
    }
    unique
}

pub(super) fn overlay_poly_curve_segments(
    segs: &[PolyCurveSeg],
    sampling: OverlaySampling,
    point_budget: &mut usize,
) -> Option<Vec<[f64; 2]>> {
    let mut pts = Vec::with_capacity(segs.len() * 8);
    for seg in segs {
        match seg {
            PolyCurveSeg::Line(p0, _) => {
                *point_budget = point_budget.checked_sub(1)?;
                pts.push(*p0);
            }
            PolyCurveSeg::Shallow(arc, ends) => {
                let n = sampling.arc_steps(arc, false);
                *point_budget = point_budget.checked_sub(n)?;
                let chord = shallow::ChordArc::new(*arc, *ends);
                pts.push(ends[0]);
                pts.extend((1..n).map(|i| chord.sample(i as f64 / n as f64)));
            }
            PolyCurveSeg::Arc(arc) => {
                let arc_steps = sampling.arc_steps(arc, false);
                *point_budget = point_budget.checked_sub(arc_steps)?;
                pts.extend(arc.samples(arc_steps, false).map(|(x, y)| [x, y]));
            }
        }
    }
    Some(pts)
}

/// Batch complete rings. Preserve the hole orientation when joining batch unions.
pub(super) fn batched_curve_union(
    nodes: &[&ContourNode],
    plan: OverlaySampling,
    limit: usize,
    stats: &mut OverlayError,
) -> Option<(f64, usize)> {
    // Sweep complete shapes in x order. Once a shape is left of every
    // remaining input, neither its exterior nor its holes can change.
    let mut ordered = nodes.to_vec();
    ordered.sort_by(|a, b| a.bbox[0].total_cmp(&b.bbox[0]));
    let lengths: Vec<_> = ordered.iter().map(|n| plan.sample_count(n)).collect();
    if overlay_groups::sweep_must_fail(&lengths, limit, 0, limit) { return None; }
    let mut pending = Vec::new();
    let mut remaining = limit;
    let mut area = 0.0;
    let mut count = 0;
    let mut batches = 0;
    for (i, node) in ordered.into_iter().enumerate() {
        let mut budget = limit;
        let (pts, _) = materialize_contour_node_for_overlay(node, plan, &mut budget)?;
        debug_assert_eq!(pts.len(), lengths[i]);
        if pts.len() > limit { return None; }
        if pts.len() > remaining {
            batches += 1;
            if batches >= overlay_groups::MAX_OVERLAY_INTERVALS { return None; }
            let shapes = overlay_error::batch_union(&pending, stats);
            pending.clear();
            remaining = limit;
            for shape in shapes {
                let bb = bbox_from_points(shape.first()?)?;
                let one = std::slice::from_ref(&shape);
                if bb[2] < node.bbox[0] {
                    area += shapes_net_area_local(one);
                    count += 1;
                } else {
                    for ring in shapes_to_oriented_contours(one, 0.0, 0.0) {
                        remaining = remaining.checked_sub(ring.len())?;
                        pending.push(ring);
                    }
                }
            }
            crate::cad_trace!("area.overlay_batch", "retained" => limit - remaining,
                "incoming" => pts.len(), "finished" => count);
            if overlay_groups::sweep_must_fail(&lengths[i..], remaining, batches, limit) {
                return None;
            }
        }
        remaining = remaining.checked_sub(pts.len())?;
        pending.push(pts.into_owned());
    }
    let shapes = overlay_error::batch_union(&pending, stats);
    Some((area + shapes_net_area_local(&shapes), count + shapes.len()))
}

/// Exact support-interval projection of a `ContourNode` along unit direction `(dx, dy)`.
/// For a full `ProjectedArc` (circle or arbitrarily sheared ellipse), the projection is exact:
/// `[c·d - hypot(u·d, v·d), c·d + hypot(u·d, v·d)]`.
/// For a non-curved polygon, the projection over its vertices is exact.
/// For any other curved contour (e.g. bulge polyline / spline), falls back to its conservative
/// exact bounding box projection so separating-axis tests never produce a false negative.
pub(super) fn contour_node_support_interval(node: &ContourNode, dx: f64, dy: f64) -> (f64, f64) {
    if let Some(arc) = &node.arc {
        if arc.full() {
            let c = arc.center.0 * dx + arc.center.1 * dy;
            let h = (arc.u.0 * dx + arc.u.1 * dy).hypot(arc.v.0 * dx + arc.v.1 * dy);
            return (c - h, c + h);
        }
    }
    if !node.is_curved && !node.pts.is_empty() {
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for &[x, y] in &node.pts {
            let p = x * dx + y * dy;
            if p < lo {
                lo = p;
            }
            if p > hi {
                hi = p;
            }
        }
        return (lo, hi);
    }
    let [x0, y0, x1, y1] = node.bbox;
    let cx = 0.5 * (x0 + x1);
    let cy = 0.5 * (y0 + y1);
    let hw = 0.5 * (x1 - x0).abs();
    let hh = 0.5 * (y1 - y0).abs();
    let c = cx * dx + cy * dy;
    let h = dx.abs() * hw + dy.abs() * hh;
    (c - h, c + h)
}

/// Conservative O(1) pairwise interior-overlap test between two `ContourNode`s whose bboxes overlap.
/// Returns `false` ONLY when a strict mathematical separating axis proves the two contours are
/// strictly disjoint with positive clearance (Issue #6.20: prevents bbox-chained disjoint
/// circles/ellipses/holes from entering polygonal overlay and exhausting `MAX_OVERLAY_CONIC_POINTS`,
/// while keeping boundary-touching pairs intact for downstream touching-contour handling).
pub(super) fn contour_nodes_may_overlap_interior(a: &ContourNode, b: &ContourNode) -> bool {
    if a.bbox[2] < b.bbox[0]
        || b.bbox[2] < a.bbox[0]
        || a.bbox[3] < b.bbox[1]
        || b.bbox[3] < a.bbox[1]
    {
        return false;
    }
    let ca = if let Some(arc) = &a.arc {
        arc.center
    } else {
        (0.5 * (a.bbox[0] + a.bbox[2]), 0.5 * (a.bbox[1] + a.bbox[3]))
    };
    let cb = if let Some(arc) = &b.arc {
        arc.center
    } else {
        (0.5 * (b.bbox[0] + b.bbox[2]), 0.5 * (b.bbox[1] + b.bbox[3]))
    };
    let mut axes: [(f64, f64); 6] = [(0.0, 0.0); 6];
    let mut n_axes = 0usize;
    let mut push_axis = |ax: f64, ay: f64| {
        let len = ax.hypot(ay);
        if len > 1e-12 && n_axes < axes.len() {
            axes[n_axes] = (ax / len, ay / len);
            n_axes += 1;
        }
    };
    push_axis(cb.0 - ca.0, cb.1 - ca.1);
    if let Some(arc) = &a.arc {
        if arc.full() {
            push_axis(-arc.u.1, arc.u.0);
            push_axis(-arc.v.1, arc.v.0);
        }
    }
    if let Some(arc) = &b.arc {
        if arc.full() {
            push_axis(-arc.u.1, arc.u.0);
            push_axis(-arc.v.1, arc.v.0);
        }
    }
    for &(dx, dy) in &axes[..n_axes] {
        let (alo, ahi) = contour_node_support_interval(a, dx, dy);
        let (blo, bhi) = contour_node_support_interval(b, dx, dy);
        let span = (ahi - alo).abs().max((bhi - blo).abs()).max(1.0);
        let eps = span * 1e-11;
        if ahi + eps < blo || bhi + eps < alo {
            return false;
        }
    }
    true
}

/// Refine a bbox-connected component into truly intersecting subcomponents via R-tree + SAT.
pub(super) fn refine_overlapping_subgroups(nodes: &[&ContourNode], group: &[usize]) -> Vec<Vec<usize>> {
    let m = group.len();
    if m <= 1 {
        return vec![group.to_vec()];
    }
    let items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = group
        .iter()
        .enumerate()
        .map(|(local_idx, &node_idx)| {
            let [x0, y0, x1, y1] = nodes[node_idx].bbox;
            GeomWithData::new(Rectangle::from_corners([x0, y0], [x1, y1]), local_idx)
        })
        .collect();
    let tree = RTree::bulk_load(items);
    let mut uf = UnionFind::new(m);
    for (local_i, &node_i) in group.iter().enumerate() {
        let [x0, y0, x1, y1] = nodes[node_i].bbox;
        let env = AABB::from_corners([x0, y0], [x1, y1]);
        for hit in tree.locate_in_envelope_intersecting(env) {
            let local_j = hit.data;
            if local_j <= local_i {
                continue;
            }
            if contour_nodes_may_overlap_interior(nodes[node_i], nodes[group[local_j]]) {
                uf.union(local_i, local_j);
            }
        }
    }
    let mut buckets: HashMap<usize, Vec<usize>> = HashMap::new();
    for (local_i, &node_idx) in group.iter().enumerate() {
        buckets.entry(uf.find(local_i)).or_default().push(node_idx);
    }
    let mut out: Vec<Vec<usize>> = buckets.into_values().collect();
    for b in &mut out {
        b.sort_unstable();
    }
    out.sort_unstable_by_key(|b| b[0]);
    out
}

/// Keep analytic areas for every disjoint component, regardless of hole count.
/// Materialize higher resolution polygons uniformly for BOTH native conics (`CIRCLE`/`ELLIPSE`)
/// AND bulge polylines (`LWPOLYLINE`/`POLYLINE2D`) only during polygonal Boolean overlay, and
/// report `used_curve_discretization = true` whenever any curved contour enters Boolean overlay.
pub(super) fn union_area_of_level(
    nodes: &[&ContourNode],
    stats: &mut OverlayError,
    budget: &OverlayBudget,
    #[cfg(any(test, feature = "test-probes"))] trace: Option<&mut area_trace::Component>,
    #[cfg(any(test, feature = "test-probes"))] depth: usize,
) -> Option<(f64, usize, bool)> {
    if nodes.is_empty() {
        return Some((0.0, 0, false));
    }
    if nodes.len() == 1 {
        #[cfg(any(test, feature = "test-probes"))]
        if let Some(t) = trace { t.record(depth, nodes, nodes[0].area, "single"); }
        return Some((nodes[0].area, 1, false));
    }
    overlay_groups::evaluate(nodes, stats, budget, #[cfg(any(test, feature = "test-probes"))] trace, #[cfg(any(test, feature = "test-probes"))] depth)
}

/// Partition arbitrary world-coordinate contours into disjoint BBox connected components,
/// shift each component independently to its own local origin with component-scaled tolerances,
/// and return `(net_area, gross_area, shapes_count, incomplete, used_curve_discretization)`.
pub(super) fn strictly_nested_net_and_gross_partitioned(
    contours: &[AreaContour],
) -> (f64, f64, usize, bool, bool) {
    partitioned_area(contours, #[cfg(any(test, feature = "test-probes"))] None)
}

pub(super) fn partitioned_area(
    contours: &[AreaContour],
    #[cfg(any(test, feature = "test-probes"))] trace: Option<&mut area_trace::Space>,
) -> (f64, f64, usize, bool, bool) {
    partitioned_area_indices(contours, 0..contours.len(), None, &mut OverlayError::default(), &OverlayBudget::default(), #[cfg(any(test, feature = "test-probes"))] trace)
}

#[derive(Clone, Copy)]
pub(super) struct CurveEvidence {
    pub(super) bound: Result<f64, &'static str>,
    pub(super) spline_partition: Option<usize>,
}

pub(super) fn partitioned_area_indices(
    contours: &[AreaContour],
    indices: impl ExactSizeIterator<Item = usize>,
    evidence: Option<&FxHashMap<usize, CurveEvidence>>,
    stats: &mut OverlayError,
    budget: &OverlayBudget,
    #[cfg(any(test, feature = "test-probes"))] trace: Option<&mut area_trace::Space>,
) -> (f64, f64, usize, bool, bool) {
    partitioned_area_with_identity(contours, indices, evidence, stats, budget, None, #[cfg(any(test, feature = "test-probes"))] trace)
}

pub(super) fn partitioned_area_with_identity(
    contours: &[AreaContour],
    indices: impl ExactSizeIterator<Item = usize>,
    evidence: Option<&FxHashMap<usize, CurveEvidence>>,
    stats: &mut OverlayError,
    budget: &OverlayBudget,
    mut aliases: Option<&mut FxHashMap<usize, usize>>,
    #[cfg(any(test, feature = "test-probes"))] trace: Option<&mut area_trace::Space>,
) -> (f64, f64, usize, bool, bool) {
    let input_count = indices.len();
    if input_count == 0 {
        return (0.0, 0.0, 0, false, false);
    }
    let mut valid_idx: Vec<usize> = Vec::with_capacity(input_count);
    let mut bboxes: Vec<[f64; 4]> = Vec::with_capacity(input_count);
    for i in indices {
        let contour = &contours[i];
        if contour.0.len() >= 3 {
            if let Some(bb) = area_contour_exact_bbox(contour) {
                valid_idx.push(i);
                bboxes.push(bb);
            }
        }
    }
    if valid_idx.is_empty() {
        return (0.0, 0.0, 0, false, false);
    }
    let comps = partition_disjoint_bbox_components(&bboxes, 1e-4);
    let record_aliases = aliases.is_some();
    let evaluate = |comp: &[usize], local: &mut OverlayError, duplicates: &mut Vec<(usize, usize)>,
                    #[cfg(any(test, feature = "test-probes"))] detail: Option<&mut area_trace::Component>| -> Option<(f64, f64, usize, bool)> {
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for &ci in comp {
            let bb = bboxes[ci];
            min_x = min_x.min(bb[0]);
            min_y = min_y.min(bb[1]);
            max_x = max_x.max(bb[2]);
            max_y = max_y.max(bb[3]);
        }
        let diag = (max_x - min_x).hypot(max_y - min_y);
        if !diag.is_finite() || diag <= 0.0 {
            return Some((0.0, 0.0, 0, false));
        }
        let eps_len = local_length_tolerance(diag);
        let eps_area = eps_len * eps_len;
        let shifted = comp.iter()
            .map(|&ci| shift_area_contour(&contours[valid_idx[ci]], min_x, min_y));
        local_area(shifted, min_x.hypot(min_y), eps_len, eps_area, |i| {
            evidence.and_then(|map| map.get(&valid_idx[comp[i]])).copied()
        }, local, budget, |i, prior| {
            if record_aliases {
                duplicates.push((valid_idx[comp[i]], valid_idx[comp[prior]]));
            }
        }, #[cfg(any(test, feature = "test-probes"))] detail)
    };
    #[cfg(any(test, feature = "test-probes"))]
    let enabled = trace.is_some();
    let eval_comp = |comp: Vec<usize>| {
        #[cfg(any(test, feature = "test-probes"))]
        let mut detail = enabled.then(|| area_trace::Component {
            inputs: comp.iter().map(|&i| valid_idx[i]).collect(),
            ..Default::default()
        });
        let mut local = OverlayError::default();
        let mut duplicates = Vec::new();
        let result = evaluate(&comp, &mut local, &mut duplicates, #[cfg(any(test, feature = "test-probes"))] detail.as_mut());
        #[cfg(any(test, feature = "test-probes"))]
        if let (Some(t), Some((net, gross, _, _))) = (&mut detail, result) {
            t.net = Some(net);
            t.gross = Some(gross);
        }
        (result, local, duplicates, #[cfg(any(test, feature = "test-probes"))] detail)
    };
    // Even the implicit work ceiling and the curve point allowance are shared.
    // Costs depend on nesting and cannot be reserved from a bbox alone. Admit
    // components in source order. Same-depth jobs still run in parallel once
    // overlay_groups has reserved their cost in order.
    let results = comps.into_iter().map(eval_comp);
    let mut total_net = 0.0_f64;
    let mut total_gross = 0.0_f64;
    let mut total_shapes = 0usize;
    let mut used_curve_discretization = false;
    let mut incomplete = false;
    #[cfg(any(test, feature = "test-probes"))]
    let mut trace = trace;
    for entry in results {
        #[cfg(any(test, feature = "test-probes"))]
        if let (Some(t), Some(detail)) = (trace.as_deref_mut(), entry.3) {
            t.components.push(detail);
        }
        if let Some(map) = aliases.as_deref_mut() {
            map.extend(entry.2);
        }
        stats.merge(entry.1, 1.);
        let Some((net, gross, cnt, curved_bool)) = entry.0 else {
            incomplete = true;
            continue;
        };
        total_net += net;
        total_gross += gross;
        total_shapes += cnt;
        used_curve_discretization |= curved_bool;
    }
    (total_net, total_gross, total_shapes, incomplete, used_curve_discretization)
}

pub fn compute_net_area_for_closed_loop_rows(rows: &[&ClosedLoopRow]) -> Option<f64> {
    if rows.is_empty() {
        return Some(0.0);
    }
    let mut contours: Vec<AreaContour> = Vec::with_capacity(rows.len());
    for r in rows {
        if !r.area.is_finite()
            || r.area <= 0.0
            || !r.bbox[0].is_finite()
            || !r.bbox[1].is_finite()
            || !r.bbox[2].is_finite()
            || !r.bbox[3].is_finite()
        {
            continue;
        }
        if r.vertices.len() < 3 {
            return None;
        }
        let is_curved = matches!(r.source.as_str(), "circle" | "arc" | "ellipse" | "spline");
        let support = r.origins.support.as_deref().copied();
        contours.push((r.vertices.clone(), Some(r.area), support, None, is_curved, r.origins.faces.clone()));
    }
    let (net, _, _, incomplete, _) = strictly_nested_net_and_gross_partitioned(&contours);
    (!incomplete).then_some(net)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn local_area(
    contours: impl ExactSizeIterator<Item = AreaContour>,
    origin_mag: f64,
    eps_len: f64,
    eps_area: f64,
    evidence: impl Fn(usize) -> Option<CurveEvidence>,
    stats: &mut OverlayError,
    budget: &OverlayBudget,
    duplicate: impl FnMut(usize, usize),
    #[cfg(any(test, feature = "test-probes"))] mut trace: Option<&mut area_trace::Component>,
) -> Option<(f64, f64, usize, bool)> {
    let mut unique = deduplicate_area_contours_local(contours, eps_len, eps_area, duplicate, #[cfg(any(test, feature = "test-probes"))] trace.as_deref_mut());
    for node in &mut unique {
        node.origin_mag = origin_mag;
        if let Some(source) = evidence(node.input) {
            node.sampled_bound = Some(source.bound);
            node.spline_partition = source.spline_partition;
        }
    }
    if unique.is_empty() {
        return Some((0.0, 0.0, 0, false));
    }
    let sound = region_area::settle_faces(&mut unique, eps_len, Some(&budget.loop_work), |_node| {
        #[cfg(any(test, feature = "test-probes"))]
        if let Some(t) = trace.as_deref_mut() {
            t.excluded.push(area_trace::Exclusion {
                input: t.inputs[_node.input], reason: "interior_boundary",
                area: Some(_node.area), threshold: 0.,
            });
        }
    });
    let nested = sound.then(|| contours_by_depth_budgeted(&unique, eps_len, Some(&budget.loop_work)));
    let Some(by_depth) = nested.flatten() else {
        if !budget.loop_work.is_exceeded() {
            stats.unresolved_containment = true;
        }
        return None;
    };
    area_by_depth(&by_depth, stats, budget, #[cfg(any(test, feature = "test-probes"))] trace)
}

pub(super) fn contours_by_depth(unique: &[ContourNode], eps_len: f64) -> Option<Vec<Vec<&ContourNode>>> {
    contours_by_depth_budgeted(unique, eps_len, None)
}

pub(super) fn contours_by_depth_budgeted<'a>(
    unique: &'a [ContourNode],
    eps_len: f64,
    loop_budget: Option<&overlay_budget::LoopWorkBudget>,
) -> Option<Vec<Vec<&'a ContourNode>>> {
    if unique.len() > 1000 {
        crate::cad_trace!("area.nesting", "nodes" => unique.len(),
            "work_used" => loop_budget.map(|lb| lb.work_used()));
    }
    let depths = compute_strict_containment_depths_budgeted(unique, eps_len, loop_budget)?;
    if unique.len() > 1000 {
        crate::cad_trace!("area.nested", "nodes" => unique.len(),
            "work_used" => loop_budget.map(|lb| lb.work_used()));
    }
    let max_depth = depths.iter().copied().max().unwrap_or(0);
    let mut by_depth = vec![Vec::new(); max_depth + 1];
    for (node, depth) in unique.iter().zip(depths) {
        by_depth[depth].push(node);
    }
    Some(by_depth)
}

pub(super) fn area_by_depth(
    by_depth: &[Vec<&ContourNode>],
    stats: &mut OverlayError,
    budget: &OverlayBudget,
    #[cfg(any(test, feature = "test-probes"))] mut trace: Option<&mut area_trace::Component>,
) -> Option<(f64, f64, usize, bool)> {
    let (gross_area, outer_cnt, mut used_curve_discretization) =
        union_area_of_level(&by_depth[0], stats, budget, #[cfg(any(test, feature = "test-probes"))] trace.as_deref_mut(), #[cfg(any(test, feature = "test-probes"))] 0)?;
    let mut net_area = gross_area;
    for (d, level) in by_depth.iter().enumerate().skip(1) {
        if level.is_empty() {
            continue;
        }
        let (u_d, _, lvl_curved) = union_area_of_level(level, stats, budget, #[cfg(any(test, feature = "test-probes"))] trace.as_deref_mut(), #[cfg(any(test, feature = "test-probes"))] d)?;
        used_curve_discretization |= lvl_curved;
        if d % 2 == 1 {
            net_area -= u_d;
        } else {
            net_area += u_d;
        }
    }
    Some((
        net_area.max(0.0),
        gross_area.max(0.0),
        outer_cnt,
        used_curve_discretization,
    ))
}

#[cfg(test)]
pub(super) fn net_area_via_overlay(contours: &[Vec<[f64; 2]>]) -> (f64, usize) {
    if contours.is_empty() {
        return (0.0, 0);
    }
    let mut ox = f64::INFINITY;
    let mut oy = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for c in contours {
        for &[x, y] in c {
            if x.is_finite() && y.is_finite() {
                ox = ox.min(x);
                oy = oy.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    if !ox.is_finite() || !oy.is_finite() {
        return (0.0, 0);
    }
    let diag = (max_x - ox).hypot(max_y - oy);
    let eps_len = local_length_tolerance(diag);
    let eps_area = eps_len * eps_len;
    let shifted: Vec<AreaContour> = contours
        .iter()
        .map(|c| {
            (
                c.iter().map(|&[x, y]| [x - ox, y - oy]).collect(),
                None,
                None,
                None,
                false,
                Default::default(),
            )
        })
        .collect();
    let (net, _gross, cnt, _) = local_area(shifted.into_iter(), ox.hypot(oy), eps_len, eps_area, |_| None, &mut OverlayError::default(), &OverlayBudget::default(), |_, _| {}, None).unwrap();
    (net, cnt)
}

pub(super) fn bbox_contained_in(bb: [f64; 4], container: [f64; 4], eps: f64) -> bool {
    bb[0] >= container[0] - eps
        && bb[1] >= container[1] - eps
        && bb[2] <= container[2] + eps
        && bb[3] <= container[3] + eps
}

#[inline]
pub(super) fn bbox_axis_eps(container: [f64; 4]) -> (f64, f64) {
    // Final selection is full containment, not a drafting-gap repair.
    let roundoff = |a: f64, b: f64| 16. * f64::EPSILON * a.abs().max(b.abs());
    (roundoff(container[0], container[2]), roundoff(container[1], container[3]))
}

#[inline]
pub(super) fn bbox_contained_in_axes(bb: [f64; 4], container: [f64; 4], ex: f64, ey: f64) -> bool {
    bb[0] >= container[0] - ex
        && bb[1] >= container[1] - ey
        && bb[2] <= container[2] + ex
        && bb[3] <= container[3] + ey
}



pub fn compute_closed_loops_with_gap_tol<'a>(
    scene: &'a NormalizedScene,
    layers: &[String],
    bbox_filter: Option<[f64; 4]>,
    gap_tol_opt: Option<f64>,
) -> std::borrow::Cow<'a, LoopOverlaySummary> {
    measure_geometry(scene, layers, bbox_filter, gap_tol_opt, false, false, false)
}

/// Use the request budget for layer unions. Never populate the whole-scene cache.
pub fn compute_layer_areas(
    scene: &NormalizedScene,
    layers: &[String],
    bbox: Option<[f64; 4]>,
    nonplot: bool,
    occluded: bool,
) -> LoopOverlaySummary {
    compute_closed_loops_with_all_opts_budgeted(
        scene, layers, bbox, None, nonplot, occluded, LoopWork::LayersOnly,
    )
}

pub fn compute_closed_loops_with_all_opts<'a>(
    scene: &'a NormalizedScene,
    layers: &[String],
    bbox_filter: Option<[f64; 4]>,
    gap_tol_opt: Option<f64>,
    include_nonplot_layers: bool,
    include_occluded: bool,
) -> std::borrow::Cow<'a, LoopOverlaySummary> {
    measure_geometry(scene, layers, bbox_filter, gap_tol_opt, include_nonplot_layers, include_occluded, true)
}

pub(super) fn measure_geometry<'a>(
    scene: &'a NormalizedScene,
    layers: &[String],
    bbox: Option<[f64; 4]>,
    gap: Option<f64>,
    nonplot: bool,
    occluded: bool,
    per_layer: bool,
) -> std::borrow::Cow<'a, LoopOverlaySummary> {
    use std::borrow::Cow;
    if layers.is_empty()
        && bbox.is_none()
        && gap.is_none()
        && !nonplot
        && !occluded
        && !overlay_budget::has_custom_loop_budget()
    {
        let result = if per_layer {
            scene.layer_loops()
        } else {
            scene.try_closed_loops_all().map(Cow::Borrowed)
        };
        return result.unwrap_or_else(|reason| Cow::Owned(CachedAllLoops::unavailable(reason)));
    }
    Cow::Owned(compute_closed_loops_with_all_opts_budgeted(
        scene, layers, bbox, gap, nonplot, occluded,
        if per_layer { LoopWork::WithLayers } else { LoopWork::Whole },
    ))
}

pub struct ClosedContourInput<'a> {
    pub rows: Vec<usize>,
    pub pts: std::borrow::Cow<'a, [[f64; 2]]>,
    pub layer: String,
    pub src: &'static str,
    pub exact_area: Option<f64>,
    pub exact_perim: Option<f64>,
    pub exact_bbox: Option<[f64; 4]>,
    pub arc: Option<crate::transform::ProjectedArc>,
    pub curve_segments: Option<&'a [PolyCurveSeg]>,
    pub is_curved: bool,
    pub gap_bridged: bool,
    pub faces: region_area::RingFaces,
}

pub(super) fn restore_ring_origin(ring: &mut [[f64; 2]], ox: f64, oy: f64) {
    for [x, y] in ring {
        *x += ox;
        *y += oy;
    }
}

pub(super) struct LocalContour<'a> {
    pub(super) bbox: [f64; 4],
    pub(super) eps_area: f64,
    pub(super) shifted: &'a [[f64; 2]],
    // None keeps the native ring. Some(empty) is an empty even-odd overlay.
    pub(super) shapes: Option<Vec<Vec<Vec<[f64; 2]>>>>,
}

// Apply the same cutoff to overlay shells and holes before publishing area inputs.
pub(super) fn split_ring_area(ring: &[[f64; 2]], eps_area: f64) -> Option<f64> {
    let area = contour_signed_area(ring).abs();
    (ring.len() >= 3 && area.is_finite() && area > eps_area).then_some(area)
}

impl ClosedContourInput<'_> {
    pub(super) fn prepare<'a>(
        &self,
        overlay: &mut FloatOverlay<[f64; 2], i64>,
        ring_buffer: &mut RingBuffer,
        shifted: &'a mut Vec<[f64; 2]>,
    ) -> Option<LocalContour<'a>> {
        let bbox = bbox_from_points(&self.pts)?;
        let diag = (bbox[2] - bbox[0]).hypot(bbox[3] - bbox[1]);
        if !diag.is_finite() || diag <= 0.0 {
            return None;
        }
        let eps_len = local_length_tolerance(diag);
        shifted.clear();
        shifted.extend(self.pts.iter().map(|&[x, y]| [x - bbox[0], y - bbox[1]]));
        let shifted = shifted.as_slice();
        let shapes = if ring_buffer.strict_orientation(shifted).is_some() {
            None
        } else {
            overlay.reinit_with_subj(&shifted);
            let shapes = overlay.overlay(OverlayRule::Subject, FillRule::EvenOdd);
            (shapes.len() != 1 || shapes[0].len() != 1).then_some(shapes)
        };
        Some(LocalContour { bbox, eps_area: eps_len * eps_len, shifted, shapes })
    }

    /// The ring as area inputs in its own measures: itself, or the pieces of a ring that touches
    /// or crosses itself.
    pub(super) fn into_area_contours(self, local: LocalContour<'_>) -> Vec<AreaContour> {
        let Some(shapes) = local.shapes else {
            let segments = self.curve_segments.map(<[_]>::to_vec);
            return vec![(self.pts.into_owned(), self.exact_area, self.arc, segments, self.is_curved, self.faces)];
        };
        let [ox, oy, _, _] = local.bbox;
        let mut out = Vec::new();
        for shape in shapes {
            for (depth, mut ring) in shape.into_iter().enumerate() {
                if split_ring_area(&ring, local.eps_area).is_some() {
                    restore_ring_origin(&mut ring, ox, oy);
                    let faces = self.faces.clone();
                    let faces = if depth == 0 { faces } else { faces.of_hole() };
                    out.push((ring, None, None, None, self.is_curved, faces));
                }
            }
        }
        out
    }

    /// Whether the area of the whole ring is known no better than the chords drawn for it.
    pub(super) fn approximate(&self) -> bool {
        self.src == "spline" || self.faces.sampled || (self.is_curved && self.exact_area.is_none())
    }
}

#[derive(Default)]
pub struct AreaSpaceBucket<'a> {
    pub closed_contours: Vec<ClosedContourInput<'a>>,
    pub open_segments: Vec<OpenSeg>,
    pub hatch_area_space: f64,
    pub zero_area_hatches: usize,
}

pub struct AreaCollectScope<'a> {
    pub layers: &'a [String],
    pub frozen_layers: Option<&'a HashSet<String>>,
    pub norm_bbox: Option<[f64; 4]>,
    pub include_nonplot_layers: bool,
    pub include_occluded: bool,
}

pub struct CollectedSceneAreaInputs<'a> {
    pub by_space: HashMap<String, AreaSpaceBucket<'a>>,
    pub excluded_nonplot_map: HashMap<String, (String, usize, f64)>,
    /// Boxes of the selected REGION instances whose area is missing.
    pub omitted_regions: Vec<[f64; 4]>,
}

pub(super) fn collect_scene_input_degradations(scene: &NormalizedScene) -> Vec<String> {
    collect_view_input_degradations(scene, &HashSet::new())
}

/// [`collect_scene_input_degradations`] for a view of `scene` that freezes the lowercase layer
/// names in `vp_frozen` (a PaperSpace viewport's `VPLAYER` set). A frozen INSERT
/// hides its entire subtree, including missing definitions, XREF failures and
/// block depth limits. Untracked paths conservatively keep their counts.
pub(super) fn collect_view_input_degradations(
    scene: &NormalizedScene,
    vp_frozen: &HashSet<String>,
) -> Vec<String> {
    let mut reasons = scene.spline_errors.clone();
    reasons.extend(scene.skipped_inputs_reason());
    if let Some(ref r) = scene.units.units_unavailable_reason {
        if r.starts_with("invalid_plot_paper_units") {
            reasons.push(r.clone());
        }
    }
    let unresolved = scene
        .unresolved_blocks
        .count
        .saturating_sub(scene.unresolved_blocks.hidden_by(vp_frozen));
    if unresolved > 0 {
        reasons.push(crate::DegradedReasonKind::UnresolvedBlockRefs.format_with_count(unresolved));
    }
    let gates = &scene.view_inputs;
    let missing = scene.missing_xrefs_count.saturating_sub(gates.missing.hidden_by(vp_frozen));
    if missing > 0 {
        reasons.push(crate::DegradedReasonKind::MissingXrefs.format_with_count(missing));
    }
    let xref_cycle_count = scene.xref_cycle_count().saturating_sub(gates.cycles.hidden_by(vp_frozen));
    if xref_cycle_count > 0 {
        reasons.push(
            crate::DegradedReasonKind::XrefCycleTruncated.format_with_count(xref_cycle_count),
        );
    }
    let depth = scene.depth_truncated_count.saturating_sub(gates.depth.hidden_by(vp_frozen));
    // The walker also sets the general truncation flag for a depth stop.
    // Never clear an independent budget limit or a local block cycle.
    let only_hidden_depth = scene.depth_truncated_count > 0
        && depth == 0
        && !gates.budget_truncated
        && scene.cycle_refs_count == 0;
    if scene.truncated && !only_hidden_depth {
        reasons.push("scene_entity_limit_truncated".to_string());
    }
    if depth > 0 {
        reasons.push(crate::DegradedReasonKind::SceneTruncated.format_with_count(depth));
    }
    reasons
}

pub fn median_text_height_world(scene: &NormalizedScene) -> f64 {
    median_text_height(scene.entities.iter())
}

pub(super) fn median_text_height<'a>(entities: impl Iterator<Item = &'a SceneEntity>) -> f64 {
    let mut text_hs: Vec<f64> = entities
        .filter(|e| {
            matches!(e.etype.as_str(), "TEXT" | "MTEXT" | "ATTRIB")
                && e.height.is_finite()
                && e.height > 0.0
        })
        .map(|e| e.height)
        .collect();
    text_hs.sort_by(f64::total_cmp);
    if text_hs.is_empty() {
        0.0
    } else {
        text_hs[text_hs.len() / 2]
    }
}

/// Unambiguously reconstruct complete 360-degree closed conic contours from open `ARC` entities
/// on the **same `(space, layer)`** that share the exact same supporting ellipse/circle
/// (center and quadratic form `U U^T + V V^T`) and whose angular intervals seamlessly cover `[0, 2π)`.
///
/// Partial arc chains (fillets, D-shapes, lens holes, cross-layer arcs) are NOT promoted and remain
/// in `open_segments` for planar face partitioning.
pub(super) fn reconstruct_full_co_conic_open_arcs(
    scene: &NormalizedScene,
    candidate_arc_indices: &[usize],
    norm_bbox: Option<[f64; 4]>,
    cont_axes: Option<(f64, f64)>,
    by_space: &mut HashMap<String, AreaSpaceBucket<'_>>,
) -> HashSet<usize> {
    let mut consumed: HashSet<usize> = HashSet::new();
    if candidate_arc_indices.len() < 2 {
        return consumed;
    }

    let mut groups_by_space_layer: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
    for &idx in candidate_arc_indices {
        let ent = &scene.entities[idx];
        groups_by_space_layer
            .entry((ent.space.clone(), ent.layer.to_ascii_lowercase()))
            .or_default()
            .push(idx);
    }

    for ((space_name, _ly_lower), idxs) in groups_by_space_layer {
        if idxs.len() < 2 {
            continue;
        }
        struct ArcCluster {
            ref_arc: crate::transform::ProjectedArc,
            scale: f64,
            members: Vec<(usize, crate::transform::ProjectedArc)>,
        }
        let mut clusters: Vec<ArcCluster> = Vec::new();
        for idx in idxs {
            let ent = &scene.entities[idx];
            let Some(arc) = ent.projected_arc.as_deref().copied() else {
                continue;
            };
            let Some((_, scale)) = arc.crossing_frame() else { continue };
            if let Some(cl) = clusters.iter_mut().find(|cl| {
                arc_overlap::same_conic(cl.ref_arc, arc, cl.scale)
            }) {
                cl.members.push((idx, arc));
            } else {
                clusters.push(ArcCluster {
                    ref_arc: arc,
                    scale,
                    members: vec![(idx, arc)],
                });
            }
        }

        for cl in clusters {
            if cl.members.len() < 2 {
                continue;
            }
            let ref_arc = cl.ref_arc;
            let det = ref_arc.det();
            if !arc_overlap::covers_turn(ref_arc, cl.members.iter().map(|m| m.1)) {
                continue;
            }
            let full_arc = crate::transform::ProjectedArc {
                center: ref_arc.center,
                u: ref_arc.u,
                v: ref_arc.v,
                start: 0.0,
                sweep: TAU,
            };
            let Some((x0, y0, x1, y1)) = full_arc.bbox() else {
                continue;
            };
            let exact_bb = [x0, y0, x1, y1];
            let pts: Vec<[f64; 2]> = full_arc.samples(64, false).map(|(x, y)| [x, y]).collect();
            let exact_area = Some(std::f64::consts::PI * det.abs());
            // Overlapping intervals contribute only once to the perimeter.
            let exact_perim = Some(ArcMetric::xy(ref_arc.u, ref_arc.v).length(0., TAU));
            for &(idx, _) in &cl.members {
                consumed.insert(idx);
            }
            if let (Some(nb), Some((ex, ey))) = (norm_bbox, cont_axes) {
                if !bbox_contained_in_axes(exact_bb, nb, ex, ey) {
                    continue;
                }
            }
            let layer_name = scene.entities[cl.members[0].0].layer.clone();
            by_space
                .entry(space_name.clone())
                .or_default()
                .closed_contours
                .push(ClosedContourInput {
                    rows: cl.members.iter().map(|m| m.0).collect(),
                    pts: std::borrow::Cow::Owned(pts),
                    layer: layer_name,
                    src: "stitched_segments",
                    exact_area,
                    exact_perim,
                    exact_bbox: Some(exact_bb),
                    arc: Some(full_arc),
                    curve_segments: None,
                    is_curved: true,
                    gap_bridged: false,
                    faces: Default::default(),
                });
        }
    }
    consumed
}

pub(super) fn open_poly_steps(seg: &PolyCurveSeg) -> usize {
    match seg {
        PolyCurveSeg::Line(..) => 1,
        PolyCurveSeg::Arc(a) | PolyCurveSeg::Shallow(a, _) => adaptive_arc_steps(a.sweep.abs(), 1.0),
    }
}

/// Emit one source interval for each sampled edge, including degenerate
/// edges. Keep this lazy so long polylines need no second chord-sized Vec.
pub(super) fn open_poly_intervals(segs: &[PolyCurveSeg]) -> impl Iterator<Item = (usize, Option<crate::transform::ProjectedArc>)> + '_ {
    segs.iter().enumerate().flat_map(|(vertex, seg)| {
        let n = open_poly_steps(seg);
        let arc = match *seg {
            PolyCurveSeg::Line(..) => None,
            PolyCurveSeg::Arc(a) | PolyCurveSeg::Shallow(a, _) => Some(a),
        };
        (0..n).map(move |i| (vertex, arc.map(|a| arc_sample_interval(a, i, n))))
    })
}

pub(super) fn has_non_collinear_triple(pts: &[[f64; 2]], eps_area: f64) -> bool {
    let Some(&p0) = pts.first() else {
        return false;
    };
    let mut best = p0;
    let mut best_d2 = 0.0_f64;
    for &p in &pts[1..] {
        let dx = p[0] - p0[0];
        let dy = p[1] - p0[1];
        let d2 = dx * dx + dy * dy;
        if d2 > best_d2 {
            best_d2 = d2;
            best = p;
        }
    }
    if best_d2 == 0.0 {
        return false;
    }
    let ux = best[0] - p0[0];
    let uy = best[1] - p0[1];
    pts.iter().any(|&p| {
        let cross = ux * (p[1] - p0[1]) - uy * (p[0] - p0[0]);
        0.5 * cross.abs() > eps_area
    })
}

/// Promote a planar 2D polyline (`LWPOLYLINE` / 2D `POLYLINE` without DXF closure flag) whose
/// placed start and end vertices coincide within the scale-adaptive closure tolerance into an
/// intact closed contour for area consumers, keeping `SceneEntity.closed` and `SceneEntity.length`
/// untouched for queries and length accounting.
pub(super) fn planar_polyline_closed_contour<'a>(
    idx: usize,
    ent: &'a SceneEntity,
    space_scale: f64,
    gap_tol_opt: Option<f64>,
) -> Option<ClosedContourInput<'a>> {
    if ent.closed
        || !matches!(ent.etype.as_str(), "LWPOLYLINE" | "POLYLINE")
        || !ent.spatial.as_ref().is_none_or(|s| {
            matches!(s.geometry.as_ref(), spatial::Geometry::Planar { .. })
        })
        || ent.points.len() < 4
    {
        return None;
    }
    let first = *ent.points.first()?;
    let last = *ent.points.last()?;
    if ![first[0], first[1], last[0], last[1]]
        .into_iter()
        .chain(ent.bbox)
        .all(f64::is_finite)
    {
        return None;
    }
    let diag = (ent.bbox[2] - ent.bbox[0]).hypot(ent.bbox[3] - ent.bbox[1]);
    if !diag.is_finite() || diag <= 0.0 {
        return None;
    }
    let drafting = local_length_tolerance(diag);
    let roundoff = local_roundoff(drafting);
    let close_tol = gap_tol_opt
        .filter(|g| g.is_finite() && *g >= 0.0)
        .map_or(drafting, |gap| drafting.min(gap * space_scale).max(roundoff));
    let gap_space = (last[0] - first[0]).hypot(last[1] - first[1]);
    if !gap_space.is_finite() || gap_space > close_tol {
        return None;
    }
    let ring = if last == first {
        &ent.points[..ent.points.len() - 1]
    } else {
        &ent.points[..]
    };
    if ring.len() < 3 {
        return None;
    }
    let (_, eps_area) = ring_tolerances(ent.bbox, drafting);
    let has_curvs = !ent.seg_curvatures.is_empty() && ent.seg_curvatures.len() + 1 == ent.points.len();
    if !has_curvs && !has_non_collinear_triple(ring, eps_area) {
        return None;
    }
    let chord_signed =
        signed_walk_area(ring.iter().map(|&[x, y]| [x - ent.bbox[0], y - ent.bbox[1]]));
    let delta_sum: f64 = if has_curvs {
        ent.seg_curvatures.iter().map(|&(d, _)| d).sum()
    } else {
        0.0
    };
    let area_space = (chord_signed + delta_sum).abs();
    let inv_scale = 1.0 / space_scale;
    let inv_scale2 = inv_scale * inv_scale;
    let exact_area = (area_space.is_finite() && area_space > eps_area)
        .then_some(area_space * inv_scale2);
    let exact_perim = (ent.length.is_finite() && ent.length > 0.0)
        .then_some(ent.length + gap_space * inv_scale);
    let curve_segments = ent.curve_segments.as_deref().map(Vec::as_slice);
    let is_curved = curve_segments.is_some() || has_curvs;
    let src = if ent.etype == "LWPOLYLINE" {
        "lwpolyline"
    } else {
        "polyline"
    };
    Some(ClosedContourInput {
        rows: vec![idx],
        pts: std::borrow::Cow::Borrowed(ring),
        layer: ent.layer.clone(),
        src,
        exact_area,
        exact_perim,
        exact_bbox: Some(ent.bbox),
        arc: None,
        curve_segments,
        is_curved,
        gap_bridged: gap_space > roundoff,
        faces: Default::default(),
    })
}

pub(super) fn arc_sample_interval(arc: crate::transform::ProjectedArc, i: usize, n: usize) -> crate::transform::ProjectedArc {
    let step = arc.sweep / n as f64;
    crate::transform::ProjectedArc { start: arc.start + step * i as f64, sweep: step, ..arc }
}

pub trait AreaScopeArg<'s, 'b: 's> {
    fn into_scope_and_gap(self) -> (&'s AreaCollectScope<'b>, Option<f64>);
}

impl<'s, 'b: 's> AreaScopeArg<'s, 'b> for &'s AreaCollectScope<'b> {
    fn into_scope_and_gap(self) -> (&'s AreaCollectScope<'b>, Option<f64>) {
        (self, None)
    }
}

impl<'s, 'b: 's> AreaScopeArg<'s, 'b> for (&'s AreaCollectScope<'b>, Option<f64>) {
    fn into_scope_and_gap(self) -> (&'s AreaCollectScope<'b>, Option<f64>) {
        self
    }
}

/// Recovered contours must obey the same INSERT gates as the diagnostics:
/// an explicitly layered sibling of a hidden reference is also hidden.
/// Borrow placement paths so two instances of one definition remain distinct.
struct ViewportFreeze<'a> {
    layers: &'a HashSet<String>,
    gates: HashMap<&'a [String], &'a BlockInstanceRow>,
}

impl<'a> ViewportFreeze<'a> {
    fn new(scene: &'a NormalizedScene, layers: &'a HashSet<String>) -> Self {
        let gates = scene.block_instances.iter()
            .filter(|row| row.referenced_document_id.is_some()
                || row.source_document_id != 0
                || layers.contains(&row.layer.to_ascii_lowercase()))
            .map(|row| (row.insert_handle_path.as_ref(), row))
            .collect();
        Self { layers, gates }
    }

    fn hides(&self, entity: &SceneEntity) -> bool {
        let path = entity.insert_handle_path.as_ref();
        let mut prefix = String::new();
        if !self.gates.is_empty() {
            for depth in 1..=path.len() {
                let Some(row) = self.gates.get(&path[..depth]) else { continue };
                if self.layers.contains(&format!("{prefix}{}", row.layer.to_ascii_lowercase())) {
                    return true;
                }
                if row.referenced_document_id.is_some() {
                    prefix.push_str(&row.raw_block_name.to_ascii_lowercase());
                    prefix.push('|');
                }
            }
        }
        prefix.push_str(&entity.layer);
        prefix.make_ascii_lowercase();
        self.layers.contains(&prefix)
    }
}

pub fn collect_scene_area_inputs<'a, 's, 'b: 's>(
    scene: &'a NormalizedScene,
    candidate_indices: Option<Vec<usize>>,
    scope_arg: impl AreaScopeArg<'s, 'b>,
) -> CollectedSceneAreaInputs<'a> {
    let (scope, gap_tol_opt) = scope_arg.into_scope_and_gap();
    let layer_set: HashSet<String> = scope
        .layers
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let freeze = scope.frozen_layers.filter(|f| !f.is_empty()).map(|f| ViewportFreeze::new(scene, f));
    let covered = freeze.as_ref().filter(|_| !scope.include_occluded).and_then(|view| {
        wipeout::viewport_occlusion(scene, candidate_indices.as_deref(), |mask| view.hides(mask))
    });
    let cont_axes = scope.norm_bbox.map(bbox_axis_eps);

    let mut by_space: HashMap<String, AreaSpaceBucket<'a>> = HashMap::new();
    let mut excluded_nonplot_map: HashMap<String, (String, usize, f64)> = HashMap::new();
    let mut open_arc_candidates: Vec<usize> = Vec::new();
    let mut omitted: Vec<usize> = Vec::new();
    let mut visible = |&idx: &usize| {
        let ent = &scene.entities[idx];
        if !scope.include_occluded && ent.occluded_by_wipeout
            && covered.as_ref().is_none_or(|rows| rows.binary_search(&idx).is_ok())
        {
            return false;
        }
        if let Some(nb) = scope.norm_bbox {
            if !boxes_intersect(ent.bbox, nb) {
                return false;
            }
        }
        if freeze.as_ref().is_some_and(|view| view.hides(ent))
            || (!layer_set.is_empty() && !layer_set.contains(&ent.layer.to_ascii_lowercase()))
        {
            return false;
        }
        // T5 non-plotting layer rule (v5 §5): `Defpoints` and `Layer.is_plottable == false`
        // do NOT participate in default area/loop calculations unless `--include-nonplot-layers`
        // is set or the caller explicitly filtered for that layer.
        if !ent.area_candidate() {
            return false;
        }
        if !scene.layers.measure_entity(ent, scope.include_nonplot_layers, !layer_set.is_empty()) {
            let canon = scene.layers.canonical_name(&ent.layer).to_string();
            let entry = excluded_nonplot_map
                .entry(ent.layer.to_ascii_lowercase())
                .or_insert_with(|| (canon, 0, 0.0));
            entry.1 += 1;
            // Viewport finalize already restored `length` (never a DIMENSION here): no 2nd divide.
            if ent.length.is_finite() && ent.length > 0.0 {
                entry.2 += ent.length;
            }
            return false;
        }
        if ent.etype == "ARC" && !ent.closed && ent.projected_arc.is_some() {
            open_arc_candidates.push(idx);
        }
        true
    };
    // Reuse sorted spatial hits. A full scan needs only the retained row IDs.
    let visible_indices = match candidate_indices {
        Some(mut indices) => {
            indices.retain(visible);
            indices
        }
        None => {
            let mut indices = Vec::with_capacity(scene.entities.len());
            indices.extend((0..scene.entities.len()).filter(&mut visible));
            indices
        }
    };

    let consumed_arc_indices = reconstruct_full_co_conic_open_arcs(
        scene,
        &open_arc_candidates,
        scope.norm_bbox,
        cont_axes,
        &mut by_space,
    );

    for idx in visible_indices {
        if consumed_arc_indices.contains(&idx) {
            continue;
        }
        let ent = &scene.entities[idx];
        match ent.etype.as_str() {
            "HATCH" => {
                if let (Some(nb), Some((ex, ey))) = (scope.norm_bbox, cont_axes) {
                    if !bbox_contained_in_axes(ent.bbox, nb, ex, ey) {
                        continue;
                    }
                }
                if ent.area.is_finite() && ent.area > 0.0 {
                    by_space
                        .entry(ent.space.clone())
                        .or_default()
                        .hatch_area_space += ent.area;
                } else {
                    by_space
                        .entry(ent.space.clone())
                        .or_default()
                        .zero_area_hatches += 1;
                }
            }
            "REGION" => region_area::collect_row(scene, idx, scope.norm_bbox, &mut by_space, &mut omitted),
            "LWPOLYLINE" | "POLYLINE" | "CIRCLE" | "ARC" | "ELLIPSE" | "SPLINE"
                if ent.closed_for_area() =>
            {
                if let (Some(nb), Some((ex, ey))) = (scope.norm_bbox, cont_axes) {
                    if !bbox_contained_in_axes(ent.bbox, nb, ex, ey) {
                        continue;
                    }
                }
                if ent.points.len() >= 3 {
                    let src = match ent.etype.as_str() {
                        "LWPOLYLINE" => "lwpolyline",
                        "POLYLINE" => "polyline",
                        "CIRCLE" => "circle",
                        "ARC" => "arc",
                        "SPLINE" => "spline",
                        _ => "ellipse",
                    };
                    let is_analytic = matches!(
                        ent.etype.as_str(),
                        "CIRCLE" | "ARC" | "ELLIPSE" | "LWPOLYLINE" | "POLYLINE"
                    );
                    // Map controls are in placed coordinates; viewport rows
                    // already store their areas and lengths in model units.
                    let spline_area = ent.spline_map.as_deref().and_then(|m| m.signed_chord_area())
                        .map(|a| if ent.closed { ent.area } else { a.abs() });
                    let exact_area = is_analytic
                        .then_some(ent.area)
                        .or(spline_area)
                        .filter(|a| a.is_finite() && *a > 0.0);
                    let exact_perim = (is_analytic || spline_area.is_some())
                        .then_some(ent.length)
                        .filter(|l| l.is_finite() && *l > 0.0);
                    let exact_bbox = is_analytic.then_some(ent.bbox);
                    let is_curved = matches!(ent.etype.as_str(), "CIRCLE" | "ARC" | "ELLIPSE" | "SPLINE")
                        || ent.projected_arc.is_some()
                        || ent.curve_segments.is_some()
                        || !ent.seg_curvatures.is_empty();
                    by_space
                        .entry(ent.space.clone())
                        .or_default()
                        .closed_contours
                        .push(ClosedContourInput {
                            rows: vec![idx],
                            pts: std::borrow::Cow::Borrowed(&ent.points),
                            layer: ent.layer.clone(),
                            src,
                            exact_area,
                            exact_perim,
                            exact_bbox,
                            arc: ent.projected_arc.as_deref().copied(),
                            curve_segments: ent.curve_segments.as_deref().map(Vec::as_slice),
                            is_curved,
                            gap_bridged: false,
                            faces: Default::default(),
                        });
                }
            }
            "LWPOLYLINE" | "POLYLINE"
                if !ent.closed
                    && planar_polyline_closed_contour(
                        idx,
                        ent,
                        scene.space_scale(&ent.space),
                        gap_tol_opt,
                    )
                    .is_some() =>
            {
                if let (Some(nb), Some((ex, ey))) = (scope.norm_bbox, cont_axes) {
                    if !bbox_contained_in_axes(ent.bbox, nb, ex, ey) {
                        continue;
                    }
                }
                if let Some(ci) = planar_polyline_closed_contour(
                    idx,
                    ent,
                    scene.space_scale(&ent.space),
                    gap_tol_opt,
                ) {
                    by_space
                        .entry(ent.space.clone())
                        .or_default()
                        .closed_contours
                        .push(ci);
                }
            }
            "LINE" | "ARC" | "LWPOLYLINE" | "POLYLINE" | "ELLIPSE" | "SPLINE" if !ent.closed => {
                if ent.points.len() >= 2 {
                    let bucket = by_space.entry(ent.space.clone()).or_default();
                    let n_segs = ent.points.len() - 1;
                    let has_curvs = ent.seg_curvatures.len() == n_segs;
                    let ent_arc_opt = ent.projected_arc.as_deref().copied();
                    let poly = ent.curve_segments.as_deref().map_or(&[][..], Vec::as_slice);
                    let mut intervals = open_poly_intervals(poly);
                    let ent_layer_arc: Arc<str> = Arc::from(ent.layer.as_str());
                    for (seg_idx, w) in ent.points.windows(2).enumerate() {
                        let interval = intervals.next().map(|(_, arc)| arc);
                        if w[0][0].is_finite()
                            && w[0][1].is_finite()
                            && w[1][0].is_finite()
                            && w[1][1].is_finite()
                            && (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]) > 0.0
                        {
                            let (delta_area, exact_len) = if has_curvs {
                                ent.seg_curvatures[seg_idx]
                            } else {
                                (0.0, 0.0)
                            };
                            let src_arc = ent_arc_opt.map(|a| arc_sample_interval(a, seg_idx, n_segs))
                                .or_else(|| interval.flatten())
                                .filter(|_| has_curvs && exact_len > 0.0);
                            let is_approx = ent.etype == "SPLINE"
                                || (matches!(ent.etype.as_str(), "ARC" | "ELLIPSE") && src_arc.is_none())
                                || (!poly.is_empty() && (interval.is_none() || !has_curvs))
                                || (exact_len > 0.0 && src_arc.is_none());
                            bucket.open_segments.push(OpenSeg {
                                origin: Some(EdgeSource::whole(idx, seg_idx)),
                                a: (w[0][0], w[0][1]),
                                b: (w[1][0], w[1][1]),
                                layer: Arc::clone(&ent_layer_arc),
                                delta_area,
                                exact_len,
                                is_approx,
                                src_arc,
                            });
                        }
                    }
                }
            }
            _ => {}
        }
    }

    CollectedSceneAreaInputs {
        by_space,
        excluded_nonplot_map,
        omitted_regions: region_area::omitted_boxes(scene, &omitted),
    }
}

pub(super) enum LoopWork {
    Whole,
    LayersOnly,
    Reserved { layers: bool, plan: Option<stitch::LinePlan> },
    WithLayers,
    NativePaper(Vec<usize>),
    #[cfg(test)]
    Limited { layers: bool, limit: u64 },
}

// Input-derived working-set estimate. Noding splits and curve refinement have
// separate growth limits. Groups share segment indices, not OpenSeg copies.
pub(super) fn estimate_loop_workspace<'a>(
    entities: impl Iterator<Item = &'a SceneEntity>,
    per_layer: bool,
) -> usize {
    use std::mem::size_of;
    entities.fold(0usize, |bytes, e| {
        let points = e.points.len();
        let edges = if e.closed { 0 } else { points.saturating_sub(1) };
        let curves = e.curve_segments.as_ref().map_or(0, |s| s.len());
        let point_bytes = size_of::<[f64; 2]>() * (2 + usize::from(per_layer));
        let edge_bytes = size_of::<OpenSeg>() * (2 + usize::from(per_layer))
            + size_of::<Option<EdgeSource>>() + 2 * size_of::<(usize, EdgeSource)>()
            + size_of::<usize>() * (2 + 2 * usize::from(per_layer));
        bytes.saturating_add(256)
            .saturating_add(points.saturating_mul(point_bytes))
            .saturating_add(edges.saturating_mul(edge_bytes))
            .saturating_add(curves.saturating_mul(size_of::<PolyCurveSeg>() * (1 + usize::from(per_layer))))
            .saturating_add(e.projected_arc.as_deref().map_or(0, std::mem::size_of_val))
    })
}

struct RawLoopWorld {
    // Outer ring first, then any intrinsic holes. Only the outer ring becomes row vertices.
    inputs: std::ops::Range<usize>,
    origins: LoopOrigins,
    layer: String,
    is_mixed: bool,
    source_layers: Vec<String>,
    src: &'static str,
    area_space: f64,
    perim_space: f64,
    stitched_center: Option<[f64; 2]>,
    bbox_world: [f64; 4],
}

/// Own the working buffers until all spaces have had first call on the budget.
/// The row pass takes each contour's points by move, never by clone.
struct CompletedSpace {
    scale: f64,
    deferred: Option<(stitch::Deferred, Vec<OpenSeg>)>,
    all_overlay_inputs: Vec<AreaContour>,
    by_layer_inputs: BTreeMap<String, Vec<usize>>,
    bounds: FxHashMap<usize, CurveEvidence>,
    budget: spline_nodes::SamplingBudget,
    raw_loops: Vec<RawLoopWorld>,
    aliases: FxHashMap<usize, usize>,
    whole: Option<(f64, bool)>,
}

struct AreaReportScope<'a> {
    scene: &'a NormalizedScene,
    native_paper: bool,
    include_occluded: bool,
    med_text_h_world: f64,
    gap_tol_opt: Option<f64>,
    norm_bbox: Option<[f64; 4]>,
    overlay_budget: &'a OverlayBudget,
}

fn cycle_is_curved(cycle: &StitchedCycleLocal, polygon_area: f64) -> bool {
    cycle.used_approx || cycle.curve_segments.is_some() || cycle.exact_area.is_some_and(|area| {
        polygon_area > 0.0 && (area - polygon_area).abs() / area.max(1e-12) > 1e-7
    })
}

impl AreaReportScope<'_> {
    fn cycle_bounds(&self, cycle: &StitchedCycleLocal) -> Option<[f64; 4]> {
        if cycle.pts.len() < 3 {
            return None;
        }
        let bounds = bbox_from_points(&cycle.pts)?;
        if let Some(window) = self.norm_bbox {
            let (ex, ey) = bbox_axis_eps(window);
            if !bbox_contained_in_axes(bounds, window, ex, ey) {
                return None;
            }
        }
        Some(bounds)
    }

    fn record(
        &self, evidence: &mut FxHashMap<usize, CurveEvidence>, budget: &mut spline_nodes::SamplingBudget,
        index: usize, cycle: &StitchedCycleLocal,
    ) {
        let origins = &cycle.origins;
        if cycle.curve_segments.is_none() || origins.edges.iter().any(|(_, edge)| {
            self.scene.entities[edge.chord[0]].etype == "SPLINE"
        }) {
            let result = spline_nodes::sampled_ring_bound(self.scene, &cycle.pts, origins, budget);
            evidence.insert(index, CurveEvidence {
                bound: result,
                spline_partition: origins.spline_partition,
            });
        }
    }
}

impl CompletedSpace {
    fn publish(
        self,
        scope: &AreaReportScope<'_>,
        rows: &mut Vec<ClosedLoopRow>,
        ring_buffer: &mut RingBuffer,
        _space_idx: usize,
    ) {
        let Self { raw_loops, mut all_overlay_inputs, aliases, scale, .. } = self;
        let scene = scope.scene;
        let inv_scale = 1.0 / scale;
        let inv_scale2 = inv_scale * inv_scale;
        let m2_factor = scene.units.to_meters.map(|m| m * m);
        crate::cad_trace!("area.before_rows", "rows" => raw_loops.len());
        // Publish the same representatives as the overlay. Split contours
        // must agree on intrinsic holes too, not just on the outer boundary.
        let mut published: FxHashMap<(usize, usize), (usize, usize)> = FxHashMap::default();
        for (rl_idx, mut rl) in raw_loops.into_iter().enumerate() {
            if rl_idx.is_multiple_of(256)
                && (scope.overlay_budget.loop_work.is_cancelled()
                    || cad_kernel::request_ctx::request_cancelled())
            {
                scope.overlay_budget.loop_work.mark_cancelled();
                break;
            }
            let outer = rl.inputs.start;
            #[cfg(any(test, feature = "test-probes"))]
            rl.origins.area_inputs.extend(rl.inputs.clone().map(|i| (_space_idx, i)));
            let bb = rl.bbox_world;
            let rl_diag = (bb[2] - bb[0]).hypot(bb[3] - bb[1]);
            if !rl_diag.is_finite() || rl_diag <= 0.0 {
                continue;
            }
            let rl_eps_len = local_length_tolerance(rl_diag);
            let rl_eps_area = area_floor(&all_overlay_inputs[outer], rl_eps_len * rl_eps_len);
            if rl.area_space <= rl_eps_area {
                continue;
            }
            let identity = |i| std::iter::successors(Some(i), |i| aliases.get(i).copied()).fold(i, |_, i| i);
            let key = (identity(outer), rl.inputs.len());
            let prior = published.get(&key).copied().filter(|&(_, first)| {
                (1..rl.inputs.len()).all(|j| identity(first + j) == identity(outer + j))
            });
            if let Some((prior, _)) = prior {
                let kept = Arc::make_mut(&mut rows[prior].origins);
                kept.merge_duplicate_evidence(&mut rl.origins);
                #[cfg(any(test, feature = "test-probes"))]
                kept.area_inputs.extend(rl.origins.area_inputs);
                kept.duplicates.extend(rl.origins.contours);
                kept.duplicates.extend(rl.origins.edges.iter().map(|(_, o)| o.chord[0]));
                continue;
            }
            published.insert(key, (rows.len(), outer));
            let area = rl.area_space * inv_scale2;
            let perimeter = rl.perim_space * inv_scale;
            let contour = &mut all_overlay_inputs[outer];
            let support = contour_identity::support(contour.2, contour.3.as_deref());
            rl.origins.support = support.map(Box::new);
            let world_pts = std::mem::take(&mut contour.0);
            let centroid = rl.stitched_center
                .unwrap_or_else(|| ring_buffer.compute(&world_pts, [bb[0], bb[1]]));

            let env = AABB::from_corners([bb[0], bb[1]], [bb[2], bb[3]]);
            let mut text_hits: Vec<usize> = scene
                .text_rtree()
                .locate_in_envelope_intersecting(env)
                .filter(|hit| scope.include_occluded || !scene.entities[hit.data].occluded_by_wipeout)
                .filter(|hit| !scope.native_paper || scene.entities[hit.data].space.eq_ignore_ascii_case(&scene.active_layout))
                .filter_map(|cand| {
                    let p = *cand.geom();
                    if support.map_or_else(|| point_in_polygon(p[0], p[1], &world_pts),
                        |arc| contour_identity::contains_point(arc, p)) {
                        Some(cand.data)
                    } else {
                        None
                    }
                })
                .collect();
            text_hits.sort_unstable();
            let contained_texts: Vec<String> = text_hits
                .into_iter()
                .filter_map(|ti| scene.entities[ti].text.clone())
                .collect();

            rows.push(ClosedLoopRow {
                measurement: None,
                origins: Arc::new(rl.origins),
                endpoint_cluster: None,
                touching_hole_candidate: None,
                id: 0,
                layer: rl.layer,
                layer_kind: if rl.is_mixed {
                    "mixed".to_string()
                } else {
                    "single".to_string()
                },
                source_layers: rl.source_layers,
                area,
                area_m2: m2_factor.map(|f| area * f),
                perimeter,
                bbox: bb,
                centroid,
                vertices: world_pts,
                contained_texts,
                source: rl.src.to_string(),
            });
        }
    }
}

#[derive(Default)]
struct LayerTotals {
    by_layer_net_area: HashMap<String, f64>,
    approximate: HashMap<String, bool>,
    failures: BTreeMap<String, &'static str>,
    trace_per_layer_restitch_layers: usize,
    trace_per_layer_restitch_segs: usize,
    overlay_calls: usize,
}

impl LayerTotals {
    fn accumulate(&mut self, key: String, net: f64, curved: bool) {
        if curved {
            self.approximate.insert(key.clone(), true);
        }
        if net > 0. {
            *self.by_layer_net_area.entry(key).or_default() += net;
        }
    }

    fn collect(&mut self, space: &mut CompletedSpace, scope: &AreaReportScope<'_>, budget: &OverlayBudget) {
        let whole_len = space.all_overlay_inputs.len();
        let inv_scale = 1.0 / space.scale;
        let inv_scale2 = inv_scale * inv_scale;
        let mut inputs = std::mem::take(&mut space.by_layer_inputs);
        if let Some((plan, segments)) = space.deferred.take() {
            let detail = plan.run(scope.scene, &segments,
                (space.scale, scope.med_text_h_world, scope.gap_tol_opt), &budget.loop_work);
            drop(segments);
            self.trace_per_layer_restitch_layers += detail.isolated.len();
            self.trace_per_layer_restitch_segs += detail.restitch_segs;
            for key in detail.approximate_layers {
                self.approximate.insert(key, true);
            }
            self.failures.extend(detail.failures);
            for (key, cycles) in detail.isolated {
                let entry = inputs.entry(key).or_default();
                for cycle in cycles {
                    let Some(bb) = scope.cycle_bounds(&cycle) else { continue };
                    let polygon_area = signed_walk_area(cycle.pts.iter().map(|&[x, y]| {
                        [x - bb[0], y - bb[1]]
                    })).abs();
                    let curved = cycle_is_curved(&cycle, polygon_area);
                    let index = space.all_overlay_inputs.len();
                    // Adjacent spline faces use their partition to sum integrated
                    // areas. This is solver input even when tracing is disabled.
                    if curved {
                        scope.record(&mut space.bounds, &mut space.budget, index, &cycle);
                    }
                    entry.push(index);
                    space.all_overlay_inputs.push((
                        cycle.pts, cycle.exact_area, None, cycle.curve_segments, curved, Default::default(),
                    ));
                }
            }
        } else if let Some((net, curved)) = space.whole.filter(|_| {
            inputs.len() == 1 && inputs.values().next().is_some_and(|v| v.len() == whole_len)
        }) {
            if let Some((key, _)) = inputs.into_iter().next() {
                self.accumulate(key, net * inv_scale2, curved);
            }
            return;
        }
        // An unordered work queue would change which layer receives the last units.
        let evidence = (!space.bounds.is_empty()).then_some(&space.bounds);
        for (key, indices) in inputs {
            if self.failures.contains_key(&key) {
                continue;
            }
            self.overlay_calls += 1;
            let result = evaluate_layer(&space.all_overlay_inputs, indices, evidence, budget);
            crate::cad_trace!("area.layer_overlay", "layer"=>key, "reason"=>result.as_ref().err(),
                "work_used"=>budget.loop_work.work_used());
            match result {
                Err(reason) => { self.failures.insert(key, reason); }
                Ok((net, curved)) => self.accumulate(key, net * inv_scale2, curved),
            }
        }
        space.all_overlay_inputs.truncate(whole_len);
    }
}

fn evaluate_layer(
    contours: &[AreaContour],
    indices: Vec<usize>,
    evidence: Option<&FxHashMap<usize, CurveEvidence>>,
    budget: &OverlayBudget,
) -> Result<(f64, bool), &'static str> {
    if budget.loop_work.is_cancelled() || cad_kernel::request_ctx::request_cancelled() {
        budget.loop_work.mark_cancelled();
        return Err("cancelled");
    }
    if budget.loop_work.is_exceeded() {
        return Err("layer_loop_budget_exceeded");
    }
    let mut error = OverlayError::default();
    let (net, _, _, partial, curved) = partitioned_area_indices(
        contours, indices.into_iter(), evidence, &mut error, budget,
        #[cfg(any(test, feature = "test-probes"))] None,
    );
    if budget.loop_work.is_exceeded() {
        Err("layer_loop_budget_exceeded")
    } else if error.unresolved_containment {
        Err("layer_unresolved_curve_containment")
    } else if partial {
        Err("layer_conic_overlay_point_budget")
    } else {
        Ok((net, curved))
    }
}

pub(super) fn compute_closed_loops_with_all_opts_budgeted(
    scene: &NormalizedScene,
    layers: &[String],
    bbox_filter: Option<[f64; 4]>,
    gap_tol_opt: Option<f64>,
    include_nonplot_layers: bool,
    include_occluded: bool,
    work: LoopWork,
) -> LoopOverlaySummary {
    #[cfg(test)]
    let (work, overlay_budget) = match work {
        LoopWork::Limited { layers, limit } => (
            if layers { LoopWork::WithLayers } else { LoopWork::Whole },
            OverlayBudget::with_work_limit(limit),
        ),
        work => (work, OverlayBudget::default()),
    };
    #[cfg(not(test))]
    let overlay_budget = OverlayBudget::default();
    let native_paper = matches!(work, LoopWork::NativePaper(_));
    let layers_only = matches!(work, LoopWork::LayersOnly);
    let compute_per_layer = native_paper || layers_only
        || matches!(work, LoopWork::WithLayers | LoopWork::Reserved { layers: true, .. });
    let reserved = matches!(work, LoopWork::Reserved { .. });
    let norm_bbox = bbox_filter.map(normalize_bbox);
    let cont_axes = norm_bbox.map(bbox_axis_eps);

    let mut prepared = None;
    let mut open_segments_processed = 0usize;
    let candidate_indices = match work {
        LoopWork::Reserved { plan: Some(plan), .. } => {
            open_segments_processed = plan.singles;
            prepared = Some(plan.jobs);
            Some(plan.rows)
        }
        LoopWork::NativePaper(ids) => Some(ids),
        _ => norm_bbox.map(|nb| {
            let env = AABB::from_corners([nb[0], nb[1]], [nb[2], nb[3]]);
            let mut idxs: Vec<usize> = scene
                .entity_rtree
                .locate_in_envelope_intersecting(env)
                .map(|item| item.data)
                .collect();
            idxs.sort_unstable();
            idxs
        }),
    };

    let _local_budget_guard = if !reserved {
        let est_bytes = match &candidate_indices {
            Some(ids) => estimate_loop_workspace(
                ids.iter().map(|&i| &scene.entities[i]),
                compute_per_layer,
            ),
            None => estimate_loop_workspace(scene.entities.iter(), compute_per_layer),
        };
        match crate::memory_budget::reserve("closed loops", est_bytes) {
            Ok(g) => Some(g),
            Err(reason) => {
                return LoopOverlaySummary {
                    overlay_error: OverlayError::default(),
                    clip_area: None,
                    #[cfg(any(test, feature = "test-probes"))]
                    traces: vec![],
                    rows: Vec::new(),
                    total_net_area: None,
                    total_gross_area: None,
                    total_net_area_lower_bound: None,
                    total_gross_area_lower_bound: Some(0.0),
                    area_certainty: AreaCertainty::Unavailable,
                    hatch_area: 0.0,
                    total_net_area_m2: None,
                    overlay_shapes_count: 0,
                    open_segments_processed: 0,
                    stitched_open_cycles: 0,
                    by_layer_net_area: HashMap::new(),
                    by_layer_certainty: HashMap::new(),
                    loops_incomplete: true,
                    degraded: true,
                    degraded_reasons: vec![reason],
                    partial_reasons: Vec::new(),
                    loop_work_used: None,
                    loop_work_limit: None,
                    loop_elapsed_ms: None,
                    excluded_nonplot_layers: Vec::new(),
                    gap_tol_applied: gap_tol_opt.filter(|gt| gt.is_finite() && *gt > 0.0),
                    gap_snapped_count: 0,
                };
            }
        }
    } else {
        None
    };

    let med_text_h_world = match &candidate_indices {
        Some(ids) if native_paper => median_text_height(ids.iter().map(|&i| &scene.entities[i])),
        _ => median_text_height_world(scene),
    };
    let CollectedSceneAreaInputs {
        mut by_space,
        excluded_nonplot_map,
        omitted_regions,
    } = collect_scene_area_inputs(
        scene,
        candidate_indices,
        (
            &AreaCollectScope {
                layers,
                frozen_layers: None,
                norm_bbox,
                include_nonplot_layers,
                include_occluded,
            },
            gap_tol_opt,
        ),
    );

    let m2_factor = scene.units.to_meters.map(|m| m * m);
    let mut rows: Vec<ClosedLoopRow> = Vec::new();
    let mut ring_buffer = RingBuffer::default();
    #[cfg(any(test, feature = "test-probes"))]
    let mut traces = Vec::new();
    let mut overlay_error = OverlayError::default();
    let mut total_net_area = 0.0_f64;
    let mut total_gross_area = 0.0_f64;
    let mut total_hatch_area = 0.0_f64;
    let mut total_zero_area_hatches = 0usize;
    let mut overlay_shapes_count = 0usize;
    let mut stitched_open_cycles = 0usize;
    let mut gap_snapped_count = 0usize;
    let gap_tol_applied = gap_tol_opt.filter(|gt| gt.is_finite() && *gt > 0.0);
    let mut layer_totals = LayerTotals::default();
    let mut completed_spaces = Vec::new();
    let mut degraded_reasons = collect_scene_input_degradations(scene);
    degraded_reasons.extend(region_area::selection_reason(&omitted_regions));
    let mut any_incomplete = !degraded_reasons.is_empty();
    let mut any_area_degraded = any_incomplete;
    let mut used_curve_approx = scene.projection_errors.iter().any(|r| r.starts_with("helix_"));
    let mut trace_overlay_calls = 0usize;
    let mut clip_area = None;

    let scope = AreaReportScope {
        scene, native_paper, include_occluded, med_text_h_world, gap_tol_opt, norm_bbox,
        overlay_budget: &overlay_budget,
    };
    let mut space_names: Vec<String> = by_space.keys().cloned().collect();
    space_names.sort();

    for (_space_idx, space_name) in space_names.into_iter().enumerate() {
        let Some(bucket) = by_space.remove(&space_name) else {
            continue;
        };
        let scale = scene.space_scale(&space_name);
        let inv_scale = 1.0 / scale;
        let inv_scale2 = inv_scale * inv_scale;
        if bucket.hatch_area_space.is_finite() && bucket.hatch_area_space > 0.0 {
            total_hatch_area += bucket.hatch_area_space * inv_scale2;
        }
        total_zero_area_hatches = total_zero_area_hatches.saturating_add(bucket.zero_area_hatches);

        let whole = stitch_open_segments_for_space(
            scene,
            &bucket.open_segments,
            scale,
            med_text_h_world,
            gap_tol_opt,
            compute_per_layer,
            prepared.take(),
            Some(&overlay_budget.loop_work),
        );
        let deferred = whole.deferred.map(|plan| (plan, bucket.open_segments));
        open_segments_processed += whole.processed;
        gap_snapped_count += whole.gap_snapped;
        used_curve_approx |= whole.used_approx;
        for key in whole.approximate_layers {
            layer_totals.approximate.insert(key, true);
        }
        let mut reasons = whole.reasons;
        if whole.any_step_trunc {
            reasons.push("loop_cycle_step_limit_reached".to_owned());
        }
        for reason in reasons {
            any_incomplete = true;
            any_area_degraded = true;
            if !degraded_reasons.contains(&reason) {
                degraded_reasons.push(reason);
            }
        }
        stitched_open_cycles += whole.stitched.len();
        let stitched_world = whole.stitched;
        let mut all_overlay_inputs: Vec<AreaContour> =
            Vec::with_capacity(bucket.closed_contours.len() + stitched_world.len());
        let mut by_layer_inputs: BTreeMap<String, Vec<usize>> = BTreeMap::new();

        let mut raw_loops: Vec<RawLoopWorld> =
            Vec::with_capacity(bucket.closed_contours.len() + stitched_world.len());

        let mut reusable_ov = FloatOverlay::<[f64; 2], i64>::new_empty(
            Default::default(),
            Default::default(),
            64,
        );
        // Share recovered bounds by input index. Only whole-space contours
        // contribute to the published net area, even when layers are rebuilt.
        let mut bounds = FxHashMap::default();
        let mut shifted = Vec::new();
        for ci in bucket.closed_contours {
            if !overlay_budget
                .loop_work
                .check_contour_count(raw_loops.len() + 1, "contour_preparation")
                || !overlay_budget
                    .loop_work
                    .charge_work((ci.pts.len() as u64).max(4), "contour_preparation")
            {
                break;
            }
            let Some(local) = ci.prepare(&mut reusable_ov, &mut ring_buffer, &mut shifted) else {
                continue;
            };
            if local.shapes.is_some()
                && !overlay_budget
                    .loop_work
                    .charge_work((ci.pts.len() as u64).saturating_mul(4), "self_intersection_split")
            {
                break;
            }
            if ci.gap_bridged {
                gap_snapped_count += 1;
                *layer_totals.approximate
                    .entry(ci.layer.to_ascii_lowercase())
                    .or_insert(false) = true;
            }
            let [ci_ox, ci_oy, _, _] = local.bbox;
            let ci_eps_area = local.eps_area;
            if let Some(shapes) = local.shapes {
                // Self-touching / self-intersecting contour (e.g. A04 keyhole):
                // Preserve outer ring AND ALL intrinsic hole rings (`shape[1..]`).
                if ci.is_curved {
                    used_curve_approx = true;
                    *layer_totals.approximate
                        .entry(ci.layer.to_ascii_lowercase())
                        .or_insert(false) = true;
                }
                for shape in shapes {
                    let mut holes = shape.into_iter();
                    let Some(mut outer_world) = holes.next() else {
                        continue;
                    };
                    let Some(mut shape_net_area) = split_ring_area(&outer_world, ci_eps_area) else {
                        continue;
                    };
                    let perim_space = polyline_perimeter(&outer_world, true);
                    restore_ring_origin(&mut outer_world, ci_ox, ci_oy);
                    let Some(bb_world) = bbox_from_points(&outer_world) else {
                        continue;
                    };
                    if let (Some(nb), Some((ex, ey))) = (norm_bbox, cont_axes) {
                        if !bbox_contained_in_axes(bb_world, nb, ex, ey) {
                            continue;
                        }
                    }
                    let mut hole_area = 0.;
                    let start = all_overlay_inputs.len();
                    all_overlay_inputs.push((outer_world, None, None, None, ci.is_curved, ci.faces.clone()));
                    for mut hole_world in holes {
                        if let Some(ha) = split_ring_area(&hole_world, ci_eps_area) {
                            shape_net_area -= ha;
                            hole_area += ha;
                            restore_ring_origin(&mut hole_world, ci_ox, ci_oy);
                            all_overlay_inputs.push((hole_world, None, None, None, ci.is_curved, ci.faces.clone().of_hole()));
                        }
                    }
                    let inputs = start..all_overlay_inputs.len();
                    if compute_per_layer {
                        by_layer_inputs.entry(ci.layer.to_ascii_lowercase()).or_default()
                            .extend(inputs.clone());
                    }
                    if shape_net_area > ci_eps_area {
                        raw_loops.push(RawLoopWorld {
                            inputs,
                            origins: LoopOrigins {
                                contours: ci.rows.clone(),
                                basis: loop_measure::Basis::Split { holes: hole_area * inv_scale2 },
                                faces: ci.faces.clone(),
                                ..Default::default()
                            },
                            layer: ci.layer.clone(),
                            is_mixed: false,
                            source_layers: Vec::new(),
                            src: ci.src,
                            area_space: shape_net_area,
                            perim_space,
                            stitched_center: None,
                            bbox_world: bb_world,
                        });
                    }
                }
            } else {
                // Keep exact unquantized vertices, analytic area, analytic perimeter & analytic bbox (A08!).
                let bb_world = ci.exact_bbox.unwrap_or(local.bbox);
                if let (Some(nb), Some((ex, ey))) = (norm_bbox, cont_axes) {
                    if !bbox_contained_in_axes(bb_world, nb, ex, ey) {
                        continue;
                    }
                }
                let exact_space_area = ci.exact_area.map(|a| a * scale * scale);
                let area_space =
                    exact_space_area.unwrap_or_else(|| contour_signed_area(local.shifted).abs());
                let perim_space = ci
                    .exact_perim
                    .map(|p| p * scale)
                    .unwrap_or_else(|| polyline_perimeter(local.shifted, true));
                if ci.approximate() {
                    used_curve_approx = true;
                    *layer_totals.approximate
                        .entry(ci.layer.to_ascii_lowercase())
                        .or_insert(false) = true;
                }
                let start = all_overlay_inputs.len();
                if ci.faces.sampled {
                    let bound = Err("sampled_curve_without_segments");
                    bounds.insert(start, CurveEvidence { bound, spline_partition: None });
                }
                all_overlay_inputs.push((
                    ci.pts.into_owned(), exact_space_area, ci.arc,
                    ci.curve_segments.map(<[_]>::to_vec), ci.is_curved, ci.faces.clone(),
                ));
                if compute_per_layer {
                    by_layer_inputs.entry(ci.layer.to_ascii_lowercase()).or_default().push(start);
                }
                raw_loops.push(RawLoopWorld {
                    inputs: start..start + 1,
                    origins: LoopOrigins {
                        basis: loop_measure::Basis::Contour {
                            joined: ci.rows.len() > 1,
                            area: ci.exact_area.is_some() && !ci.faces.sampled,
                            length: ci.exact_perim.is_some() && !ci.faces.sampled,
                        },
                        faces: ci.faces.clone(),
                        contours: ci.rows,
                        ..Default::default()
                    },
                    layer: ci.layer,
                    is_mixed: false,
                    source_layers: Vec::new(),
                    src: ci.src,
                    stitched_center: None,
                    area_space,
                    perim_space,
                    bbox_world: bb_world,
                });
            }
        }

        let mut budget = spline_nodes::SamplingBudget::new();
        for cyc in stitched_world {
            if !overlay_budget
                .loop_work
                .check_contour_count(raw_loops.len() + 1, "stitched_contour_assembly")
                || !overlay_budget
                    .loop_work
                    .charge_work((cyc.pts.len() as u64).max(4), "stitched_contour_assembly")
            {
                break;
            }
            if let Some(bb_world) = scope.cycle_bounds(&cyc) {
                let pts_world = &cyc.pts;
                let origin = [bb_world[0], bb_world[1]];
                let (poly_a, perim_space, center) = ring_buffer.with_ring(pts_world, origin, |poly| {
                    use geo::{Area, Euclidean, Length};
                    let area = poly.unsigned_area();
                    let perimeter = cyc.exact_perim.unwrap_or_else(|| Euclidean.length(poly.exterior()));
                    let center = RingBuffer::center(poly, pts_world.len(), area, origin);
                    (area, perimeter, center)
                });
                let cyc_curved = cycle_is_curved(&cyc, poly_a);
                let area_space = cyc.exact_area.unwrap_or(poly_a);
                let start = all_overlay_inputs.len();
                if cyc_curved {
                    scope.record(&mut bounds, &mut budget, start, &cyc);
                }
                let pts_world = cyc.pts;
                let ly = cyc.layer;
                all_overlay_inputs.push((
                    pts_world, cyc.exact_area, None, cyc.curve_segments, cyc_curved, Default::default(),
                ));
                if compute_per_layer && cyc.reuse_for_layer && !cyc.is_mixed {
                    by_layer_inputs.entry(ly.to_ascii_lowercase()).or_default().push(start);
                }
                raw_loops.push(RawLoopWorld {
                    inputs: start..start + 1,
                    origins: LoopOrigins {
                        basis: loop_measure::Basis::Stitched {
                            area: cyc.exact_area.is_some(),
                            length: cyc.exact_perim.is_some(),
                            approximate: cyc.used_approx,
                        },
                        ..cyc.origins
                    },
                    layer: ly,
                    is_mixed: cyc.is_mixed,
                    source_layers: cyc.source_layers,
                    src: "stitched_segments",
                    stitched_center: Some(center),
                    area_space,
                    perim_space,
                    bbox_world: bb_world,
                });
            }
        }
        // Only the prefix belongs to the whole space. Independent layer reconstructions
        // may overlap it and must never contribute to the whole-space union or row IDs.
        if layers_only {
            // Keep the shared noding and exact contours, but do not compute or
            // cache a cross-layer union. A single layer still needs its own solve.
            completed_spaces.push(CompletedSpace {
                scale, deferred, all_overlay_inputs, by_layer_inputs, bounds, budget,
                raw_loops: Vec::new(), aliases: FxHashMap::default(), whole: None,
            });
            continue;
        }
        let whole_len = all_overlay_inputs.len();
        crate::cad_trace!("area.before_overlay",
            "work_used" => overlay_budget.loop_work.work_used(),
            "contours" => whole_len,
            "layers" => by_layer_inputs.len(),
            "deferred_layers" => deferred.is_some(),
            "row_points" => raw_loops.iter().map(|r| all_overlay_inputs[r.inputs.start].0.len()).sum::<usize>(),
            "shared_layer_points" => by_layer_inputs.values().flatten().filter(|&&i| i < whole_len)
                .map(|&i| all_overlay_inputs[i].0.len()).sum::<usize>(),
            "whole_curve_segments" => all_overlay_inputs[..whole_len].iter()
                .map(|c| c.3.as_ref().map_or(0, Vec::len)).sum::<usize>(),
        );
        #[cfg(any(test, feature = "test-probes"))]
        {
            let mut trace = area_trace::Space {
                space: space_name.clone(), factor: inv_scale2, inputs: whole_len,
                ..Default::default()
            };
            if layer_probe::review_option("boundaries") {
                let wanted = layer_probe::selected_inputs(&space_name);
                trace.boundaries.reserve(whole_len);
                for r in &raw_loops {
                    for i in r.inputs.clone() {
                        assert_eq!(i, trace.boundaries.len());
                        let pts = &all_overlay_inputs[i].0;
                        let boundary = area_trace::Boundary::capture(&r.origins, pts);
                        if let Some(key) = wanted.get(&i) {
                            assert_eq!(key, &boundary.key, "stale boundary selection");
                            trace.selected.insert(i, serde_json::json!({
                                "points":pts, "origins":r.origins, "key":key,
                            }));
                        }
                        trace.boundaries.push(boundary);
                    }
                }
                assert_eq!(trace.boundaries.len(), whole_len);
                assert_eq!(trace.selected.len(), wanted.len());
            }
            traces.push(trace);
        }
        let evidence = (!bounds.is_empty()).then_some(&bounds);
        let mut space_error = OverlayError::default();
        let mut aliases = FxHashMap::default();
        let (net_space, gross_space, shapes_cnt, incomplete, overlay_curved) =
            if overlay_budget.loop_work.is_exceeded() {
                (0.0, 0.0, 0, true, false)
            } else {
                partitioned_area_with_identity(
                    &all_overlay_inputs[..whole_len],
                    0..whole_len,
                    evidence,
                    &mut space_error,
                    &overlay_budget,
                    Some(&mut aliases),
                    #[cfg(any(test, feature = "test-probes"))]
                    traces.last_mut(),
                )
            };
        overlay_error.merge(space_error, inv_scale);
        crate::cad_trace!("area.after_overlay", "incomplete" => incomplete,
            "work_used" => overlay_budget.loop_work.work_used());
        trace_overlay_calls += 1;
        used_curve_approx |= overlay_curved;
        let world_net = net_space * inv_scale2;
        if world_net > 0.0 {
            total_net_area += world_net;
        }
        let world_gross = gross_space * inv_scale2;
        if world_gross > 0.0 {
            total_gross_area += world_gross;
        }
        overlay_shapes_count += shapes_cnt;

        if incomplete {
            any_incomplete = true;
            any_area_degraded = true;
            if overlay_budget.loop_work.is_cancelled()
                || cad_kernel::request_ctx::request_cancelled()
            {
                if !degraded_reasons.iter().any(|r| r == "cancelled") {
                    degraded_reasons.push("cancelled".into());
                }
            } else if let Some(lb_reason) = overlay_budget.loop_work.format_exceeded_reason() {
                if !degraded_reasons.contains(&lb_reason) {
                    degraded_reasons.push(lb_reason);
                }
            } else {
                degraded_reasons.push(if space_error.unresolved_containment {
                    "unresolved_curve_containment"
                } else {
                    "conic_overlay_point_budget"
                }.into());
            }
        }
        let space = CompletedSpace {
            scale, deferred, all_overlay_inputs, by_layer_inputs,
            bounds, budget, raw_loops, aliases, whole: Some((net_space, overlay_curved)),
        };
        if compute_per_layer {
            completed_spaces.push(space);
        } else {
            space.publish(&scope, &mut rows, &mut ring_buffer, _space_idx);
        }
    }

    // Finish every whole-space calculation before granting optional work the
    // unspent balance. No whole-space calculation ever charges the layer budget.
    let layer_budget = overlay_budget.for_layers();
    if overlay_budget.loop_work.is_cancelled() || cad_kernel::request_ctx::request_cancelled() {
        return CachedAllLoops::unavailable("cancelled".into());
    }
    for (_space_idx, mut space) in completed_spaces.into_iter().enumerate() {
        if !any_area_degraded && !overlay_budget.loop_work.is_exceeded() {
            if let Some((net_space, _)) = space.whole.filter(|_| {
                !scene.model_clips.is_empty() && scene.is_model_space
            }) {
                clip_area = Some(if clip_area.is_some() || space.scale != 1.0 {
                    Err("multiple_model_spaces")
                } else {
                    source::clip_area(
                        scene, &space.all_overlay_inputs,
                        space.raw_loops.iter().map(|r| (r.inputs.clone(), &r.origins)),
                        net_space, &layer_budget,
                    )
                });
            }
            layer_totals.collect(&mut space, &scope, &layer_budget);
        }
        if !layers_only {
            space.publish(&scope, &mut rows, &mut ring_buffer, _space_idx);
        }
    }

    if overlay_budget.loop_work.is_cancelled() || layer_budget.loop_work.is_cancelled()
        || cad_kernel::request_ctx::request_cancelled()
    {
        return CachedAllLoops::unavailable("cancelled".into());
    }

    rows.sort_by(|a, b| {
        b.area
            .total_cmp(&a.area)
            .then_with(|| a.bbox[0].total_cmp(&b.bbox[0]))
            .then_with(|| a.bbox[1].total_cmp(&b.bbox[1]))
    });
    for (i, row) in rows.iter_mut().enumerate() {
        row.id = i + 1;
    }

    let LayerTotals {
        mut by_layer_net_area, approximate: by_layer_used_approx, failures: incomplete_layers,
        trace_per_layer_restitch_layers, trace_per_layer_restitch_segs, overlay_calls,
    } = layer_totals;
    trace_overlay_calls += overlay_calls;
    let mut partial_reasons = Vec::new();
    let loop_budget_tripped = overlay_budget.loop_work.is_exceeded();
    if let Some(lb_reason) = overlay_budget.loop_work.format_exceeded_reason() {
        any_area_degraded = true;
        any_incomplete = true;
        overlay_error = OverlayError::default();
        overlay_shapes_count = 0;
        clip_area = Some(Err("loop_budget_exceeded"));
        degraded_reasons.retain(|r| !r.starts_with("loop_budget_exceeded("));
        degraded_reasons.push(lb_reason.clone());
        partial_reasons.push(lb_reason);
    }
    if overlay_budget.exhausted() {
        // A partial conic overlay cannot certify the total or its precision.
        any_area_degraded = true;
        any_incomplete = true;
        total_gross_area = 0.;
        overlay_error = OverlayError::default();
        overlay_shapes_count = 0;
        clip_area = Some(Err("conic_overlay_point_budget"));
        degraded_reasons.retain(|r| r != "conic_overlay_point_budget");
        degraded_reasons.push(format!("conic_overlay_point_budget(total_limit={})", overlay_budget.limit));
    }
    // Mathematical semantics for degraded areas:
    // - Gross area is monotone non-negative additive, so observed gross area IS a valid lower bound.
    // - Net area uses Even-Odd subtraction (outer - holes). Missing a damaged spline or budgeted
    //   inner loop can OVERESTIMATE net area, so observed partial net area is NEVER a valid lower
    //   bound (`total_net_area_lower_bound = None`), and per-layer net areas are cleared so JSON
    //   and CSV exports never surface misleading partial areas as verified layer quantities.
    if gap_snapped_count > 0 {
        used_curve_approx = true;
    }
    let mut by_layer_certainty: HashMap<String, AreaCertainty> = HashMap::new();
    let (out_net, out_gross, out_net_lb, out_gross_lb, area_certainty) = if any_area_degraded {
        by_layer_net_area.clear();
        let certainty = if rows.is_empty() && !(loop_budget_tripped && !scene.entities.is_empty()) {
            AreaCertainty::Unavailable
        } else {
            AreaCertainty::Partial
        };
        for ly_key in by_layer_used_approx.into_keys() {
            by_layer_certainty.insert(ly_key, certainty);
        }
        (None, None, None, Some(total_gross_area), certainty)
    } else {
        for (ly_key, approx) in by_layer_used_approx {
            by_layer_certainty.insert(
                ly_key,
                if approx {
                    AreaCertainty::Approximate
                } else {
                    AreaCertainty::Exact
                },
            );
        }
        let certainty = if used_curve_approx {
            AreaCertainty::Approximate
        } else {
            AreaCertainty::Exact
        };
        if layers_only {
            (None, None, None, None, AreaCertainty::Unavailable)
        } else {
            (Some(total_net_area), Some(total_gross_area), None, None, certainty)
        }
    };
    if !incomplete_layers.is_empty() && !any_area_degraded {
        let mut counts = std::collections::BTreeMap::new();
        for (layer, reason) in incomplete_layers {
            *counts.entry(reason).or_insert(0usize) += 1;
            by_layer_net_area.remove(&layer);
            by_layer_certainty.insert(layer, AreaCertainty::Unavailable);
        }
        for (reason, count) in counts {
            degraded_reasons.push(format!("{reason}({count})"));
        }
    }
    if total_zero_area_hatches > 0 {
        degraded_reasons.push(format!("hatch_area_zero_or_invalid({total_zero_area_hatches})"));
    }
    degraded_reasons.extend_from_slice(&scene.projection_errors);
    let degraded = !degraded_reasons.is_empty();

    let mut excluded_nonplot_layers: Vec<ExcludedNonplotLayer> = excluded_nonplot_map
        .into_values()
        .map(|(layer, entities, length)| ExcludedNonplotLayer {
            layer,
            entities,
            length: cad_kernel::round_sig12(length),
        })
        .collect();
    excluded_nonplot_layers.sort_by(|a, b| a.layer.cmp(&b.layer));

    crate::cad_trace!(
        "area.loops_summary",
        "layers_only" => layers_only,
        "work_used" => layer_budget.loop_work.work_used(),
        "compute_per_layer" => compute_per_layer,
        "open_segs" => open_segments_processed,
        "restitch_layers" => trace_per_layer_restitch_layers,
        "restitch_segs" => trace_per_layer_restitch_segs,
        "overlay_calls" => trace_overlay_calls,
        "rows" => rows.len(),
        "degraded" => degraded
    );

    let work = if !loop_budget_tripped
        && (overlay_budget.loop_work.is_active() || layer_budget.loop_work.is_exceeded())
    {
        &layer_budget.loop_work
    } else {
        &overlay_budget.loop_work
    };
    let loop_work_used = (work.is_active() || work.is_exceeded()).then(|| work.work_used());
    let loop_work_limit = if layer_budget.loop_work.is_exceeded() {
        layer_budget.loop_work.work_limit()
    } else {
        overlay_budget.loop_work.work_limit()
    };
    let loop_elapsed_ms = work.virtual_elapsed_ms();

    LoopOverlaySummary {
        overlay_error,
        clip_area,
        #[cfg(any(test, feature = "test-probes"))]
        traces,
        rows,
        total_net_area: out_net,
        total_gross_area: out_gross,
        total_net_area_lower_bound: out_net_lb,
        total_gross_area_lower_bound: out_gross_lb,
        area_certainty,
        hatch_area: total_hatch_area,
        total_net_area_m2: out_net.and_then(|net| m2_factor.map(|f| net * f)),
        overlay_shapes_count,
        open_segments_processed,
        stitched_open_cycles,
        by_layer_net_area,
        by_layer_certainty,
        loops_incomplete: any_incomplete,
        degraded,
        degraded_reasons,
        partial_reasons,
        loop_work_used,
        loop_work_limit,
        loop_elapsed_ms,
        excluded_nonplot_layers,
        gap_tol_applied,
        gap_snapped_count,
    }
}

/// Extract closed loops from an already-built `NormalizedScene` (default excludes non-plotting layers).
pub fn extract_closed_loops_in_scene(
    scene: &NormalizedScene,
    layers: &[String],
    bbox: Option<[f64; 4]>,
    min_area: f64,
    include_vertices: bool,
    limit: usize,
) -> ClosedLoopsResult {
    extract_closed_loops_in_scene_with_gap_tol(
        scene,
        layers,
        bbox,
        min_area,
        include_vertices,
        limit,
        false,
        None,
    )
}

/// Extract closed loops from an already-built `NormalizedScene` with explicit `include_nonplot_layers`.
pub fn extract_closed_loops_in_scene_opts(
    scene: &NormalizedScene,
    layers: &[String],
    bbox: Option<[f64; 4]>,
    min_area: f64,
    include_vertices: bool,
    limit: usize,
    include_nonplot_layers: bool,
) -> ClosedLoopsResult {
    extract_closed_loops_in_scene_with_gap_tol(
        scene,
        layers,
        bbox,
        min_area,
        include_vertices,
        limit,
        include_nonplot_layers,
        None,
    )
}

/// Extract closed loops from an already-built `NormalizedScene` with `include_nonplot_layers` and `gap_tol`.
#[allow(clippy::too_many_arguments)]
pub fn extract_closed_loops_in_scene_with_gap_tol(
    scene: &NormalizedScene,
    layers: &[String],
    bbox: Option<[f64; 4]>,
    min_area: f64,
    include_vertices: bool,
    limit: usize,
    include_nonplot_layers: bool,
    gap_tol_opt: Option<f64>,
) -> ClosedLoopsResult {
    extract_closed_loops_in_scene_with_all_opts(
        scene,
        layers,
        bbox,
        min_area,
        include_vertices,
        limit,
        include_nonplot_layers,
        gap_tol_opt,
        false,
    )
}

/// Extract closed loops from an already-built `NormalizedScene` with full options including `include_occluded`.
#[allow(clippy::too_many_arguments)]
pub fn extract_closed_loops_in_scene_with_all_opts(
    scene: &NormalizedScene,
    layers: &[String],
    bbox: Option<[f64; 4]>,
    min_area: f64,
    include_vertices: bool,
    limit: usize,
    include_nonplot_layers: bool,
    gap_tol_opt: Option<f64>,
    include_occluded: bool,
) -> ClosedLoopsResult {
    scaled_closed_loops(scene, layers, bbox, min_area, include_vertices, limit,
        include_nonplot_layers, gap_tol_opt, include_occluded, None, None)
}

// Keep cached vertices and filter thresholds in drawing space. Apply the
// caller's scale to each reported measurement once, before final rounding.
#[allow(clippy::too_many_arguments)]
pub(super) fn scaled_closed_loops(
    scene: &NormalizedScene,
    layers: &[String],
    bbox: Option<[f64; 4]>,
    min_area: f64,
    include_vertices: bool,
    limit: usize,
    include_nonplot_layers: bool,
    gap_tol_opt: Option<f64>,
    include_occluded: bool,
    explicit_to_m: Option<f64>,
    scale_arg: Option<f64>,
) -> ClosedLoopsResult {
    let eff_gap = gap_tol_opt.filter(|g| g.is_finite() && *g >= 0.0);
    let cached = measure_geometry(
        scene, layers, bbox, eff_gap, include_nonplot_layers, include_occluded, false,
    );

    let norm_bbox = bbox.map(normalize_bbox);
    let cont_axes = norm_bbox.map(bbox_axis_eps);
    let length_scale = scale_arg.unwrap_or(1.);
    let area_scale = length_scale * length_scale;
    let scaled_area = |a: f64| cad_kernel::round_sig12(a * area_scale);
    let net_raw = cached.total_net_area.map(|a| a * area_scale);
    let total_net_area_out = net_raw.map(cad_kernel::round_sig12);
    let total_gross_area_out = cached.total_gross_area.map(scaled_area);
    let total_net_area_lb_out = cached.total_net_area_lower_bound.map(scaled_area);
    let total_gross_area_lb_out = cached.total_gross_area_lower_bound.map(scaled_area);
    let hatch_area_out = scaled_area(cached.hatch_area);

    let raw_unit_mismatch = crate::detect_unit_mismatch_from_texts(
        scene.units.insunits_code,
        scene.unit_note_texts(include_occluded),
    );
    let AreaCalibration {
        resolved_to_m, calibrated_scale, scale_source, area_m2_unavailable_reason,
        total_net_area_m2, header_insunits_area_m2, total_net_area_m2_declared,
        area_m2_confidence, scale_zones, unit_mismatch_warning,
    } = cached.calibrate_area(scene, AreaScaleOptions {
        bbox: norm_bbox, include_occluded, explicit_to_m, scale_arg,
        unit_mismatch: raw_unit_mismatch,
    });
    // Guarantee by construction: every loop's `area_m2` uses the EXACT SAME `resolved_to_m`
    // as `total_net_area_m2` (so `loops[].area_m2` and `total_net_area_m2` can NEVER contradict).
    let mut total = 0;
    let capacity = if norm_bbox.is_some() || min_area > 0.0 {
        0
    } else if limit == 0 {
        cached.rows.len()
    } else {
        limit.min(cached.rows.len())
    };
    let mut loops = Vec::with_capacity(capacity);
    let mut clustered_loop_count = 0;
    let mut touching_holes = 0usize;
    for row in &cached.rows {
        if row.area < min_area {
            continue;
        }
        if let (Some(nb), Some((ex, ey))) = (norm_bbox, cont_axes) {
            if !bbox_contained_in_axes(row.bbox, nb, ex, ey) {
                continue;
            }
        }
        total += 1;
        clustered_loop_count += usize::from(row.origins.cluster.is_some());
        touching_holes += usize::from(row.origins.touching_hole.is_some());
        if limit != 0 && total > limit {
            continue;
        }
        loops.push(ClosedLoopRow {
            measurement: Some(row.measure_row(scene, length_scale)),
            id: row.id,
            origins: Arc::clone(&row.origins),
            endpoint_cluster: row.origins.cluster_detail(scene),
            touching_hole_candidate: row.origins.hole_detail(scene),
            layer: row.layer.clone(),
            layer_kind: row.layer_kind.clone(),
            source_layers: row.source_layers.clone(),
            area_m2: resolved_to_m.map(|m| cad_kernel::round_sig12(row.area * area_scale * m * m)),
            area: scaled_area(row.area),
            perimeter: cad_kernel::round_sig12(row.perimeter * length_scale),
            centroid: row.centroid,
            bbox: row.bbox,
            vertices: if include_vertices { row.vertices.clone() } else { Vec::new() },
            contained_texts: row.contained_texts.clone(),
            source: row.source.clone(),
        });
    }
    let returned = loops.len();
    ClosedLoopsResult {
        ok: true,
        active_layout: scene.active_layout.clone(),
        layout_selection_reason: String::new(),
        active_layout_per_tilemode: None,
        units: scene.units.clone(),
        units_source: scene.units.units_source.clone(),
        total,
        returned,
        truncated: returned < total,
        loops_incomplete: cached.loops_incomplete,
        degraded: cached.degraded,
        degraded_reasons: cached.degraded_reasons.clone(),
        area_certainty: cached.area_certainty,
        net_area_error: NetAreaError::new(net_raw, total_net_area_out, cached.area_certainty)
            .with_union(cached.overlay_error, length_scale),
        total_net_area: total_net_area_out,
        total_gross_area: total_gross_area_out,
        total_net_area_lower_bound: total_net_area_lb_out,
        total_gross_area_lower_bound: total_gross_area_lb_out,
        total_area_scope: (min_area > 0.0).then(|| "unfiltered_geometry".to_owned()),
        hatch_area: hatch_area_out,
        total_net_area_m2,
        header_insunits_area_m2,
        area_m2_confidence,
        meters_per_scaled_unit: resolved_to_m,
        scale_zones,
        total_net_area_m2_declared,
        calibrated_scale,
        measure_scale: scale_arg,
        scale_source,
        area_m2_unavailable_reason,
        loops,
        clustered_loop_count,
        touching_hole_candidate_count: std::num::NonZeroUsize::new(touching_holes),
        excluded_nonplot_layers: cached.excluded_nonplot_layers.clone(),
        unit_mismatch_warning,
        paper: None,
        viewports: None,
        model_visible_union: None,
        gap_tol_applied: cached.gap_tol_applied,
        gap_snapped_count: cached.gap_tol_applied.map(|_| cached.gap_snapped_count),
        partial_reasons: cached.partial_reasons.clone(),
        loop_work_used: cached.loop_work_used,
        loop_work_limit: cached.loop_work_limit,
        loop_elapsed_ms: cached.loop_elapsed_ms,
    }
}

#[cfg(test)]
mod convex_fast_path_tests {
    use super::is_simple_convex_ring;

    #[test]
    fn accepts_simple_convex_polygons() {
        assert!(is_simple_convex_ring(&[[0.0, 0.0], [10.0, 0.0], [10.0, 5.0], [0.0, 5.0]]));
        assert!(is_simple_convex_ring(&[[0.0, 0.0], [10.0, 0.0], [10.0, 5.0], [0.0, 5.0], [0.0, 0.0]]));
        assert!(is_simple_convex_ring(&[[0.0, 0.0], [5.0, 0.0], [10.0, 0.0], [5.0, 5.0]])); // collinear edge
        assert!(is_simple_convex_ring(&[[0.0, 0.0], [1.0, 2.0], [0.0, 4.0], [-1.0, 2.0]])); // diamond
        assert!(is_simple_convex_ring(&[[0.0, 0.0], [0.0, 5.0], [5.0, 0.0]])); // clockwise triangle
    }

    #[test]
    fn rejects_concave_star_double_wrapped_and_degenerate() {
        // Concave L-shape
        assert!(!is_simple_convex_ring(&[
            [0.0, 0.0], [4.0, 0.0], [4.0, 2.0], [2.0, 2.0], [2.0, 4.0], [0.0, 4.0]
        ]));
        // Pentagram (constant turn sign, winding == 2!)
        let star: Vec<[f64; 2]> = (0..5)
            .map(|i| {
                let a = (i * 2) as f64 * std::f64::consts::TAU / 5.0;
                [a.cos(), a.sin()]
            })
            .collect();
        assert!(!is_simple_convex_ring(&star));
        // Double-wrapped square
        assert!(!is_simple_convex_ring(&[
            [0.0, 0.0], [2.0, 0.0], [2.0, 2.0], [0.0, 2.0],
            [0.0, 0.0], [2.0, 0.0], [2.0, 2.0], [0.0, 2.0],
        ]));
        // Collinear backtrack
        assert!(!is_simple_convex_ring(&[[0.0, 0.0], [4.0, 0.0], [2.0, 0.0], [0.0, 4.0]]));
        // Bow tie and asymmetric figure eight: |signed area| nets their lobes (0 and 32) while
        // the even-odd fill paints 50 and 64, so the shortcut must leave them to the overlay,
        // the same split the canonical metrics make (#1156).
        assert!(!is_simple_convex_ring(&[[0.0, 0.0], [10.0, 10.0], [10.0, 0.0], [0.0, 10.0]]));
        assert!(!is_simple_convex_ring(&[[0.0, 0.0], [16.0, 16.0], [8.0, 0.0], [0.0, 8.0]]));
        // Non-finite
        assert!(!is_simple_convex_ring(&[[0.0, 0.0], [f64::NAN, 0.0], [0.0, 1.0]]));
        // Tiny concave dent at large coordinates where naive f64 cross products lose precision
        let base = 1.0e8_f64;
        assert!(!is_simple_convex_ring(&[
            [base, base],
            [base + 100.0, base + 100.0 - 1.0e-7],
            [base + 200.0, base + 200.0],
            [base + 200.0, base],
        ]));
    }
}
