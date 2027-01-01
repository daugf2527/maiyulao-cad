//! Canonical single-source geometry extraction for linear & polyline entities:
//! `LINE`, `LWPOLYLINE`, `POLYLINE2D`, `POLYLINE3D`, and classic `LEADER`.
//!
//! Shared by `scene_ir` (`SceneEntity` bbox / points / length / area) and
//! `rich_ir::normalize` (stroke polylines, variable-width quads, and leader strokes).

use crate::curves::{bulge_poly_bbox_xy, visit_placed_bulge_poly_policy, ArcStepPolicy};
use crate::geom2d::{
    bbox_from_points, contour_signed_area, coord_is_valid, polyline_perimeter, xyz_is_valid,
};
use crate::transform::Mat4;
use acadrust::entities::{
    Leader, Line, LwPolyline, LwVertex, Polyline2D, Polyline3D, Vertex2D, Vertex3DPolyline,
    VertexFlags,
};
use acadrust::types::Vector3;
use acadrust::EntityType;
use std::borrow::Cow;

/// The vertices of a 2D `POLYLINE` that are its visible curve: without the control frame a
/// spline fit keeps among them (vertex flag 16), which AutoCAD hides (`SPLFRAME` 0). Whatever
/// reads the curve starts here. The entity keeps the frame, for writing it back.
pub fn polyline2d_curve(p: &Polyline2D) -> Cow<'_, [Vertex2D]> {
    without_spline_frame(&p.vertices, |v| v.flags.bits().into())
}

/// [`polyline2d_curve`] for a 3D `POLYLINE`.
pub fn polyline3d_curve(p: &Polyline3D) -> Cow<'_, [Vertex3DPolyline]> {
    without_spline_frame(&p.vertices, |v| v.flags)
}

/// Borrows when there is nothing to leave out. A frame with fewer than two fitted vertices
/// beside it is all there is to show, so it stays.
fn without_spline_frame<V: Clone>(vertices: &[V], flags: impl Fn(&V) -> i32) -> Cow<'_, [V]> {
    let shown = |v: &&V| !is_spline_frame(flags(v));
    let fitted = vertices.iter().filter(shown).count();
    if fitted == vertices.len() || fitted < 2 {
        return Cow::Borrowed(vertices);
    }
    Cow::Owned(vertices.iter().filter(shown).cloned().collect())
}

fn is_spline_frame(vertex_flags: i32) -> bool {
    vertex_flags & i32::from(VertexFlags::SPLINE_CONTROL.bits()) != 0
}

/// The stored positions of the vertices that [`polyline2d_curve`] and [`polyline3d_curve`] leave
/// out; empty for any other entity.
pub fn hidden_spline_frame(e: &EntityType) -> Vec<Vector3> {
    match e {
        EntityType::Polyline2D(p) if matches!(polyline2d_curve(p), Cow::Owned(_)) => {
            let frame = p.vertices.iter().filter(|v| is_spline_frame(v.flags.bits().into()));
            frame.map(|v| v.location).collect()
        }
        EntityType::Polyline3D(p) if matches!(polyline3d_curve(p), Cow::Owned(_)) => {
            p.vertices.iter().filter(|v| is_spline_frame(v.flags)).map(|v| v.position).collect()
        }
        _ => Vec::new(),
    }
}

/// Canonical 2D projected `LINE` geometry.
#[derive(Debug, Clone, Copy)]
pub struct ExtractedLine {
    pub start: [f64; 2],
    pub end: [f64; 2],
    pub bbox: [f64; 4],
    pub length: f64,
    pub rotation_deg: f64,
}

/// Canonical 2D projected straight-segment polyline geometry (`POLYLINE3D`, `LEADER`, etc.).
#[derive(Debug, Clone)]
pub struct ExtractedPolyline {
    pub points: Vec<[f64; 2]>,
    pub bbox: [f64; 4],
    pub length: f64,
    pub area: f64,
    pub closed: bool,
}

/// Canonical OCS plane + raw `(x, y, bulge)` vertex descriptor for planar polylines
/// (`LWPOLYLINE` and `POLYLINE2D`).
#[derive(Debug, Clone)]
pub struct PlanarPolylineSpec {
    pub raw_vertices: Vec<((f64, f64), f64)>,
    pub closed: bool,
    pub plane: Mat4,
}

/// Whether a bulge polyline (`LWPOLYLINE` / `POLYLINE2D`) has defined planar geometry: a safe
/// elevation, every stored vertex component (`x`, `y` and, where the format stores one, `z`)
/// within [`xyz_is_valid`], and a finite bulge on every vertex.
///
/// A bulge is `tan(θ/4)` of a segment's included angle, so NaN/±Inf names no arc at all;
/// [`crate::curves::bulge_arc`] maps it to `None` exactly like a straight `0` bulge, which
/// would silently turn a corrupt arc into its chord with a finite length and area. Rejecting
/// the whole entity here keeps every consumer (scene, loops, render, topology) on the same
/// rule as the loader probe that reports it as `invalid_coordinates`.
///
/// A `POLYLINE2D` vertex stores a full 3D location although the plane takes its Z from the
/// elevation. Plan geometry never reads that Z, so an XY-only check would keep measuring a
/// polyline the probe already counts as invalid; the stored Z is therefore validated too.
///
/// The OCS extrusion `normal` must be defined too ([`ocs_normal_is_defined`]): it is the plane
/// [`ocs_plane_matrix`] builds for every consumer, and a NaN/Inf component makes that plane —
/// and therefore the whole entity — undefined. Leaving it out let the probe report a polyline
/// as valid while extraction silently dropped it.
pub fn planar_bulge_polyline_is_valid(
    normal: &Vector3,
    elevation: f64,
    mut vertices: impl Iterator<Item = ([f64; 3], f64)>,
) -> bool {
    planar_frame_is_valid(normal, elevation) && vertices.all(|v| planar_vertex_is_valid(&v))
}

/// Frame half of [`planar_bulge_polyline_is_valid`]: a defined OCS normal and a safe elevation.
#[inline]
pub fn planar_frame_is_valid(normal: &Vector3, elevation: f64) -> bool {
    ocs_normal_is_defined(normal) && coord_is_valid(elevation)
}

/// Vertex half of [`planar_bulge_polyline_is_valid`]: the stored location (`x`, `y`, `z`)
/// within [`xyz_is_valid`] and a finite bulge.
///
/// The extractors evaluate it inside their own single vertex pass ([`guarded`]); the loader
/// probe evaluates it through [`planar_bulge_polyline_is_valid`]. Both read this one rule.
#[inline]
pub fn planar_vertex_is_valid(&([x, y, z], bulge): &([f64; 3], f64)) -> bool {
    xyz_is_valid(x, y, z) && bulge.is_finite()
}

/// `LWPOLYLINE` vertex as `([x, y, z], bulge)`; the format stores no vertex Z.
#[inline]
fn lw_vertex(v: &LwVertex) -> ([f64; 3], f64) {
    ([v.location.x, v.location.y, 0.0], v.bulge)
}

/// `POLYLINE2D` vertex as `([x, y, z], bulge)`, its stored Z included.
#[inline]
fn p2_vertex(v: &Vertex2D) -> ([f64; 3], f64) {
    ([v.location.x, v.location.y, v.location.z], v.bulge)
}

/// Iterator adapter that checks a defined-geometry `rule` on each item while the extractor
/// reads it, and ends the stream at the first rejection (remembering it).
///
/// Validity is a property of the entity definition, but the extractors run once per placement
/// (every `INSERT` instance, every viewport, every consumer pass). A separate `all()` scan in
/// front of the extractor's own traversal therefore doubled the vertex memory traffic of every
/// placement of every polyline; fusing the rule into the one traversal keeps the rule exact at
/// the pre-validation cost of a single pass.
struct RuleGuard<I, F> {
    items: I,
    rule: F,
    rejected: bool,
}

impl<I: Iterator, F: FnMut(&I::Item) -> bool> Iterator for RuleGuard<I, F> {
    type Item = I::Item;

    #[inline]
    fn next(&mut self) -> Option<I::Item> {
        if self.rejected {
            return None;
        }
        let item = self.items.next()?;
        if (self.rule)(&item) {
            Some(item)
        } else {
            self.rejected = true;
            None
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        // The stream may end early at a rejection, so no lower bound is promised.
        (0, if self.rejected { Some(0) } else { self.items.size_hint().1 })
    }
}

/// Run `consume` over `items` with `rule` checked in the same pass.
///
/// Same result as checking `items.all(rule)` first and then consuming, while touching each
/// item once: `None` when any item breaks the rule (including items `consume` left unread)
/// or when `consume` itself fails; once rejected, the rest of the stream is not scanned.
fn guarded<I, F, R>(
    items: I,
    rule: F,
    consume: impl FnOnce(&mut RuleGuard<I, F>) -> Option<R>,
) -> Option<R>
where
    I: Iterator,
    F: FnMut(&I::Item) -> bool,
{
    let mut guard = RuleGuard {
        items,
        rule,
        rejected: false,
    };
    let out = consume(&mut guard)?;
    // A consumer may succeed without reading every item; the unread tail must pass too.
    while guard.next().is_some() {}
    (!guard.rejected).then_some(out)
}

/// Collect planar `((x, y), bulge)` vertices with [`planar_vertex_is_valid`] checked in the
/// same pass; `len` is the exact vertex count (one allocation).
fn guarded_raw_vertices(
    vertices: impl Iterator<Item = ([f64; 3], f64)>,
    len: usize,
) -> Option<Vec<((f64, f64), f64)>> {
    guarded(vertices, planar_vertex_is_valid, |vs| {
        let mut raw = Vec::with_capacity(len);
        raw.extend(vs.map(|([x, y, _], bulge)| ((x, y), bulge)));
        Some(raw)
    })
}

/// Project WCS points to world XY with [`vec3_is_valid`] checked in the same pass; `len` is
/// the exact point count (one allocation).
fn guarded_world_xy(
    points: impl Iterator<Item = Vector3>,
    len: usize,
    project: impl Fn(&Vector3) -> (f64, f64),
) -> Option<Vec<[f64; 2]>> {
    guarded(points, vec3_is_valid, |ps| {
        let mut out = Vec::with_capacity(len);
        out.extend(ps.map(|p| {
            let (wx, wy) = project(&p);
            [wx, wy]
        }));
        Some(out)
    })
}

/// OCS normal rule shared with the conic rules; see [`crate::transform::ocs_normal_is_defined`].
/// Single source for [`ocs_plane_matrix`] and the planar polyline rules.
pub use crate::transform::ocs_normal_is_defined;

/// Defined-geometry rule for `LWPOLYLINE` (2D vertices: no stored Z), its normal included.
///
/// Single source shared with the loader probe (`entity_has_invalid_coords`).
#[inline]
pub fn lwpolyline_is_valid(lp: &LwPolyline) -> bool {
    planar_bulge_polyline_is_valid(&lp.normal, lp.elevation, lp.vertices.iter().map(lw_vertex))
}

/// Defined-geometry rule for `POLYLINE2D`, including its normal and each vertex's stored Z.
///
/// Single source shared with the loader probe (`entity_has_invalid_coords`).
#[inline]
pub fn polyline2d_is_valid(p2: &Polyline2D) -> bool {
    planar_bulge_polyline_is_valid(&p2.normal, p2.elevation, p2.vertices.iter().map(p2_vertex))
}

/// [`polyline2d_curve`], or `None` for a polyline whose hidden frame breaks
/// [`polyline2d_is_valid`]; the caller's own pass checks the vertices of the curve itself.
pub fn checked_polyline2d_curve(p2: &Polyline2D) -> Option<Cow<'_, [Vertex2D]>> {
    let curve = polyline2d_curve(p2);
    (matches!(curve, Cow::Borrowed(_)) || polyline2d_is_valid(p2)).then_some(curve)
}

#[inline]
fn vec3_is_valid(v: &Vector3) -> bool {
    xyz_is_valid(v.x, v.y, v.z)
}

/// Defined-geometry rule for `LINE`: both endpoints, Z included.
///
/// Under a plan transform Z is multiplied by `0`, so a finite out-of-range Z (`1e300`) would
/// otherwise vanish from the projected check while the probe reports the entity invalid.
#[inline]
pub fn line_is_valid(ln: &Line) -> bool {
    vec3_is_valid(&ln.start) && vec3_is_valid(&ln.end)
}

/// Defined-geometry rule for `POLYLINE3D`: every vertex position, Z included.
#[inline]
pub fn polyline3d_is_valid(p3: &Polyline3D) -> bool {
    p3.vertices.iter().all(|v| vec3_is_valid(&v.position))
}

/// Defined-geometry rule for classic `LEADER`: every WCS vertex, Z included (the XY
/// projection in [`extract_leader_polyline`] never reads Z).
#[inline]
pub fn leader_is_valid(ld: &Leader) -> bool {
    ld.vertices.iter().all(vec3_is_valid)
}

/// Build the canonical OCS-to-world plane transform for a planar entity with `(normal, elevation)`.
#[inline]
pub fn ocs_plane_matrix(world: &Mat4, normal: Vector3, elevation: f64) -> Option<Mat4> {
    if !ocs_normal_is_defined(&normal) || !elevation.is_finite() {
        return None;
    }
    Some(
        world
            .mul(&Mat4::from_ocs_arbitrary_axis(normal))
            .mul(&Mat4::translation(0.0, 0.0, elevation)),
    )
}

/// Largest coordinate magnitude (drawing units) still treated as the exact origin by
/// [`is_degenerate_origin_line`].
const ORIGIN_PLACEHOLDER_EPS: f64 = 1e-12;

/// Whether `ln` is a `(0,0)-(0,0)` placeholder that must not contribute to framing bboxes.
///
/// Judged on the entity's own coordinates, before `world`, so placement by an `INSERT` or a
/// rotated UCS cannot disguise it. `world` only decides whether Z matters: a vertical `LINE`
/// at the origin is a point in plan view but a real segment under a tilted `INSERT`.
///
/// Framing only: extraction and `query` keep reporting the entity.
pub fn is_degenerate_origin_line(ln: &Line, world: &Mat4) -> bool {
    let spans_origin_only = |a: f64, b: f64| {
        a.min(b).abs() < ORIGIN_PLACEHOLDER_EPS && a.max(b).abs() < ORIGIN_PLACEHOLDER_EPS
    };
    spans_origin_only(ln.start.x, ln.end.x)
        && spans_origin_only(ln.start.y, ln.end.y)
        && (!world.projects_z() || spans_origin_only(ln.start.z, ln.end.z))
}

/// Extract canonical 2D projected `LINE` geometry under `world`.
///
/// Computes edge length and rotation from the linear transform of `end - start` so large
/// translations cannot erase short-edge precision.
pub fn extract_line(ln: &Line, world: &Mat4) -> Option<ExtractedLine> {
    if !line_is_valid(ln) {
        return None;
    }
    let (x0, y0) = world.apply_xyz_xy(ln.start.x, ln.start.y, ln.start.z);
    let (x1, y1) = world.apply_xyz_xy(ln.end.x, ln.end.y, ln.end.z);
    if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
        return None;
    }
    let start = [x0, y0];
    let end = [x1, y1];
    let bbox = bbox_from_points(&[start, end])?;
    let delta = world.transform_vector(ln.end - ln.start);
    let length = delta.x.hypot(delta.y);
    if !length.is_finite() {
        return None;
    }
    let rotation_deg = delta.y.atan2(delta.x).to_degrees();
    Some(ExtractedLine {
        start,
        end,
        bbox,
        length,
        rotation_deg,
    })
}

/// Zero-allocation exact analytic XY bounding box `[xmin, ymin, xmax, ymax]` for an `LWPOLYLINE`
/// (including exact circular bulge arc extrema) under `world`.
pub fn lwpolyline_bbox_xy(lp: &LwPolyline, world: &Mat4) -> Option<[f64; 4]> {
    if lp.vertices.is_empty() || !planar_frame_is_valid(&lp.normal, lp.elevation) {
        return None;
    }
    let plane = ocs_plane_matrix(world, lp.normal, lp.elevation)?;
    // [`lwpolyline_is_valid`]'s vertex rule rides the bbox pass itself (one traversal).
    guarded(lp.vertices.iter().map(lw_vertex), planar_vertex_is_valid, |vs| {
        bulge_poly_bbox_xy(vs.map(|([x, y, _], b)| ([x, y], b)), lp.is_closed, &plane)
    })
}

/// Zero-allocation exact analytic XY bounding box `[xmin, ymin, xmax, ymax]` for a `POLYLINE2D`
/// (including exact circular bulge arc extrema) under `world`.
pub fn polyline2d_bbox_xy(p2: &Polyline2D, world: &Mat4) -> Option<[f64; 4]> {
    if p2.vertices.is_empty() || !planar_frame_is_valid(&p2.normal, p2.elevation) {
        return None;
    }
    let plane = ocs_plane_matrix(world, p2.normal, p2.elevation)?;
    // [`polyline2d_is_valid`]'s vertex rule rides the bbox pass itself (one traversal).
    let closed = p2.flags.is_closed();
    let curve = checked_polyline2d_curve(p2)?;
    guarded(curve.iter().map(p2_vertex), planar_vertex_is_valid, |vs| {
        bulge_poly_bbox_xy(vs.map(|([x, y, _], b)| ([x, y], b)), closed, &plane)
    })
}

/// Extract canonical planar OCS specification for an `LWPOLYLINE`.
pub fn extract_lwpolyline_plane(lp: &LwPolyline, world: &Mat4) -> Option<PlanarPolylineSpec> {
    if lp.vertices.is_empty() || !planar_frame_is_valid(&lp.normal, lp.elevation) {
        return None;
    }
    let plane = ocs_plane_matrix(world, lp.normal, lp.elevation)?;
    let raw_vertices = guarded_raw_vertices(lp.vertices.iter().map(lw_vertex), lp.vertices.len())?;
    Some(PlanarPolylineSpec {
        raw_vertices,
        closed: lp.is_closed,
        plane,
    })
}

/// Extract canonical planar OCS specification for a `POLYLINE2D`.
pub fn extract_polyline2d_plane(p2: &Polyline2D, world: &Mat4) -> Option<PlanarPolylineSpec> {
    if p2.vertices.is_empty() || !planar_frame_is_valid(&p2.normal, p2.elevation) {
        return None;
    }
    let plane = ocs_plane_matrix(world, p2.normal, p2.elevation)?;
    let curve = checked_polyline2d_curve(p2)?;
    let raw_vertices = guarded_raw_vertices(curve.iter().map(p2_vertex), curve.len())?;
    Some(PlanarPolylineSpec {
        raw_vertices,
        closed: p2.flags.is_closed(),
        plane,
    })
}

/// Sample a [`PlanarPolylineSpec`] (including circular bulge arcs) into world 2D coordinates
/// using pixel-density adaptive tessellation.
pub fn sample_planar_bulge_world(spec: &PlanarPolylineSpec, px_scale: f64) -> Vec<[f64; 2]> {
    let mut points = Vec::with_capacity(spec.raw_vertices.len() + 8);
    let plane = &spec.plane;
    let policy = ArcStepPolicy::PixelAdaptive {
        px_scale,
        px_per_seg: 3.0,
        min: 4,
        max: 48,
    };
    visit_placed_bulge_poly_policy(
        spec.raw_vertices
            .iter()
            .map(|&((x, y), bulge)| ([x, y], bulge)),
        spec.closed,
        plane,
        policy,
        true,
        |[x, y]| {
            let (wx, wy) = plane.apply_xy(x, y);
            points.push([wx, wy]);
        },
    );
    points
}

/// [`sample_planar_bulge_world`] split at the stored vertices: one run of samples per segment,
/// in drawing order, the closing segment of a closed polyline last. Each run starts on its own
/// vertex and ends on the next, a bulge arc sampled exactly as the whole-polyline walk samples
/// it, so the runs join into the same points.
pub fn sample_planar_bulge_world_segments(spec: &PlanarPolylineSpec, px_scale: f64) -> Vec<Vec<[f64; 2]>> {
    let vertices = &spec.raw_vertices;
    let count = if spec.closed { vertices.len() } else { vertices.len().saturating_sub(1) };
    (0..count)
        .map(|i| {
            let (end, _) = vertices[(i + 1) % vertices.len()];
            let segment = PlanarPolylineSpec {
                raw_vertices: vec![vertices[i], (end, 0.0)],
                closed: false,
                plane: spec.plane,
            };
            sample_planar_bulge_world(&segment, px_scale)
        })
        .collect()
}

/// Extract canonical 2D projected `POLYLINE3D` geometry under `world`.
pub fn extract_polyline3d(p3: &Polyline3D, world: &Mat4) -> Option<ExtractedPolyline> {
    if p3.vertices.len() < 2 {
        return None;
    }
    // [`polyline3d_is_valid`]'s rule rides the projection pass itself (one traversal).
    let curve = polyline3d_curve(p3);
    // A hidden frame is not measured, but a corrupt one still makes the entity invalid.
    if matches!(curve, Cow::Owned(_)) && !polyline3d_is_valid(p3) {
        return None;
    }
    let pts = guarded_world_xy(curve.iter().map(|v| v.position), curve.len(), |p| {
        world.apply_xyz_xy(p.x, p.y, p.z)
    })?;
    let bbox = bbox_from_points(&pts)?;
    let closed = p3.flags.closed;
    let length = polyline_perimeter(&pts, closed);
    let area = if closed {
        contour_signed_area(&pts).abs()
    } else {
        0.0
    };
    if !length.is_finite() || !area.is_finite() {
        return None;
    }
    Some(ExtractedPolyline {
        points: pts,
        bbox,
        length,
        area,
        closed,
    })
}

/// Extract canonical 2D projected classic `LEADER` polyline geometry under `world`.
///
/// DXF `LEADER` vertices (group codes 10/20/30) are stored in WCS; XY projection uses
/// `world.apply_xy` consistently across `scene_ir` and `rich_ir`.
pub fn extract_leader_polyline(ld: &Leader, world: &Mat4) -> Option<ExtractedPolyline> {
    if ld.vertices.len() < 2 {
        return None;
    }
    // [`leader_is_valid`]'s rule rides the projection pass itself (one traversal).
    let pts = guarded_world_xy(ld.vertices.iter().copied(), ld.vertices.len(), |p| {
        world.apply_xy(p.x, p.y)
    })?;
    let bbox = bbox_from_points(&pts)?;
    let length = polyline_perimeter(&pts, false);
    if !length.is_finite() {
        return None;
    }
    Some(ExtractedPolyline {
        points: pts,
        bbox,
        length,
        area: 0.0,
        closed: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{LwVertex, Polyline3DFlags, Vertex3DPolyline};
    use acadrust::types::Vector2;

    #[test]
    fn extract_line_preserves_short_length_under_large_translation_and_rejects_nan() {
        let ln = Line::from_coords(0.0, 0.0, 0.0, 3.0, 4.0, 0.0);
        let shifted = Mat4::translation(1e8, -1e8, 0.0);
        let ex = extract_line(&ln, &shifted).expect("valid shifted line");
        assert!((ex.length - 5.0).abs() < 1e-9);
        assert!((ex.rotation_deg - 4.0f64.atan2(3.0).to_degrees()).abs() < 1e-9);
        assert!((ex.bbox[2] - ex.bbox[0] - 3.0).abs() < 1e-6);

        let bad = Line::from_coords(f64::NAN, 0.0, 0.0, 1.0, 1.0, 0.0);
        assert!(extract_line(&bad, &Mat4::IDENTITY).is_none());
    }

    #[test]
    fn degenerate_origin_line_is_judged_before_world_transform() {
        let line = |a: [f64; 3], b: [f64; 3]| Line::from_coords(a[0], a[1], a[2], b[0], b[1], b[2]);
        let zero = [0.0; 3];
        let far = [5e5, 2e5, 0.0];
        let placed = Mat4::translation(10.0, -20.0, 0.0);
        let tilted = Mat4::from_ocs_arbitrary_axis(Vector3::new(1.0, 0.0, 0.0));
        for world in [Mat4::IDENTITY, placed, tilted] {
            assert!(is_degenerate_origin_line(&line(zero, zero), &world));
            assert!(!is_degenerate_origin_line(&line(far, far), &world));
            assert!(!is_degenerate_origin_line(&line(zero, far), &world));
            assert!(!is_degenerate_origin_line(&line([-1.0, 0.0, 0.0], [1.0, 0.0, 0.0]), &world));
        }
        // Lands on the world origin, but is not an origin placeholder in its own coordinates.
        let on_origin = line([-10.0, 20.0, 0.0], [-10.0, 20.0, 0.0]);
        assert!(!is_degenerate_origin_line(&on_origin, &placed));

        let vertical = line(zero, [0.0, 0.0, 100.0]);
        assert!(is_degenerate_origin_line(&vertical, &placed));
        assert!(!is_degenerate_origin_line(&vertical, &tilted));
    }

    #[test]
    fn segment_runs_rejoin_into_the_whole_polyline_samples() {
        let vertex = |x: f64, y: f64, bulge: f64| LwVertex {
            location: Vector2::new(x, y),
            bulge,
            start_width: 0.0,
            end_width: 0.0,
            vertex_id: 0,
        };
        for closed in [false, true] {
            let mut lp = LwPolyline::new();
            lp.normal = Vector3::new(0.0, 0.0, -1.0);
            lp.is_closed = closed;
            lp.vertices = vec![
                vertex(0.0, 0.0, 0.0),
                vertex(8.0, 0.0, 0.5),
                vertex(8.0, 8.0, -1.0),
                vertex(16.0, 8.0, 0.3),
            ];
            let spec = extract_lwpolyline_plane(&lp, &Mat4::IDENTITY).expect("valid lwpoly");
            let runs = sample_planar_bulge_world_segments(&spec, 4.0);
            assert_eq!(runs.len(), if closed { 4 } else { 3 });
            let mut joined = runs[0].clone();
            for (i, run) in runs.iter().enumerate() {
                let (start, _) = spec.raw_vertices[i];
                let (end, _) = spec.raw_vertices[(i + 1) % spec.raw_vertices.len()];
                let place = |(x, y): (f64, f64)| {
                    let (wx, wy) = spec.plane.apply_xy(x, y);
                    [wx, wy]
                };
                assert_eq!(run.first(), Some(&place(start)));
                assert_eq!(run.last(), Some(&place(end)));
                if i > 0 {
                    assert_eq!(joined.last(), run.first());
                    joined.extend_from_slice(&run[1..]);
                }
            }
            assert_eq!(joined, sample_planar_bulge_world(&spec, 4.0));
        }
    }

    #[test]
    fn extract_lwpolyline_plane_handles_flipped_ocs_normal_and_bulge_sampling() {
        let mut lp = LwPolyline::new();
        lp.normal = Vector3::new(0.0, 0.0, -1.0);
        lp.elevation = 5.0;
        lp.is_closed = false;
        lp.vertices = vec![
            LwVertex {
                location: Vector2::new(0.0, 0.0),
                bulge: 1.0, // semicircle
                start_width: 0.0,
                end_width: 0.0,
                vertex_id: 0,
            },
            LwVertex {
                location: Vector2::new(10.0, 0.0),
                bulge: 0.0,
                start_width: 0.0,
                end_width: 0.0,
                vertex_id: 0,
            },
        ];

        let spec = extract_lwpolyline_plane(&lp, &Mat4::IDENTITY).expect("valid lwpoly");
        let pts = sample_planar_bulge_world(&spec, 1.0);
        assert!(
            pts.len() > 2,
            "bulge semicircle must be sampled into multiple points"
        );
        // Under OCS normal (0, 0, -1), (0,0) -> (0,0) and (10,0) -> (-10,0).
        assert!((pts[0][0] - 0.0).abs() < 1e-9);
        let last = pts.last().copied().unwrap_or([f64::NAN, f64::NAN]);
        assert!((last[0] - (-10.0)).abs() < 1e-9);

        let bb = lwpolyline_bbox_xy(&lp, &Mat4::IDENTITY).expect("valid lwpoly bbox");
        assert!((bb[0] - (-10.0)).abs() < 1e-9);
        assert!((bb[1] - (-5.0)).abs() < 1e-9);
        assert!((bb[2] - 0.0).abs() < 1e-9);
        assert!((bb[3] - 0.0).abs() < 1e-9);

        // Non-finite elevation should be rejected.
        lp.elevation = f64::NAN;
        assert!(extract_lwpolyline_plane(&lp, &Mat4::IDENTITY).is_none());
        assert!(lwpolyline_bbox_xy(&lp, &Mat4::IDENTITY).is_none());
    }

    #[test]
    fn undefined_bulges_and_unsafe_coordinates_reject_the_whole_polyline() {
        use crate::geom2d::MAX_SAFE_COORD;
        let lw = |pts: &[(f64, f64, f64)], elevation: f64| {
            let mut lp = LwPolyline::new();
            lp.elevation = elevation;
            lp.vertices = pts
                .iter()
                .map(|&(x, y, bulge)| LwVertex {
                    location: Vector2::new(x, y),
                    bulge,
                    start_width: 0.0,
                    end_width: 0.0,
                    vertex_id: 0,
                })
                .collect();
            lp
        };
        let rejected = |lp: &LwPolyline| {
            extract_lwpolyline_plane(lp, &Mat4::IDENTITY).is_none()
                && lwpolyline_bbox_xy(lp, &Mat4::IDENTITY).is_none()
        };
        // A NaN/Inf bulge names no arc. It must not degrade to the chord, whether it sits on
        // a drawn segment, on the closing segment, or on the unused trailing vertex.
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            for closed in [false, true] {
                for pts in [
                    [(0.0, 0.0, bad), (10.0, 0.0, 0.0), (10.0, 10.0, 0.0)],
                    [(0.0, 0.0, 0.0), (10.0, 0.0, 0.0), (10.0, 10.0, bad)],
                ] {
                    let mut lp = lw(&pts, 0.0);
                    lp.is_closed = closed;
                    assert!(rejected(&lp), "bulge {bad} closed={closed}");
                }
            }
        }
        // Same safe-coordinate ceiling as the loader probe.
        let beyond = MAX_SAFE_COORD * 10.0;
        assert!(rejected(&lw(&[(0.0, 0.0, 0.0), (beyond, 0.0, 0.0)], 0.0)));
        assert!(rejected(&lw(&[(0.0, f64::NAN, 0.0), (1.0, 0.0, 0.0)], 0.0)));
        assert!(rejected(&lw(&[(0.0, 0.0, 0.0), (1.0, 0.0, 0.0)], beyond)));
        let z = Vector3::UNIT_Z;
        assert!(!planar_bulge_polyline_is_valid(&z, 0.0, [([0.0; 3], f64::NAN)].into_iter()));
        assert!(planar_bulge_polyline_is_valid(&z, 0.0, std::iter::empty()));

        // Defined extremes stay: near-chord and near-full-circle bulges, far from the origin
        // and right at the safe ceiling.
        for bulge in [1e-12, -1e-12, 1.0, -1e6, 1e12] {
            let lp = lw(&[(0.0, 0.0, bulge), (10.0, 0.0, 0.0)], 0.0);
            assert!(extract_lwpolyline_plane(&lp, &Mat4::IDENTITY).is_some(), "{bulge}");
            assert!(lwpolyline_bbox_xy(&lp, &Mat4::IDENTITY).is_some(), "{bulge}");
        }
        let far = lw(&[(1e14, -1e14, 0.5), (1e14 + 10.0, -1e14, 0.0)], 1e14);
        let bb = lwpolyline_bbox_xy(&far, &Mat4::IDENTITY).expect("far polyline bbox");
        assert!(bb[0] >= 1e14 - 1.0 && bb[2] <= 1e14 + 11.0, "{bb:?}");
        let edge = lw(&[(-MAX_SAFE_COORD, 0.0, 0.0), (MAX_SAFE_COORD, 0.0, 0.0)], 0.0);
        assert!(extract_lwpolyline_plane(&edge, &Mat4::IDENTITY).is_some());
    }

    #[test]
    fn stored_z_is_validated_like_the_loader_probe() {
        use crate::geom2d::MAX_SAFE_COORD;
        use acadrust::entities::Vertex2D;
        let beyond = MAX_SAFE_COORD * 10.0;
        let undefined = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, beyond, -1e300];
        // Defined Z extremes, including a vertex Z that differs from the elevation.
        let defined = [0.0, 7.0, -1e14, MAX_SAFE_COORD, -MAX_SAFE_COORD];

        // POLYLINE2D: the plane reads only `elevation`, so the stored vertex Z used to be
        // invisible to extraction while the probe reported the entity invalid.
        let p2 = |bad_z: f64, at: usize, closed: bool| {
            let mut p = Polyline2D::new();
            p.flags.set_closed(closed);
            for (i, [x, y]) in [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0]].into_iter().enumerate() {
                let z = if i == at { bad_z } else { 0.0 };
                p.vertices.push(Vertex2D::new(Vector3::new(x, y, z)));
            }
            p
        };
        for z in undefined {
            for at in 0..3 {
                for closed in [false, true] {
                    let p = p2(z, at, closed);
                    assert!(!polyline2d_is_valid(&p), "z={z} at={at}");
                    assert!(extract_polyline2d_plane(&p, &Mat4::IDENTITY).is_none(), "z={z}");
                    assert!(polyline2d_bbox_xy(&p, &Mat4::IDENTITY).is_none(), "z={z}");
                }
            }
        }
        for z in defined {
            let p = p2(z, 1, true);
            assert!(polyline2d_is_valid(&p), "z={z}");
            let spec = extract_polyline2d_plane(&p, &Mat4::IDENTITY).expect("defined z");
            assert_eq!(spec.raw_vertices.len(), 3);
            // The plane still comes from the elevation: the stored Z never moves the XY.
            let bb = polyline2d_bbox_xy(&p, &Mat4::IDENTITY).expect("defined z bbox");
            for (got, want) in bb.into_iter().zip([0.0, 0.0, 10.0, 10.0]) {
                assert!((got - want).abs() < 1e-9, "z={z} {bb:?}");
            }
        }

        // LINE / POLYLINE3D: a plan transform multiplies Z by 0, so a finite out-of-range Z
        // survived the projected finiteness check.
        for z in undefined {
            let ln = Line::from_coords(0.0, 0.0, z, 30.0, 40.0, 0.0);
            assert!(!line_is_valid(&ln) && extract_line(&ln, &Mat4::IDENTITY).is_none(), "{z}");
            let mut p3 = Polyline3D::new();
            p3.vertices = vec![
                Vertex3DPolyline::new(Vector3::new(0.0, 0.0, 0.0)),
                Vertex3DPolyline::new(Vector3::new(30.0, 40.0, z)),
            ];
            assert!(!polyline3d_is_valid(&p3), "{z}");
            assert!(extract_polyline3d(&p3, &Mat4::IDENTITY).is_none(), "{z}");
            // LEADER: XY projection never reads Z at all, NaN included.
            let mut ld = Leader::new();
            ld.vertices = vec![Vector3::new(0.0, 0.0, z), Vector3::new(30.0, 40.0, 0.0)];
            assert!(!leader_is_valid(&ld), "{z}");
            assert!(extract_leader_polyline(&ld, &Mat4::IDENTITY).is_none(), "{z}");
        }
        for z in defined {
            let ln = Line::from_coords(0.0, 0.0, z, 30.0, 40.0, z);
            let ex = extract_line(&ln, &Mat4::IDENTITY).expect("defined line z");
            assert!((ex.length - 50.0).abs() < 1e-9, "{z}");
            let mut p3 = Polyline3D::new();
            p3.vertices = vec![
                Vertex3DPolyline::new(Vector3::new(0.0, 0.0, z)),
                Vertex3DPolyline::new(Vector3::new(30.0, 40.0, 0.0)),
            ];
            let ex = extract_polyline3d(&p3, &Mat4::IDENTITY).expect("defined poly3d z");
            assert!((ex.length - 50.0).abs() < 1e-9, "{z}");
            let mut ld = Leader::new();
            ld.vertices = vec![Vector3::new(0.0, 0.0, z), Vector3::new(30.0, 40.0, z)];
            let ex = extract_leader_polyline(&ld, &Mat4::IDENTITY).expect("defined leader z");
            assert!((ex.length - 50.0).abs() < 1e-9, "{z}");
        }
        // LWPOLYLINE stores no vertex Z; only its elevation carries one.
        let mut lp = LwPolyline::new();
        lp.vertices = vec![LwVertex {
            location: Vector2::new(0.0, 0.0),
            bulge: 0.0,
            start_width: 0.0,
            end_width: 0.0,
            vertex_id: 0,
        }];
        lp.elevation = MAX_SAFE_COORD;
        assert!(lwpolyline_is_valid(&lp));
        lp.elevation = beyond;
        assert!(!lwpolyline_is_valid(&lp));
    }

    #[test]
    fn undefined_ocs_normal_follows_one_rule_in_probe_and_extraction() {
        use acadrust::entities::Vertex2D;
        let lw = |normal: Vector3| {
            let mut lp = LwPolyline::new();
            lp.normal = normal;
            lp.is_closed = true;
            lp.vertices = [(0.0, 0.0, 0.5), (10.0, 0.0, 0.0), (10.0, 10.0, 0.0)]
                .into_iter()
                .map(|(x, y, bulge)| LwVertex {
                    location: Vector2::new(x, y),
                    bulge,
                    start_width: 0.0,
                    end_width: 0.0,
                    vertex_id: 0,
                })
                .collect();
            lp
        };
        let p2 = |normal: Vector3| {
            let mut p = Polyline2D::new();
            p.normal = normal;
            p.flags.set_closed(true);
            for [x, y] in [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0]] {
                p.vertices.push(Vertex2D::new(Vector3::new(x, y, 0.0)));
            }
            p
        };
        // The rule the probe reads must agree with every extractor on every input: a NaN/Inf
        // component used to pass the probe while `ocs_plane_matrix` dropped the entity.
        let agrees = |normal: Vector3| {
            let (l, p) = (lw(normal), p2(normal));
            let w = Mat4::IDENTITY;
            let at = [normal.x, normal.y, normal.z];
            let l_ok = lwpolyline_is_valid(&l);
            let p_ok = polyline2d_is_valid(&p);
            assert_eq!(l_ok, extract_lwpolyline_plane(&l, &w).is_some(), "{at:?}");
            assert_eq!(l_ok, lwpolyline_bbox_xy(&l, &w).is_some(), "{at:?}");
            assert_eq!(p_ok, extract_polyline2d_plane(&p, &w).is_some(), "{at:?}");
            assert_eq!(p_ok, polyline2d_bbox_xy(&p, &w).is_some(), "{at:?}");
            assert_eq!(l_ok, p_ok, "{at:?}");
            assert_eq!(l_ok, ocs_normal_is_defined(&normal), "{at:?}");
            assert_eq!(l_ok, ocs_plane_matrix(&w, normal, 0.0).is_some(), "{at:?}");
            l_ok
        };
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            for axis in 0..3 {
                let mut c = [0.0, 0.0, 1.0];
                c[axis] = bad;
                assert!(!agrees(Vector3::new(c[0], c[1], c[2])), "{bad} on axis {axis}");
            }
        }
        // Only the direction matters: flipped, tilted, huge, subnormal and zero-length normals
        // (the kernel-wide +Z default) stay defined and measurable.
        for n in [
            Vector3::new(0.0, 0.0, -1.0),
            Vector3::new(1.0, 0.0, 0.0),
            Vector3::new(1e300, -1e300, 1e300),
            Vector3::new(0.0, 0.0, f64::MAX),
            Vector3::new(0.0, 0.0, f64::MIN_POSITIVE),
            Vector3::new(0.0, 0.0, 0.0),
        ] {
            assert!(agrees(n), "{:?}", [n.x, n.y, n.z]);
        }
        // A huge normal names the same plane as its unit direction.
        let unit = lwpolyline_bbox_xy(&lw(Vector3::new(0.0, 0.0, -1.0)), &Mat4::IDENTITY);
        let huge = lwpolyline_bbox_xy(&lw(Vector3::new(0.0, 0.0, -f64::MAX)), &Mat4::IDENTITY);
        let (unit, huge) = (unit.expect("unit"), huge.expect("huge"));
        for (a, b) in unit.into_iter().zip(huge) {
            assert!((a - b).abs() < 1e-9, "{unit:?} {huge:?}");
        }
    }

    #[test]
    fn rule_guard_reads_each_item_once_and_matches_a_separate_all_scan() {
        use std::cell::Cell;
        let calls = Cell::new(0usize);
        let rule = |v: &i32| {
            calls.set(calls.get() + 1);
            *v >= 0
        };
        // A defined stream: every item is checked exactly once and the consumer sees all.
        assert_eq!(guarded(0..1000, rule, |it| Some(it.sum::<i32>())), Some(499_500));
        assert_eq!(calls.get(), 1000);
        // A rejection stops the scan at the offending item: no second pass, no tail scan.
        calls.set(0);
        assert_eq!(guarded([1, 2, -3, 4, 5].into_iter(), rule, |it| Some(it.count())), None);
        assert_eq!(calls.get(), 3);
        // Rejection at the first and at the last item; an empty stream stays defined.
        assert_eq!(guarded([-1, 2].into_iter(), rule, |it| Some(it.count())), None);
        assert_eq!(guarded([1, -2].into_iter(), rule, |it| Some(it.count())), None);
        assert_eq!(guarded(std::iter::empty::<i32>(), rule, |it| Some(it.count())), Some(0));
        // A consumer that succeeds after a prefix must not let the unread tail skip the rule.
        calls.set(0);
        assert_eq!(guarded([1, 2, 3, -4].into_iter(), rule, |it| it.next()), None);
        assert_eq!(calls.get(), 4);
        assert_eq!(guarded([1, 2, 3, 4].into_iter(), rule, |it| it.next()), Some(1));
        // The consumer's own failure wins without scanning further.
        calls.set(0);
        assert_eq!(guarded([1, -2, 3].into_iter(), rule, |_| None::<()>), None);
        assert_eq!(calls.get(), 0);
    }

    #[test]
    fn fused_rule_agrees_with_the_probe_at_every_rejection_position() {
        use crate::geom2d::MAX_SAFE_COORD;
        use acadrust::entities::Vertex2D;
        const N: usize = 1025;
        let w = Mat4::IDENTITY;
        let xy = |i: usize| (i as f64 * 0.5, (i % 7) as f64 - 3.0);
        let positions = [None, Some(0), Some(1), Some(N / 2), Some(N - 2), Some(N - 1)];
        let undefined = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, MAX_SAFE_COORD * 10.0];
        for at in positions {
            for bad in undefined {
                let pick = |i: usize, ok: f64| if Some(i) == at { bad } else { ok };
                // A non-finite value goes into the bulge, an out-of-range one into Y.
                let in_bulge = !bad.is_finite();
                for closed in [false, true] {
                    let mut lp = LwPolyline::new();
                    lp.is_closed = closed;
                    lp.vertices = (0..N)
                        .map(|i| {
                            let (x, y) = xy(i);
                            LwVertex {
                                location: Vector2::new(x, if in_bulge { y } else { pick(i, y) }),
                                bulge: if in_bulge { pick(i, 0.25) } else { 0.25 },
                                start_width: 0.0,
                                end_width: 0.0,
                                vertex_id: 0,
                            }
                        })
                        .collect();
                    let ok = lwpolyline_is_valid(&lp);
                    assert_eq!(ok, at.is_none(), "lw {at:?} {bad} closed={closed}");
                    assert_eq!(ok, extract_lwpolyline_plane(&lp, &w).is_some(), "lw {at:?}");
                    let bb = lwpolyline_bbox_xy(&lp, &w);
                    assert_eq!(ok, bb.is_some(), "lw bbox {at:?} {bad}");
                    if ok {
                        // The fused pass computes exactly the bbox of the unguarded traversal.
                        let plane = ocs_plane_matrix(&w, lp.normal, lp.elevation).unwrap();
                        let raw = lp.vertices.iter();
                        let raw = raw.map(|v| ([v.location.x, v.location.y], v.bulge));
                        assert_eq!(bb, bulge_poly_bbox_xy(raw, closed, &plane));
                        let spec = extract_lwpolyline_plane(&lp, &w).unwrap();
                        assert_eq!(spec.raw_vertices.len(), N);
                        assert_eq!(spec.raw_vertices[N - 1], ((xy(N - 1).0, xy(N - 1).1), 0.25));
                    }

                    let mut p2 = Polyline2D::new();
                    p2.flags.set_closed(closed);
                    for i in 0..N {
                        let (x, y) = xy(i);
                        p2.vertices.push(Vertex2D::new(Vector3::new(x, y, pick(i, 0.0))));
                    }
                    let ok = polyline2d_is_valid(&p2);
                    assert_eq!(ok, at.is_none(), "p2 {at:?} {bad} closed={closed}");
                    assert_eq!(ok, extract_polyline2d_plane(&p2, &w).is_some(), "p2 {at:?}");
                    assert_eq!(ok, polyline2d_bbox_xy(&p2, &w).is_some(), "p2 bbox {at:?}");
                }

                let mut p3 = Polyline3D::new();
                p3.vertices = (0..N)
                    .map(|i| {
                        let (x, y) = xy(i);
                        Vertex3DPolyline::new(Vector3::new(x, y, pick(i, 1.0)))
                    })
                    .collect();
                let ok = polyline3d_is_valid(&p3);
                assert_eq!(ok, at.is_none(), "p3 {at:?} {bad}");
                let ex = extract_polyline3d(&p3, &w);
                assert_eq!(ok, ex.is_some(), "p3 {at:?} {bad}");
                if let Some(ex) = ex {
                    assert_eq!(ex.points.len(), N);
                    assert_eq!(ex.points[N - 1], [xy(N - 1).0, xy(N - 1).1]);
                }

                let mut ld = Leader::new();
                ld.vertices = (0..N)
                    .map(|i| {
                        let (x, y) = xy(i);
                        Vector3::new(x, y, pick(i, 0.0))
                    })
                    .collect();
                let ok = leader_is_valid(&ld);
                assert_eq!(ok, at.is_none(), "leader {at:?} {bad}");
                assert_eq!(ok, extract_leader_polyline(&ld, &w).is_some(), "leader {at:?}");
            }
        }
        // Single-vertex planar polylines stay defined (bbox of one point, one raw vertex).
        let mut one = LwPolyline::new();
        one.vertices = vec![LwVertex {
            location: Vector2::new(3.0, 4.0),
            bulge: 0.0,
            start_width: 0.0,
            end_width: 0.0,
            vertex_id: 0,
        }];
        let bb = lwpolyline_bbox_xy(&one, &w).expect("single-vertex bbox");
        for (got, want) in bb.into_iter().zip([3.0, 4.0, 3.0, 4.0]) {
            assert!((got - want).abs() < 1e-12, "{bb:?}");
        }
        assert_eq!(extract_lwpolyline_plane(&one, &w).unwrap().raw_vertices.len(), 1);
        one.vertices[0].bulge = f64::NAN;
        assert!(lwpolyline_bbox_xy(&one, &w).is_none());
        assert!(extract_lwpolyline_plane(&one, &w).is_none());
    }

    #[test]
    fn extract_polyline3d_computes_closed_area_and_rejects_short_or_nan() {
        let mut p3 = Polyline3D::new();
        p3.flags = Polyline3DFlags {
            closed: true,
            ..Default::default()
        };
        p3.vertices = vec![
            Vertex3DPolyline::new(Vector3::new(0.0, 0.0, 1.0)),
            Vertex3DPolyline::new(Vector3::new(6.0, 0.0, 2.0)),
            Vertex3DPolyline::new(Vector3::new(6.0, 4.0, 3.0)),
            Vertex3DPolyline::new(Vector3::new(0.0, 4.0, 4.0)),
        ];

        let ex = extract_polyline3d(&p3, &Mat4::IDENTITY).expect("closed poly3d");
        assert!(ex.closed);
        assert!((ex.length - 20.0).abs() < 1e-9);
        assert!((ex.area - 24.0).abs() < 1e-9);
        assert_eq!(ex.bbox, [0.0, 0.0, 6.0, 4.0]);

        // Fewer than 2 vertices rejected.
        p3.vertices.truncate(1);
        assert!(extract_polyline3d(&p3, &Mat4::IDENTITY).is_none());

        // Non-finite vertex rejected.
        p3.vertices
            .push(Vertex3DPolyline::new(Vector3::new(f64::INFINITY, 0.0, 0.0)));
        assert!(extract_polyline3d(&p3, &Mat4::IDENTITY).is_none());
    }

    #[test]
    fn a_spline_frame_is_left_out_without_copying_other_polylines() {
        let vertex = |x: f64, flags: VertexFlags| {
            let mut v = Vertex2D::new(Vector3::new(x, 0.0, 0.0));
            v.flags = flags;
            v
        };
        let mut p = Polyline2D::new();
        p.vertices = vec![
            vertex(0.0, VertexFlags::EXTRA_VERTEX),
            vertex(1.0, VertexFlags::EXTRA_VERTEX),
        ];
        assert!(matches!(polyline2d_curve(&p), Cow::Borrowed(v) if v.len() == 2));
        // A frame alone, or beside a single fitted vertex, stays.
        p.vertices = vec![
            vertex(0.0, VertexFlags::SPLINE_CONTROL),
            vertex(9.0, VertexFlags::SPLINE_CONTROL),
            vertex(1.0, VertexFlags::SPLINE_VERTEX),
        ];
        assert_eq!(polyline2d_curve(&p).len(), 3);
        p.vertices.push(vertex(2.0, VertexFlags::SPLINE_VERTEX));
        let x: Vec<f64> = polyline2d_curve(&p).iter().map(|v| v.location.x).collect();
        assert_eq!(x, [1.0, 2.0]);
    }

    #[test]
    fn a_corrupt_hidden_frame_still_rejects_the_polyline() {
        let mut p2 = Polyline2D::new();
        let mut p3 = Polyline3D::new();
        for (x, flags) in [
            (f64::NAN, VertexFlags::SPLINE_CONTROL),
            (0.0, VertexFlags::SPLINE_VERTEX),
            (1.0, VertexFlags::SPLINE_VERTEX),
        ] {
            let mut v = Vertex2D::new(Vector3::new(x, 0.0, 0.0));
            v.flags = flags;
            p2.vertices.push(v);
            let mut v = Vertex3DPolyline::new(Vector3::new(x, 0.0, 0.0));
            v.flags = flags.bits().into();
            p3.vertices.push(v);
        }
        assert!(polyline2d_bbox_xy(&p2, &Mat4::IDENTITY).is_none());
        assert!(extract_polyline2d_plane(&p2, &Mat4::IDENTITY).is_none());
        assert!(extract_polyline3d(&p3, &Mat4::IDENTITY).is_none());
    }

    #[test]
    fn extract_leader_polyline_handles_normal_duplicate_and_degenerate_cases() {
        let mut ld = Leader::new();
        ld.vertices = vec![
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(0.0, 0.0, 0.0), // duplicate vertex
            Vector3::new(3.0, 4.0, 0.0),
        ];
        let ex = extract_leader_polyline(&ld, &Mat4::IDENTITY).expect("valid leader");
        assert_eq!(ex.points.len(), 3);
        assert!((ex.length - 5.0).abs() < 1e-9);
        assert_eq!(ex.bbox, [0.0, 0.0, 3.0, 4.0]);

        ld.vertices.truncate(1);
        assert!(extract_leader_polyline(&ld, &Mat4::IDENTITY).is_none());
    }
}
