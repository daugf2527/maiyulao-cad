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
use acadrust::entities::{Leader, Line, LwPolyline, Polyline2D, Polyline3D};
use acadrust::types::Vector3;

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
    ocs_normal_is_defined(normal)
        && coord_is_valid(elevation)
        && vertices.all(|([x, y, z], bulge)| xyz_is_valid(x, y, z) && bulge.is_finite())
}

/// Whether an OCS extrusion `normal` names a direction the arbitrary-axis algorithm can use:
/// every component finite.
///
/// Only the direction matters, so a finite magnitude is never range-checked:
/// [`crate::transform::normalize_ocs_normal`] rescales huge components before normalizing, and a
/// zero-length normal takes the kernel-wide `+Z` default. A NaN/Inf component names no
/// direction at all. Single source for [`ocs_plane_matrix`] and the planar polyline rules.
#[inline]
pub fn ocs_normal_is_defined(normal: &Vector3) -> bool {
    normal.x.is_finite() && normal.y.is_finite() && normal.z.is_finite()
}

/// Defined-geometry rule for `LWPOLYLINE` (2D vertices: no stored Z), its normal included.
///
/// Single source shared with the loader probe (`entity_has_invalid_coords`).
#[inline]
pub fn lwpolyline_is_valid(lp: &LwPolyline) -> bool {
    planar_bulge_polyline_is_valid(
        &lp.normal,
        lp.elevation,
        lp.vertices.iter().map(|v| ([v.location.x, v.location.y, 0.0], v.bulge)),
    )
}

/// Defined-geometry rule for `POLYLINE2D`, including its normal and each vertex's stored Z.
///
/// Single source shared with the loader probe (`entity_has_invalid_coords`).
#[inline]
pub fn polyline2d_is_valid(p2: &Polyline2D) -> bool {
    planar_bulge_polyline_is_valid(
        &p2.normal,
        p2.elevation,
        p2.vertices.iter().map(|v| ([v.location.x, v.location.y, v.location.z], v.bulge)),
    )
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
    if lp.vertices.is_empty() || !lwpolyline_is_valid(lp) {
        return None;
    }
    let plane = ocs_plane_matrix(world, lp.normal, lp.elevation)?;
    bulge_poly_bbox_xy(
        lp.vertices.iter().map(|v| ([v.location.x, v.location.y], v.bulge)),
        lp.is_closed,
        &plane,
    )
}

/// Zero-allocation exact analytic XY bounding box `[xmin, ymin, xmax, ymax]` for a `POLYLINE2D`
/// (including exact circular bulge arc extrema) under `world`.
pub fn polyline2d_bbox_xy(p2: &Polyline2D, world: &Mat4) -> Option<[f64; 4]> {
    if p2.vertices.is_empty() || !polyline2d_is_valid(p2) {
        return None;
    }
    let plane = ocs_plane_matrix(world, p2.normal, p2.elevation)?;
    bulge_poly_bbox_xy(
        p2.vertices.iter().map(|v| ([v.location.x, v.location.y], v.bulge)),
        p2.flags.is_closed(),
        &plane,
    )
}

/// Extract canonical planar OCS specification for an `LWPOLYLINE`.
pub fn extract_lwpolyline_plane(lp: &LwPolyline, world: &Mat4) -> Option<PlanarPolylineSpec> {
    if lp.vertices.is_empty() || !lwpolyline_is_valid(lp) {
        return None;
    }
    let plane = ocs_plane_matrix(world, lp.normal, lp.elevation)?;
    let raw_vertices: Vec<((f64, f64), f64)> = lp
        .vertices
        .iter()
        .map(|v| ((v.location.x, v.location.y), v.bulge))
        .collect();
    Some(PlanarPolylineSpec {
        raw_vertices,
        closed: lp.is_closed,
        plane,
    })
}

/// Extract canonical planar OCS specification for a `POLYLINE2D`.
pub fn extract_polyline2d_plane(p2: &Polyline2D, world: &Mat4) -> Option<PlanarPolylineSpec> {
    if p2.vertices.is_empty() || !polyline2d_is_valid(p2) {
        return None;
    }
    let plane = ocs_plane_matrix(world, p2.normal, p2.elevation)?;
    let raw_vertices: Vec<((f64, f64), f64)> = p2
        .vertices
        .iter()
        .map(|v| ((v.location.x, v.location.y), v.bulge))
        .collect();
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

/// Extract canonical 2D projected `POLYLINE3D` geometry under `world`.
pub fn extract_polyline3d(p3: &Polyline3D, world: &Mat4) -> Option<ExtractedPolyline> {
    if p3.vertices.len() < 2 || !polyline3d_is_valid(p3) {
        return None;
    }
    let pts: Vec<[f64; 2]> = p3
        .vertices
        .iter()
        .map(|v| {
            let (wx, wy) = world.apply_xyz_xy(v.position.x, v.position.y, v.position.z);
            [wx, wy]
        })
        .collect();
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
    if ld.vertices.len() < 2 || !leader_is_valid(ld) {
        return None;
    }
    let pts: Vec<[f64; 2]> = ld
        .vertices
        .iter()
        .map(|v| {
            let (wx, wy) = world.apply_xy(v.x, v.y);
            [wx, wy]
        })
        .collect();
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
