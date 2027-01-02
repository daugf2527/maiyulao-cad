//! Exact PDF clipping regions (ISO 32000-2 §8.5.4, operators `W` / `W*`).
//!
//! The current clipping path is the intersection of every clipping path in the graphics-state
//! stack, each one interpreted with its own winding rule (`W` = nonzero, `W*` = even-odd).
//! A region therefore carries the exact planar area (`shape`) whenever any clip on the stack is
//! not an axis-aligned rectangle; the bounding `bbox` is only a conservative coarse filter.
//! Strokes are split at every crossing with the exact boundary so holes and the gaps between
//! disjoint windows are never bridged, and fills are intersected with the area under their own
//! fill rule. Work beyond the vertex / test budgets falls back to the bounding box and is
//! counted by the caller as an approximate clip (issue #896).

use std::sync::Arc;

use geo::algorithm::bool_ops::{FillRule, OpType};
use geo::kernels::{Kernel, Orientation, RobustKernel};
use geo::{Area, BooleanOps, BoundingRect, Coord, Intersects, LineString, MultiPolygon, Point, Polygon};
use hayro_interpret::kurbo::{self, BezPath, PathEl, Rect};

/// Clip boundaries with more vertices than this keep the bounding box only and are reported.
pub(crate) const MAX_EXACT_CLIP_VERTICES: usize = 65_536;
/// Upper bound of stroke-segment x clip-edge tests for one stroked subpath.
pub(crate) const MAX_STROKE_CLIP_TESTS: usize = 4_000_000;
/// Relative tolerance (of the ring's bounding-box diagonal) for an axis-aligned rectangle corner.
const AXIS_RECT_REL_TOL: f64 = 1e-12;
/// Visible stroke pieces shorter than this (paper mm) are numerical slivers at boundary vertices.
const MIN_STROKE_PIECE_MM: f64 = 1e-6;

/// Winding rule of one clipping path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClipRule {
    NonZero,
    EvenOdd,
}

impl From<hayro_interpret::FillRule> for ClipRule {
    fn from(rule: hayro_interpret::FillRule) -> Self {
        match rule {
            hayro_interpret::FillRule::NonZero => Self::NonZero,
            hayro_interpret::FillRule::EvenOdd => Self::EvenOdd,
        }
    }
}

impl ClipRule {
    const fn geo(self) -> FillRule {
        match self {
            Self::NonZero => FillRule::NonZero,
            Self::EvenOdd => FillRule::EvenOdd,
        }
    }
}

/// How an axis-aligned box relates to a clip region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RectRelation {
    Outside,
    Inside,
    Crossing,
}

/// Result of clipping one stroked polyline against the exact region.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum StrokeCut {
    /// The whole polyline is visible; callers keep their native (curve-fitted) output.
    Unchanged,
    /// The visible pieces in source order and direction (possibly none).
    Pieces(Vec<Vec<[f64; 2]>>),
    /// The exact test exceeds [`MAX_STROKE_CLIP_TESTS`]; callers fall back to the bounding box.
    OverBudget,
}

/// The current clipping region of one graphics state.
#[derive(Debug, Clone)]
pub(crate) struct ClipRegion {
    bbox: Rect,
    shape: Option<Arc<MultiPolygon<f64>>>,
}

impl ClipRegion {
    pub(crate) fn from_rect(bbox: Rect) -> Self {
        Self { bbox, shape: None }
    }

    /// Conservative axis-aligned bounds; exact when [`Self::exact`] is `None`.
    pub(crate) fn bbox(&self) -> Rect {
        self.bbox
    }

    /// `Some(self)` when the region is not a plain rectangle and needs exact clipping.
    pub(crate) fn exact(&self) -> Option<&Self> {
        self.shape.as_ref().map(|_| self)
    }

    pub(crate) fn intersect_rect(&self, rect: Rect) -> Self {
        let bbox = self.bbox.intersect(rect);
        match self.shape.as_deref() {
            None => Self::from_rect(bbox),
            Some(shape) => Self::from_shape(shape.intersection(&rect_polygon(rect)), bbox),
        }
    }

    /// Intersect with one clipping path given as flattened, implicitly closed rings.
    /// Returns the new region and whether it is exact (`false` = bounding-box fallback).
    pub(crate) fn intersect_path(&self, rings: &[Vec<[f64; 2]>], rule: ClipRule) -> (Self, bool) {
        let rings: Vec<&Vec<[f64; 2]>> = rings.iter().filter(|r| r.len() >= 3).collect();
        let Some(path_bb) = rings_bbox(&rings) else {
            return (Self::from_rect(empty_rect(self.bbox)), true);
        };
        if self.bbox.is_zero_area() {
            return (self.clone(), true);
        }
        if let [ring] = rings.as_slice() {
            if let Some(rect) = axis_aligned_rect(ring) {
                return (self.intersect_rect(rect), true);
            }
        }
        let parent_vertices = self.shape.as_deref().map_or(4, shape_vertex_count);
        let vertices = rings.iter().map(|r| r.len()).sum::<usize>() + parent_vertices;
        if vertices > MAX_EXACT_CLIP_VERTICES {
            let bbox = self.bbox.intersect(path_bb);
            return (Self { bbox, shape: self.shape.clone() }, false);
        }
        let raw = MultiPolygon::new(rings.iter().map(|r| ring_polygon(r)).collect());
        let area = raw.boolean_op_with_fill_rule(&MultiPolygon::new(Vec::new()), OpType::Union, rule.geo());
        let base = match self.shape.as_deref() {
            Some(shape) => shape.intersection(&area),
            None => area.intersection(&rect_polygon(self.bbox)),
        };
        (Self::from_shape(base, self.bbox.intersect(path_bb)), true)
    }

    fn from_shape(shape: MultiPolygon<f64>, limit: Rect) -> Self {
        match shape.bounding_rect() {
            Some(b) => Self {
                bbox: Rect::new(b.min().x, b.min().y, b.max().x, b.max().y).intersect(limit),
                shape: Some(Arc::new(shape)),
            },
            None => Self::from_rect(empty_rect(limit)),
        }
    }

    /// Boundary-inclusive point test.
    pub(crate) fn contains_point(&self, p: [f64; 2]) -> bool {
        let in_box = p[0] >= self.bbox.x0 && p[0] <= self.bbox.x1 && p[1] >= self.bbox.y0 && p[1] <= self.bbox.y1;
        in_box && self.shape.as_deref().is_none_or(|s| shape_contains(s, p))
    }

    /// `Crossing` only when a boundary edge really meets the box (boundary inclusive); a box that
    /// merely lies inside an oblique edge's bounding box is `Inside` or `Outside` (#1720).
    pub(crate) fn rect_relation(&self, r: Rect) -> RectRelation {
        if !self.bbox.overlaps(r) {
            return RectRelation::Outside;
        }
        let Some(shape) = self.shape.as_deref() else {
            return if self.bbox.contains_rect(r) { RectRelation::Inside } else { RectRelation::Crossing };
        };
        let probe = geo::Rect::new(coord([r.x0, r.y0]), coord([r.x1, r.y1]));
        let crosses = shape_edges(shape).iter().any(|&(a, b)| {
            a[0].min(b[0]) <= r.x1
                && a[0].max(b[0]) >= r.x0
                && a[1].min(b[1]) <= r.y1
                && a[1].max(b[1]) >= r.y0
                && geo::Line::new(coord(a), coord(b)).intersects(&probe)
        });
        if crosses {
            RectRelation::Crossing
        } else if shape_contains(shape, [0.5 * (r.x0 + r.x1), 0.5 * (r.y0 + r.y1)]) {
            RectRelation::Inside
        } else {
            RectRelation::Outside
        }
    }

    /// Whether any part of a simple closed ring (e.g. a rotated glyph box) is visible, boundary
    /// inclusive. Tests the ring itself rather than its bounding box, so a glyph beside an
    /// oblique clip edge is not kept just because its box reaches across that edge (#1720).
    pub(crate) fn ring_visible(&self, ring: &[[f64; 2]]) -> bool {
        let Some(bb) = points_bbox(ring) else {
            return false;
        };
        match self.rect_relation(bb) {
            RectRelation::Outside => false,
            RectRelation::Inside => true,
            RectRelation::Crossing => self
                .shape
                .as_deref()
                .is_none_or(|s| ring.len() < 3 || s.intersects(&ring_polygon(ring))),
        }
    }

    /// Area of a simple closed ring (e.g. a placed image rectangle) inside the exact region.
    /// `None` when the region is a plain rectangle (callers keep their rectangle clip) or the
    /// exact intersection exceeds [`MAX_EXACT_CLIP_VERTICES`] (callers fall back and report).
    pub(crate) fn ring_visible_area(&self, ring: &[[f64; 2]]) -> Option<f64> {
        let shape = self.shape.as_deref()?;
        let Some(bb) = points_bbox(ring).filter(|_| ring.len() >= 3) else {
            return Some(0.0);
        };
        if self.rect_relation(bb) == RectRelation::Outside {
            return Some(0.0);
        }
        if ring.len() + shape_vertex_count(shape) > MAX_EXACT_CLIP_VERTICES {
            return None;
        }
        Some(shape.intersection(&ring_polygon(ring)).unsigned_area())
    }

    /// Split a stroked polyline at every crossing with the exact boundary and keep the visible
    /// pieces (boundary inclusive). `closed` merges the piece that wraps around the start vertex.
    pub(crate) fn clip_polyline(&self, pts: &[[f64; 2]], closed: bool) -> StrokeCut {
        let Some(shape) = self.shape.as_deref() else {
            return StrokeCut::Unchanged;
        };
        let edges = shape_edges(shape);
        if pts.len().saturating_sub(1).saturating_mul(edges.len()) > MAX_STROKE_CLIP_TESTS {
            return StrokeCut::OverBudget;
        }
        let mut pieces = PieceBuilder::default();
        for w in pts.windows(2) {
            let (a, b) = (w[0], w[1]);
            let ts = split_params(a, b, &edges);
            for iv in ts.windows(2) {
                if iv[1] <= iv[0] {
                    continue;
                }
                let mid = lerp(a, b, 0.5 * (iv[0] + iv[1]));
                if shape_contains(shape, mid) {
                    pieces.keep(lerp(a, b, iv[0]), lerp(a, b, iv[1]));
                } else {
                    pieces.cut();
                }
            }
        }
        pieces.finish(closed, pts)
    }

    /// Intersect fill loops (already clipped to the bbox) with the exact area under the fill's
    /// own rule. Returns the visible loops and whether the result is exact.
    pub(crate) fn clip_fill_loops(&self, loops: Vec<Vec<[f64; 2]>>, rule: ClipRule) -> (Vec<Vec<[f64; 2]>>, bool) {
        let Some(shape) = self.shape.as_deref() else {
            return (loops, true);
        };
        let refs: Vec<&Vec<[f64; 2]>> = loops.iter().filter(|r| r.len() >= 3).collect();
        let Some(bb) = rings_bbox(&refs) else {
            return (Vec::new(), true);
        };
        match self.rect_relation(bb) {
            RectRelation::Outside => return (Vec::new(), true),
            RectRelation::Inside => return (loops, true),
            RectRelation::Crossing => {}
        }
        let vertices = refs.iter().map(|r| r.len()).sum::<usize>() + shape_vertex_count(shape);
        if vertices > MAX_EXACT_CLIP_VERTICES {
            return (loops, false);
        }
        let raw = MultiPolygon::new(refs.iter().map(|r| ring_polygon(r)).collect());
        let area = raw.boolean_op_with_fill_rule(&MultiPolygon::new(Vec::new()), OpType::Union, rule.geo());
        (shape_rings(&area.intersection(shape)), true)
    }
}

/// For a thin closed contour, area / diagonal tracks its thickness even at
/// an angle. A chord error of this size on both long sides leaves margin
/// within a 0.1% area target. This is a refinement of the paper tolerance,
/// never a relaxation. Bound the extra subdivision work on near-zero areas.
pub(crate) fn fill_flatten_tol(ring: &[PathEl], paper_tol: f64) -> f64 {
    use kurbo::{Affine, ParamCurveArea, Shape};

    const AREA_FRACTION: f64 = 0.00025;
    // Flattening segment counts scale roughly as the inverse square root of tolerance.
    const MAX_REFINEMENT: f64 = 64. * 64.;
    let Some(PathEl::MoveTo(origin)) = ring.first() else {
        return paper_tol;
    };
    if !ring.iter().any(|el| matches!(el, PathEl::QuadTo(..) | PathEl::CurveTo(..))) {
        return paper_tol;
    }
    // Translating to the first point also makes the implicit closing edge
    // contribute zero, including for a single open cubic painted with f or W.
    let local = Affine::translate(-origin.to_vec2());
    let area = kurbo::segments(ring.iter().copied())
        .map(|seg| (local * seg).signed_area())
        .sum::<f64>()
        .abs();
    let bb = ring.bounding_box();
    let thickness = area / bb.width().hypot(bb.height());
    if thickness.is_finite() && thickness > 0. {
        (thickness * AREA_FRACTION).max(paper_tol / MAX_REFINEMENT).min(paper_tol)
    } else {
        paper_tol
    }
}

/// Flatten a device-space clipping path into implicitly closed rings (ISO 32000-2 §8.5.3.1:
/// every subpath of a filled or clipping path is closed).
pub(crate) fn flatten_clip_rings(path: &BezPath, tol: f64) -> Vec<Vec<[f64; 2]>> {
    let mut rings: Vec<Vec<[f64; 2]>> = Vec::new();
    let mut cur: Vec<[f64; 2]> = Vec::new();
    let mut collect = |el: PathEl| match el {
        PathEl::MoveTo(p) => {
            if !cur.is_empty() {
                rings.push(std::mem::take(&mut cur));
            }
            cur.push([p.x, p.y]);
        }
        PathEl::LineTo(p) => {
            if cur.last() != Some(&[p.x, p.y]) {
                cur.push([p.x, p.y]);
            }
        }
        PathEl::ClosePath => {
            if !cur.is_empty() {
                rings.push(std::mem::take(&mut cur));
            }
        }
        _ => {}
    };
    // Holes and disjoint windows have independent widths and winding.
    for ring in path.elements().chunk_by(|_, next| !matches!(next, PathEl::MoveTo(_))) {
        kurbo::flatten(ring.iter().copied(), fill_flatten_tol(ring, tol), &mut collect);
    }
    if !cur.is_empty() {
        rings.push(cur);
    }
    for ring in &mut rings {
        if ring.len() > 1 && ring.first() == ring.last() {
            ring.pop();
        }
    }
    rings.retain(|r| r.len() >= 3 && r.iter().all(|p| p[0].is_finite() && p[1].is_finite()));
    rings
}

#[derive(Default)]
struct PieceBuilder {
    pieces: Vec<Vec<[f64; 2]>>,
    cur: Vec<[f64; 2]>,
    cut_any: bool,
}

impl PieceBuilder {
    fn keep(&mut self, p0: [f64; 2], p1: [f64; 2]) {
        if self.cur.last() != Some(&p0) {
            self.flush();
            self.cur.push(p0);
        }
        self.cur.push(p1);
    }

    fn cut(&mut self) {
        self.cut_any = true;
        self.flush();
    }

    fn flush(&mut self) {
        let cur = std::mem::take(&mut self.cur);
        if cur.len() >= 2 {
            self.pieces.push(cur);
        }
    }

    fn finish(mut self, closed: bool, src: &[[f64; 2]]) -> StrokeCut {
        self.flush();
        if !self.cut_any {
            return StrokeCut::Unchanged;
        }
        let mut pieces = self.pieces;
        let wraps = closed
            && pieces.len() > 1
            && pieces.first().and_then(|p| p.first()) == src.first()
            && pieces.last().and_then(|p| p.last()) == src.last();
        if wraps {
            let head = pieces.remove(0);
            if let Some(tail) = pieces.last_mut() {
                tail.extend(head.into_iter().skip(1));
            }
        }
        pieces.retain(|p| polyline_len(p) > MIN_STROKE_PIECE_MM);
        StrokeCut::Pieces(pieces)
    }
}

fn polyline_len(pts: &[[f64; 2]]) -> f64 {
    pts.windows(2).map(|w| (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1])).sum()
}

fn lerp(a: [f64; 2], b: [f64; 2], t: f64) -> [f64; 2] {
    if t <= 0.0 {
        a
    } else if t >= 1.0 {
        b
    } else {
        [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
    }
}

fn coord(p: [f64; 2]) -> Coord<f64> {
    Coord { x: p[0], y: p[1] }
}

/// Parameters along `a -> b` (including 0 and 1) where the segment meets a boundary edge,
/// using exact orientation predicates so collinear overlaps contribute their endpoints.
fn split_params(a: [f64; 2], b: [f64; 2], edges: &[([f64; 2], [f64; 2])]) -> Vec<f64> {
    let d = [b[0] - a[0], b[1] - a[1]];
    let len2 = d[0] * d[0] + d[1] * d[1];
    let mut ts = vec![0.0, 1.0];
    if len2 <= 0.0 || !len2.is_finite() {
        return ts;
    }
    let project = |p: [f64; 2]| ((p[0] - a[0]) * d[0] + (p[1] - a[1]) * d[1]) / len2;
    let (sx0, sx1, sy0, sy1) = (a[0].min(b[0]), a[0].max(b[0]), a[1].min(b[1]), a[1].max(b[1]));
    for &(c, e) in edges {
        if c[0].max(e[0]) < sx0 || c[0].min(e[0]) > sx1 || c[1].max(e[1]) < sy0 || c[1].min(e[1]) > sy1 {
            continue;
        }
        let o1 = RobustKernel::orient2d(coord(a), coord(b), coord(c));
        let o2 = RobustKernel::orient2d(coord(a), coord(b), coord(e));
        if o1 == Orientation::Collinear || o2 == Orientation::Collinear {
            if o1 == Orientation::Collinear {
                ts.push(project(c));
            }
            if o2 == Orientation::Collinear {
                ts.push(project(e));
            }
            continue;
        }
        if o1 == o2 {
            continue;
        }
        let o3 = RobustKernel::orient2d(coord(c), coord(e), coord(a));
        let o4 = RobustKernel::orient2d(coord(c), coord(e), coord(b));
        if o3 == o4 && o3 != Orientation::Collinear {
            continue;
        }
        let f = [e[0] - c[0], e[1] - c[1]];
        let denom = d[0] * f[1] - d[1] * f[0];
        if denom != 0.0 {
            ts.push(((c[0] - a[0]) * f[1] - (c[1] - a[1]) * f[0]) / denom);
        }
    }
    ts.retain(|t| t.is_finite() && (0.0..=1.0).contains(t));
    ts.sort_by(f64::total_cmp);
    ts.dedup();
    ts
}

fn shape_contains(shape: &MultiPolygon<f64>, p: [f64; 2]) -> bool {
    let pt = Point::new(p[0], p[1]);
    shape.0.iter().any(|poly| poly.intersects(&pt))
}

fn shape_edges(shape: &MultiPolygon<f64>) -> Vec<([f64; 2], [f64; 2])> {
    let mut edges = Vec::new();
    for poly in &shape.0 {
        for ring in std::iter::once(poly.exterior()).chain(poly.interiors()) {
            for line in ring.lines() {
                edges.push(([line.start.x, line.start.y], [line.end.x, line.end.y]));
            }
        }
    }
    edges
}

fn shape_vertex_count(shape: &MultiPolygon<f64>) -> usize {
    shape.0.iter().map(|p| p.exterior().0.len() + p.interiors().iter().map(|r| r.0.len()).sum::<usize>()).sum()
}

/// Rings of a valid multipolygon (exteriors and holes) without the repeated closing vertex,
/// in the loop convention of `RawGeom::SolidHatch`.
fn shape_rings(shape: &MultiPolygon<f64>) -> Vec<Vec<[f64; 2]>> {
    let mut out = Vec::new();
    for poly in &shape.0 {
        for ring in std::iter::once(poly.exterior()).chain(poly.interiors()) {
            let mut pts: Vec<[f64; 2]> = ring.coords().map(|c| [c.x, c.y]).collect();
            if pts.len() > 1 && pts.first() == pts.last() {
                pts.pop();
            }
            if pts.len() >= 3 {
                out.push(pts);
            }
        }
    }
    out
}

fn ring_polygon(ring: &[[f64; 2]]) -> Polygon<f64> {
    Polygon::new(LineString::new(ring.iter().map(|&p| coord(p)).collect()), Vec::new())
}

fn rect_polygon(r: Rect) -> Polygon<f64> {
    ring_polygon(&[[r.x0, r.y0], [r.x1, r.y0], [r.x1, r.y1], [r.x0, r.y1]])
}

fn empty_rect(anchor: Rect) -> Rect {
    Rect::new(anchor.x0, anchor.y0, anchor.x0, anchor.y0)
}

fn rings_bbox(rings: &[&Vec<[f64; 2]>]) -> Option<Rect> {
    bbox_of(rings.iter().flat_map(|r| r.iter()))
}

/// Bounding box of one ring straight from the slice, without a per-glyph `Vec` allocation.
fn points_bbox(ring: &[[f64; 2]]) -> Option<Rect> {
    bbox_of(ring.iter())
}

fn bbox_of<'a>(mut it: impl Iterator<Item = &'a [f64; 2]>) -> Option<Rect> {
    let first = it.next()?;
    let mut bb = Rect::new(first[0], first[1], first[0], first[1]);
    for p in it {
        bb = bb.union_pt(kurbo::Point::new(p[0], p[1]));
    }
    Some(bb)
}

/// A single ring that is an axis-aligned rectangle (in any orientation or start vertex).
fn axis_aligned_rect(ring: &[[f64; 2]]) -> Option<Rect> {
    if ring.len() != 4 {
        return None;
    }
    let bb = points_bbox(ring)?;
    let tol = AXIS_RECT_REL_TOL * bb.width().hypot(bb.height());
    let side = |v: f64, lo: f64, hi: f64| {
        if (v - lo).abs() <= tol {
            Some(0u8)
        } else if (v - hi).abs() <= tol {
            Some(1u8)
        } else {
            None
        }
    };
    let mut corners = Vec::with_capacity(4);
    for p in ring {
        corners.push((side(p[0], bb.x0, bb.x1)?, side(p[1], bb.y0, bb.y1)?));
    }
    let adjacent = (0..4).all(|i| {
        let (a, b) = (corners[i], corners[(i + 1) % 4]);
        (a.0 != b.0) ^ (a.1 != b.1)
    });
    let distinct = (0..4).all(|i| (i + 1..4).all(|j| corners[i] != corners[j]));
    (adjacent && distinct).then_some(bb)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect_ring(x0: f64, y0: f64, x1: f64, y1: f64) -> Vec<[f64; 2]> {
        vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
    }

    fn page() -> ClipRegion {
        ClipRegion::from_rect(Rect::new(0.0, 0.0, 360.0, 288.0))
    }

    fn visible(region: &ClipRegion, a: [f64; 2], b: [f64; 2]) -> Vec<(f64, f64)> {
        match region.clip_polyline(&[a, b], false) {
            StrokeCut::Unchanged => vec![(a[0].min(b[0]), a[0].max(b[0]))],
            StrokeCut::Pieces(p) => p.iter().map(|s| (s[0][0].min(s[s.len() - 1][0]), s[0][0].max(s[s.len() - 1][0]))).collect(),
            StrokeCut::OverBudget => panic!("unexpected budget fallback"),
        }
    }

    fn assert_pieces(got: &[(f64, f64)], want: &[(f64, f64)]) {
        assert_eq!(got.len(), want.len(), "{got:?} vs {want:?}");
        for (g, w) in got.iter().zip(want) {
            assert!((g.0 - w.0).abs() < 1e-7 && (g.1 - w.1).abs() < 1e-7, "{got:?} vs {want:?}");
        }
    }

    #[test]
    fn even_odd_hole_splits_stroke_and_never_bridges_it() {
        let rings = [rect_ring(36.0, 36.0, 252.0, 144.0), rect_ring(108.0, 54.0, 180.0, 126.0)];
        let (r, exact) = page().intersect_path(&rings, ClipRule::EvenOdd);
        assert!(exact && r.exact().is_some());
        assert_pieces(&visible(&r, [18.0, 72.0], [270.0, 72.0]), &[(36.0, 108.0), (180.0, 252.0)]);
        assert!(!r.contains_point([144.0, 72.0]) && r.contains_point([72.0, 72.0]));
        assert_eq!(r.rect_relation(Rect::new(120.0, 60.0, 170.0, 120.0)), RectRelation::Outside);
        assert_eq!(r.rect_relation(Rect::new(40.0, 40.0, 100.0, 140.0)), RectRelation::Inside);
    }

    #[test]
    fn nonzero_respects_ring_direction() {
        let outer = rect_ring(36.0, 36.0, 252.0, 144.0);
        let same = rect_ring(108.0, 54.0, 180.0, 126.0);
        let mut reversed = same.clone();
        reversed.reverse();
        let (filled, _) = page().intersect_path(&[outer.clone(), same], ClipRule::NonZero);
        assert_pieces(&visible(&filled, [18.0, 72.0], [270.0, 72.0]), &[(36.0, 252.0)]);
        let (holed, _) = page().intersect_path(&[outer.clone(), reversed.clone()], ClipRule::NonZero);
        assert_pieces(&visible(&holed, [18.0, 72.0], [270.0, 72.0]), &[(36.0, 108.0), (180.0, 252.0)]);
        let (eo, _) = page().intersect_path(&[outer, reversed], ClipRule::EvenOdd);
        assert_pieces(&visible(&eo, [18.0, 72.0], [270.0, 72.0]), &[(36.0, 108.0), (180.0, 252.0)]);
    }

    #[test]
    fn disjoint_windows_keep_the_gap_and_triangle_is_not_its_bbox() {
        let rings = [rect_ring(36.0, 36.0, 108.0, 144.0), rect_ring(180.0, 36.0, 252.0, 144.0)];
        let (r, _) = page().intersect_path(&rings, ClipRule::NonZero);
        assert_pieces(&visible(&r, [18.0, 72.0], [270.0, 72.0]), &[(36.0, 108.0), (180.0, 252.0)]);
        let tri = [vec![[36.0, 36.0], [252.0, 36.0], [144.0, 144.0]]];
        let (t, _) = page().intersect_path(&tri, ClipRule::NonZero);
        assert_pieces(&visible(&t, [18.0, 72.0], [270.0, 72.0]), &[(72.0, 216.0)]);
    }

    #[test]
    fn plain_rectangles_stay_exact_rectangles_and_nesting_intersects() {
        let (r, exact) = page().intersect_path(&[rect_ring(36.0, 36.0, 252.0, 144.0)], ClipRule::NonZero);
        assert!(exact && r.exact().is_none());
        assert_eq!(r.bbox(), Rect::new(36.0, 36.0, 252.0, 144.0));
        let mut rotated_start = rect_ring(36.0, 36.0, 252.0, 144.0);
        rotated_start.rotate_left(2);
        rotated_start.reverse();
        assert!(axis_aligned_rect(&rotated_start).is_some());
        assert!(axis_aligned_rect(&[[0.0, 0.0], [10.0, 0.0], [12.0, 5.0], [0.0, 5.0]]).is_none());
        let holes = [rect_ring(0.0, 0.0, 360.0, 288.0), rect_ring(108.0, 54.0, 180.0, 126.0)];
        let (nested, _) = r.intersect_path(&holes, ClipRule::EvenOdd);
        assert_pieces(&visible(&nested, [18.0, 72.0], [270.0, 72.0]), &[(36.0, 108.0), (180.0, 252.0)]);
        let nb = nested.bbox();
        assert!((nb.x0 - 36.0).abs() < 1e-7 && (nb.x1 - 252.0).abs() < 1e-7, "{nb:?}");
        assert!((nb.y0 - 36.0).abs() < 1e-7 && (nb.y1 - 144.0).abs() < 1e-7, "{nb:?}");
    }

    #[test]
    fn stroke_fully_inside_or_along_boundary_is_unchanged() {
        let rings = [rect_ring(36.0, 36.0, 252.0, 144.0), rect_ring(108.0, 54.0, 180.0, 126.0)];
        let (r, _) = page().intersect_path(&rings, ClipRule::EvenOdd);
        let inside = [[50.0, 50.0], [90.0, 50.0], [90.0, 70.0], [50.0, 70.0], [50.0, 50.0]];
        assert_eq!(r.clip_polyline(&inside, true), StrokeCut::Unchanged);
        assert_eq!(r.clip_polyline(&[[108.0, 60.0], [108.0, 120.0]], false), StrokeCut::Unchanged);
    }

    #[test]
    fn closed_stroke_wrapping_the_start_vertex_is_one_piece() {
        let rings = [rect_ring(36.0, 36.0, 252.0, 144.0), rect_ring(108.0, 54.0, 180.0, 126.0)];
        let (r, _) = page().intersect_path(&rings, ClipRule::EvenOdd);
        let ring = [[90.0, 60.0], [200.0, 60.0], [200.0, 70.0], [90.0, 70.0], [90.0, 60.0]];
        let StrokeCut::Pieces(pieces) = r.clip_polyline(&ring, true) else {
            panic!("expected pieces");
        };
        let mut lens: Vec<f64> = pieces.iter().map(|p| polyline_len(p)).collect();
        lens.sort_by(f64::total_cmp);
        assert_eq!(pieces.len(), 2, "{pieces:?}");
        assert!((lens[0] - 46.0).abs() < 1e-9 && (lens[1] - 50.0).abs() < 1e-9, "{lens:?}");
    }

    #[test]
    fn fills_are_cut_by_the_exact_area_and_budget_degrades_explicitly() {
        let rings = [rect_ring(36.0, 36.0, 252.0, 144.0), rect_ring(108.0, 54.0, 180.0, 126.0)];
        let (r, _) = page().intersect_path(&rings, ClipRule::EvenOdd);
        let (loops, exact) = r.clip_fill_loops(vec![rect_ring(0.0, 0.0, 360.0, 288.0)], ClipRule::NonZero);
        assert!(exact);
        assert_eq!(loops.len(), 2);
        let mut areas: Vec<f64> = loops
            .iter()
            .map(|l| {
                let n = l.len();
                (0..n).map(|i| l[i][0] * l[(i + 1) % n][1] - l[(i + 1) % n][0] * l[i][1]).sum::<f64>().abs() / 2.0
            })
            .collect();
        areas.sort_by(|a, b| b.total_cmp(a));
        let area = areas[0] - areas[1..].iter().sum::<f64>();
        assert!((area - (216.0 * 108.0 - 72.0 * 72.0)).abs() < 1e-6, "{area}");
        let (hidden, _) = r.clip_fill_loops(vec![rect_ring(120.0, 60.0, 170.0, 120.0)], ClipRule::NonZero);
        assert!(hidden.is_empty());

        let n = MAX_EXACT_CLIP_VERTICES + 1;
        let star: Vec<[f64; 2]> = (0..n)
            .map(|i| {
                let a = std::f64::consts::TAU * (i as f64) / (n as f64);
                [144.0 + 50.0 * a.cos(), 144.0 + 50.0 * a.sin()]
            })
            .collect();
        let (d, exact) = page().intersect_path(&[star], ClipRule::NonZero);
        assert!(!exact && d.exact().is_none());
        assert!((d.bbox().x0 - 94.0).abs() < 1e-6 && (d.bbox().x1 - 194.0).abs() < 1e-6);
    }

    #[test]
    fn oblique_edge_bbox_does_not_make_outside_boxes_cross_1720() {
        // Only y <= x is visible; the hypotenuse's bounding box spans the whole page.
        let tri = [vec![[0.0, 0.0], [300.0, 0.0], [300.0, 300.0]]];
        let (t, exact) = ClipRegion::from_rect(Rect::new(0.0, 0.0, 300.0, 300.0)).intersect_path(&tri, ClipRule::NonZero);
        assert!(exact && t.exact().is_some());
        assert_eq!(t.rect_relation(Rect::new(20.0, 240.0, 110.0, 252.0)), RectRelation::Outside);
        assert_eq!(t.rect_relation(Rect::new(200.0, 60.0, 260.0, 72.0)), RectRelation::Inside);
        assert_eq!(t.rect_relation(Rect::new(100.0, 90.0, 120.0, 110.0)), RectRelation::Crossing);
        assert_eq!(t.rect_relation(Rect::new(140.0, 150.0, 150.0, 160.0)), RectRelation::Crossing, "corner on edge");

        // A rotated box along the hypotenuse: its bounds cross the edge, the box itself does not.
        let beside = [[0.0, 10.0], [50.0, 60.0], [45.0, 65.0], [-5.0, 15.0]];
        assert_eq!(t.rect_relation(Rect::new(-5.0, 10.0, 50.0, 65.0)), RectRelation::Crossing);
        assert!(!t.ring_visible(&beside));
        let straddling = [[0.0, -5.0], [50.0, 45.0], [45.0, 50.0], [-5.0, 0.0]];
        assert!(t.ring_visible(&straddling));
        assert!(t.ring_visible(&[[200.0, 60.0], [260.0, 60.0], [260.0, 72.0], [200.0, 72.0]]));
        assert!(!t.ring_visible(&[[20.0, 240.0], [110.0, 240.0], [110.0, 252.0], [20.0, 252.0]]));
    }

    #[test]
    fn points_bbox_matches_rings_bbox_without_allocating() {
        let ring = vec![[3.0, -2.0], [-1.0, 5.0], [7.5, 4.0]];
        assert_eq!(points_bbox(&ring), rings_bbox(&[&ring]));
        assert_eq!(points_bbox(&ring), Some(Rect::new(-1.0, -2.0, 7.5, 5.0)));
        assert_eq!(points_bbox(&[]), None);
        assert_eq!(points_bbox(&[[2.0, 3.0]]), Some(Rect::new(2.0, 3.0, 2.0, 3.0)));
    }

    #[test]
    fn ring_visible_area_is_the_exact_area_inside_the_clip_1720() {
        let page = ClipRegion::from_rect(Rect::new(0.0, 0.0, 300.0, 300.0));
        assert_eq!(page.ring_visible_area(&rect_ring(0.0, 0.0, 10.0, 10.0)), None, "plain rectangle");
        let (r, _) = page.intersect_path(&[rect_ring(0.0, 0.0, 300.0, 300.0), rect_ring(30.0, 30.0, 270.0, 270.0)], ClipRule::EvenOdd);
        assert_eq!(r.ring_visible_area(&rect_ring(40.0, 40.0, 260.0, 260.0)), Some(0.0), "inside the hole");
        let mut flipped = rect_ring(40.0, 40.0, 260.0, 260.0);
        flipped.reverse();
        assert_eq!(r.ring_visible_area(&flipped), Some(0.0));
        let full = r.ring_visible_area(&rect_ring(0.0, 0.0, 300.0, 300.0)).unwrap();
        assert!((full - (300.0 * 300.0 - 240.0 * 240.0)).abs() < 1e-6, "{full}");
        let corner = r.ring_visible_area(&rect_ring(10.0, 10.0, 50.0, 50.0)).unwrap();
        assert!((corner - (40.0 * 40.0 - 20.0 * 20.0)).abs() < 1e-6, "{corner}");
    }

    #[test]
    fn degenerate_clip_is_empty_and_flattening_closes_subpaths() {
        let (empty, exact) = page().intersect_path(&[vec![[0.0, 0.0], [10.0, 10.0]]], ClipRule::NonZero);
        assert!(exact && empty.bbox().is_zero_area());
        let mut path = BezPath::new();
        path.move_to((0.0, 0.0));
        path.line_to((10.0, 0.0));
        path.line_to((10.0, 10.0));
        path.close_path();
        path.move_to((20.0, 0.0));
        path.line_to((30.0, 0.0));
        path.line_to((30.0, 10.0));
        path.line_to((20.0, 0.0));
        let rings = flatten_clip_rings(&path, 0.01);
        assert_eq!(rings, vec![vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0]], vec![[20.0, 0.0], [30.0, 0.0], [30.0, 10.0]]]);
    }
}
