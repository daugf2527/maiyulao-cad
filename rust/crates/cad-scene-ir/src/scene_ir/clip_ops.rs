//! `i_overlay`-backed clipping, viewport row compaction, and polygon predicates for `scene_ir`.

use super::{bbox_from_points, contour_signed_area, SceneEntity};
use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::float::clip::FloatClip;
use i_overlay::float::relate::FloatRelate;
use i_overlay::float::simplify::SimplifyShape;
use i_overlay::float::single::SingleFloatOverlay;
use i_overlay::string::clip::ClipRule;

/// NonZero combines overlapping masks as a union only with consistent winding.
pub(super) fn ccw_ring(points: &[[f64; 2]]) -> std::borrow::Cow<'_, [[f64; 2]]> {
    if contour_signed_area(points) < 0.0 {
        std::borrow::Cow::Owned(points.iter().rev().copied().collect())
    } else {
        std::borrow::Cow::Borrowed(points)
    }
}

/// Callers prepare valid CCW masks once per viewport or WIPEOUT.
pub(super) fn clip_polygon_shapes_by_contours(
    poly: &[[f64; 2]],
    clips: &[&[[f64; 2]]],
) -> Vec<Vec<Vec<[f64; 2]>>> {
    if poly.len() < 3 || clips.is_empty() {
        return Vec::new();
    }
    ccw_ring(poly).as_ref().overlay_as::<i64>(&clips, OverlayRule::Intersect, FillRule::NonZero)
        .into_iter()
        .filter(|shape| shape.first().is_some_and(|outer| outer.len() >= 3))
        .collect()
}

pub(super) fn clip_polygon_by_contour(
    poly: &[[f64; 2]],
    clip_contour: &[[f64; 2]],
) -> Vec<Vec<[f64; 2]>> {
    if clip_contour.len() < 3 {
        return Vec::new();
    }
    clip_polygon_shapes_by_contours(poly, &[&ccw_ring(clip_contour)])
        .into_iter().flatten().filter(|ring| ring.len() >= 3).collect()
}

pub(super) fn clip_open_polyline_by_contours(
    pts: &[[f64; 2]],
    clips: &[&[[f64; 2]]],
) -> Vec<Vec<[f64; 2]>> {
    if pts.len() < 2 || clips.is_empty() {
        return Vec::new();
    }
    let rule = ClipRule { invert: false, boundary_included: true };
    pts.clip_by_as::<i64>(&clips, FillRule::NonZero, rule)
        .into_iter()
        .filter(|chain| chain.len() >= 2)
        .collect()
}

pub(super) fn clip_open_polyline_by_contour(
    pts: &[[f64; 2]],
    clip_contour: &[[f64; 2]],
) -> Vec<Vec<[f64; 2]>> {
    if clip_contour.len() < 3 {
        return Vec::new();
    }
    clip_open_polyline_by_contours(pts, &[&ccw_ring(clip_contour)])
}

/// Retain one slot per visible source. Stage only split fragments before
/// that slot, then merge backwards without copying the viewport suffix.
pub(super) fn compact_viewport_rows(
    rows: &mut Vec<SceneEntity>,
    start: usize,
    mut keep: impl FnMut(&mut SceneEntity, &mut Vec<SceneEntity>) -> bool,
) {
    let mut extra = Vec::new();
    let mut positions = Vec::new();
    let mut retained = start;
    rows.extract_if(start.., |row| {
        let before = extra.len();
        if !keep(row, &mut extra) {
            debug_assert_eq!(before, extra.len());
            return true;
        }
        positions.extend((before..extra.len()).map(|i| retained + i));
        retained += 1;
        false
    }).for_each(drop);
    if extra.is_empty() { return; }
    rows.resize_with(retained + extra.len(), SceneEntity::default);
    let mut dest = rows.len();
    for (pos, entity) in positions.into_iter().zip(extra).rev() {
        while dest > pos + 1 {
            dest -= 1;
            retained -= 1;
            rows.swap(dest, retained);
        }
        dest -= 1;
        rows[dest] = entity;
    }
}

/// The clipped chains own their vertices. Only additional fragments need
/// another copy of the instance metadata and shared native source.
pub(super) fn append_viewport_fragments(
    output: &mut Vec<SceneEntity>,
    mut entity: SceneEntity,
    fragments: impl Iterator<Item = (Vec<[f64; 2]>, f64, f64)>,
) {
    entity.points = Vec::new();
    entity.dimension_piece_ends = None;
    entity.hatch_paths = None;
    entity.spline_map = None;
    entity.seg_curvatures = Vec::new();
    entity.projected_arc = None;
    entity.curve_segments = None;
    let mut fragments = fragments.filter_map(|(points, length, area)| {
        let bbox = bbox_from_points(&points)?;
        Some((points, length, area, bbox))
    }).peekable();
    while let Some((points, length, area, bbox)) = fragments.next() {
        if fragments.peek().is_none() {
            output.push(SceneEntity { points, length, area, bbox, ..entity });
            break;
        }
        output.push(SceneEntity { points, length, area, bbox, ..entity.clone() });
    }
}

/// Fast early-exit `i64` spatial predicate: returns true iff polygon `outer` completely covers `inner`
/// (powered by `i_overlay 9.3::FloatRelate::covers_as::<i64>`).
pub fn polygon_covers_i64(outer: &[[f64; 2]], inner: &[[f64; 2]]) -> bool {
    if outer.len() < 3 || inner.len() < 3 {
        return false;
    }
    outer.covers_as::<i64>(&inner)
}

/// Fast early-exit `i64` spatial predicate: returns true iff two polygons share any point
/// (powered by `i_overlay 9.3::FloatRelate::intersects_as::<i64>`).
pub fn polygons_intersect_i64(a: &[[f64; 2]], b: &[[f64; 2]]) -> bool {
    if a.len() < 3 || b.len() < 3 {
        return false;
    }
    a.intersects_as::<i64>(&b)
}

/// Batch union/simplification of multiple polygons via `i_overlay 9.3`'s recommended
/// `SimplifyShape::simplify_shape_as::<i64>` (official FAQ #2).
pub fn union_polygons_i64(polys: &[Vec<[f64; 2]>]) -> Vec<Vec<Vec<[f64; 2]>>> {
    if polys.is_empty() {
        return Vec::new();
    }
    polys.simplify_shape_as::<i64>(FillRule::NonZero)
}
