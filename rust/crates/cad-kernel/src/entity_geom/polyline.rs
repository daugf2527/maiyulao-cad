//! Canonical single-source geometry extraction for linear & polyline entities:
//! `LINE`, `LWPOLYLINE`, `POLYLINE2D`, `POLYLINE3D`, and classic `LEADER`.
//!
//! Shared by `scene_ir` (`SceneEntity` bbox / points / length / area) and
//! `rich_ir::normalize` (stroke polylines, variable-width quads, and leader strokes).

use crate::curves::{bulge_poly_bbox_xy, visit_placed_bulge_poly_policy, ArcStepPolicy};
use crate::geom2d::{bbox_from_points, contour_signed_area, polyline_perimeter};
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

/// Build the canonical OCS-to-world plane transform for a planar entity with `(normal, elevation)`.
#[inline]
pub fn ocs_plane_matrix(world: &Mat4, normal: Vector3, elevation: f64) -> Option<Mat4> {
    if !normal.x.is_finite()
        || !normal.y.is_finite()
        || !normal.z.is_finite()
        || !elevation.is_finite()
    {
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
    if lp.vertices.is_empty() {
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
    if p2.vertices.is_empty() {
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
    if lp.vertices.is_empty() {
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
    if p2.vertices.is_empty() {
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
    if p3.vertices.len() < 2 {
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
    if ld.vertices.len() < 2 {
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
