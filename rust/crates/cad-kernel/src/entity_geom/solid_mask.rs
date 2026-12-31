//! Canonical single-source geometry extraction for planar solid fills, masks, and 3D faces:
//! `SOLID`, `WIPEOUT`, and `3DFACE`.
//!
//! Shared by `scene_ir` (`SceneEntity` bbox / points / perimeter / area) and
//! `rich_ir::normalize` (`FilledContours` / `WipeoutMask` primitives).

use crate::geom2d::{bbox_from_points, contour_signed_area, coord_is_valid, polyline_perimeter};
use crate::transform::Mat4;
use acadrust::entities::{Face3D, Solid, Wipeout};
use acadrust::types::Vector3;

/// Canonical projected 2D polygon representation for filled/masked planar entities.
#[derive(Debug, Clone)]
pub struct ExtractedPolygon {
    pub points: Vec<[f64; 2]>,
    pub bbox: [f64; 4],
    pub perimeter: f64,
    pub area: f64,
}

/// Return the 4 OCS corner vertices of an AutoCAD `SOLID` in perimeter order.
///
/// AutoCAD stores `SOLID` corners in bow-tie order `(1, 2, 3, 4)` where corners 3 and 4
/// are swapped relative to a non-self-intersecting quad perimeter `(1, 2, 4, 3)`.
#[inline]
pub fn solid_perimeter_corners(so: &Solid) -> [Vector3; 4] {
    [
        so.first_corner,
        so.second_corner,
        so.fourth_corner,
        so.third_corner,
    ]
}

/// Extract canonical 2D polygon geometry for an AutoCAD `SOLID` entity.
///
/// Preserves the exact 4 bow-tie-unwound OCS corners projected through `world` so
/// `scene_ir` and `rich_ir` share identical coordinates, bounding boxes, and areas.
/// Returns `None` if any projected corner is non-finite or exceeds `MAX_SAFE_COORD`.
pub fn extract_solid(so: &Solid, world: &Mat4) -> Option<ExtractedPolygon> {
    if !so.normal.x.is_finite() || !so.normal.y.is_finite() || !so.normal.z.is_finite() {
        return None;
    }
    let raw = solid_perimeter_corners(so);
    let pts: Vec<[f64; 2]> = raw
        .iter()
        .map(|p| {
            let (wx, wy) = world.apply_ocs_xy(so.normal, p.x, p.y, p.z);
            [wx, wy]
        })
        .collect();
    let bbox = bbox_from_points(&pts)?;
    let perimeter = polyline_perimeter(&pts, true);
    let area = contour_signed_area(&pts).abs();
    if !perimeter.is_finite() || !area.is_finite() {
        return None;
    }
    Some(ExtractedPolygon {
        points: pts,
        bbox,
        perimeter,
        area,
    })
}

/// Extract canonical 2D mask boundary polygon for a `WIPEOUT` entity.
///
/// Requires at least 3 boundary vertices and all projected coordinates finite/valid.
pub fn extract_wipeout(w: &Wipeout, world: &Mat4) -> Option<ExtractedPolygon> {
    let verts = w.world_boundary_vertices();
    if verts.len() < 3 {
        return None;
    }
    let pts: Vec<[f64; 2]> = verts
        .iter()
        .map(|p| {
            let (wx, wy) = world.apply_xyz_xy(p.x, p.y, p.z);
            [wx, wy]
        })
        .collect();
    let bbox = bbox_from_points(&pts)?;
    let perimeter = polyline_perimeter(&pts, true);
    let area = contour_signed_area(&pts).abs();
    if !perimeter.is_finite() || !area.is_finite() {
        return None;
    }
    Some(ExtractedPolygon {
        points: pts,
        bbox,
        perimeter,
        area,
    })
}

/// Return the 4 WCS corner vertices of a `3DFACE` in perimeter order.
///
/// The face occupies all 4 corners regardless of `InvisibleEdgeFlags`, which only hide strokes.
#[inline]
pub fn extract_face3d_vertices(face: &Face3D) -> [Vector3; 4] {
    [
        face.first_corner,
        face.second_corner,
        face.third_corner,
        face.fourth_corner,
    ]
}

/// Visible WCS edges of a `3DFACE` in perimeter order, honoring `InvisibleEdgeFlags`.
///
/// Zero-length and non-finite edges are kept: each consumer applies its own rule after
/// projection (2D length, quantized deduplication, or 3D length).
pub fn extract_face3d_visible_edges(face: &Face3D) -> impl Iterator<Item = (Vector3, Vector3)> {
    let corners = extract_face3d_vertices(face);
    let invisible = [
        face.invisible_edges.is_first_invisible(),
        face.invisible_edges.is_second_invisible(),
        face.invisible_edges.is_third_invisible(),
        face.invisible_edges.is_fourth_invisible(),
    ];
    (0..4)
        .filter(move |&i| !invisible[i])
        .map(move |i| (corners[i], corners[(i + 1) % 4]))
}

/// Extract visible projected wireframe edges of a `3DFACE` entity under `world`,
/// honoring `InvisibleEdgeFlags` and rejecting non-finite or zero-length edges.
pub fn extract_face3d_edges(face: &Face3D, world: &Mat4) -> Vec<([f64; 2], [f64; 2])> {
    let project = |p: Vector3| {
        let (wx, wy) = world.apply_xyz_xy(p.x, p.y, p.z);
        (coord_is_valid(wx) && coord_is_valid(wy)).then_some([wx, wy])
    };
    extract_face3d_visible_edges(face)
        .filter_map(|(a, b)| Some((project(a)?, project(b)?)))
        .filter(|(a, b)| (b[0] - a[0]).hypot(b[1] - a[1]) > 1e-12)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{InvisibleEdgeFlags, Wipeout, WipeoutClipType};
    use acadrust::types::{Vector2, Vector3};

    #[test]
    fn extract_solid_unwinds_bowtie_and_computes_exact_metrics() {
        let so = Solid::new(
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(10.0, 0.0, 0.0),
            Vector3::new(0.0, 5.0, 0.0),
            Vector3::new(10.0, 5.0, 0.0),
        );

        let ex = extract_solid(&so, &Mat4::IDENTITY).expect("valid solid");
        assert_eq!(
            ex.points,
            vec![[0.0, 0.0], [10.0, 0.0], [10.0, 5.0], [0.0, 5.0]]
        );
        assert_eq!(ex.bbox, [0.0, 0.0, 10.0, 5.0]);
        assert!((ex.perimeter - 30.0).abs() < 1e-9);
        assert!((ex.area - 50.0).abs() < 1e-9);
    }

    #[test]
    fn extract_solid_handles_flipped_ocs_normal_and_triangle_duplicate_corner() {
        let mut so = Solid::new(
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(4.0, 0.0, 0.0),
            Vector3::new(0.0, 3.0, 0.0),
            Vector3::new(0.0, 3.0, 0.0), // triangle solid (duplicate 3rd/4th corner)
        );
        // Flipped OCS normal (0, 0, -1): arbitrary-axis rule flips OCS X -> WCS -X, keeps Y.
        so.normal = Vector3::new(0.0, 0.0, -1.0);

        let ex = extract_solid(&so, &Mat4::IDENTITY).expect("flipped triangle solid");
        assert_eq!(ex.points.len(), 4);
        assert!((ex.bbox[0] - (-4.0)).abs() < 1e-9);
        assert!((ex.bbox[2] - 0.0).abs() < 1e-9);
        assert!((ex.area - 6.0).abs() < 1e-9);
        assert!((ex.perimeter - 12.0).abs() < 1e-9);
        assert_eq!(ex.points[2], ex.points[3]);
    }

    #[test]
    fn extract_solid_rejects_nonfinite_corner_or_normal() {
        let so = Solid::new(
            Vector3::new(f64::NAN, 0.0, 0.0),
            Vector3::new(1.0, 0.0, 0.0),
            Vector3::new(0.0, 1.0, 0.0),
            Vector3::new(1.0, 1.0, 0.0),
        );
        assert!(extract_solid(&so, &Mat4::IDENTITY).is_none());

        let mut bad_norm = Solid::new(
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(1.0, 0.0, 0.0),
            Vector3::new(0.0, 1.0, 0.0),
            Vector3::new(1.0, 1.0, 0.0),
        );
        bad_norm.normal = Vector3::new(0.0, f64::INFINITY, 1.0);
        assert!(extract_solid(&bad_norm, &Mat4::IDENTITY).is_none());
    }

    #[test]
    fn extract_wipeout_projects_mask_and_rejects_degenerate_vertices() {
        let mut w = Wipeout::new();
        w.insertion_point = Vector3::new(10.0, 20.0, 0.0);
        w.u_vector = Vector3::new(10.0, 0.0, 0.0);
        w.v_vector = Vector3::new(0.0, 5.0, 0.0);
        w.size = Vector2::new(1.0, 1.0);
        w.clip_boundary_vertices = vec![
            Vector2::new(-0.5, -0.5),
            Vector2::new(0.5, -0.5),
            Vector2::new(0.5, 0.5),
            Vector2::new(-0.5, 0.5),
        ];

        let ex = extract_wipeout(&w, &Mat4::translation(5.0, -5.0, 0.0)).expect("valid wipeout");
        assert!(ex.points.len() >= 4);
        assert!(ex.area > 0.0);
        assert!(ex.perimeter > 0.0);

        // Non-finite transform / vertex should fail cleanly.
        w.insertion_point = Vector3::new(f64::INFINITY, 0.0, 0.0);
        assert!(extract_wipeout(&w, &Mat4::IDENTITY).is_none());

        // Fewer than 3 vertices should fail cleanly.
        let mut tiny = Wipeout::new();
        tiny.clip_boundary_vertices = vec![Vector2::new(0.0, 0.0), Vector2::new(1.0, 0.0)];
        tiny.size = Vector2::new(1.0, 1.0);
        tiny.u_vector = Vector3::new(1.0, 0.0, 0.0);
        tiny.v_vector = Vector3::new(0.0, 1.0, 0.0);
        tiny.clip_type = WipeoutClipType::Polygonal;
        assert!(extract_wipeout(&tiny, &Mat4::IDENTITY).is_none());
    }

    #[test]
    fn extract_face3d_edges_honors_invisible_flags_and_duplicate_corner() {
        let mut face = Face3D::new(
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(4.0, 0.0, 0.0),
            Vector3::new(0.0, 3.0, 0.0),
            Vector3::new(0.0, 3.0, 0.0), // degenerate 3rd->4th edge
        );
        face.invisible_edges = InvisibleEdgeFlags::SECOND;

        let edges = extract_face3d_edges(&face, &Mat4::IDENTITY);
        // Edge 0 (0->1) visible, Edge 1 (1->2) invisible, Edge 2 (2->3) zero-len skipped, Edge 3 (3->0) visible.
        assert_eq!(edges.len(), 2);
        assert_eq!(edges[0], ([0.0, 0.0], [4.0, 0.0]));
        assert_eq!(edges[1], ([0.0, 3.0], [0.0, 0.0]));
    }
}
