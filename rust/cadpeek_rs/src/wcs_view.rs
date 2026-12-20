//! Canonical WCS-normalized geometry & annotation view for downstream domain analyzers.
//!
//! Architectural boundary (enforced by CI `[DOMAIN-NO-RAW-OCS]` gate):
//! Domain modules (`domains/mcad.rs`, `domains/aec_rooms.rs`, `domains/arrow_attr.rs`) MUST
//! obtain entity coordinates through this module instead of touching raw `acadrust` OCS fields
//! (`.insertion_point`, `.alignment_point`, `.text_middle_point`, `.start_angle`, `.end_angle`,
//! `.center`, `.first_corner`, etc.), eliminating `#12`-class OCS/WCS drift by construction.

use std::f64::consts::TAU;

use acadrust::entities::{
    Arc, AttributeEntity, Circle, DimensionBase, Leader, LwPolyline, MText, Polyline2D, Solid,
    Text, TextHorizontalAlignment, TextVerticalAlignment, Tolerance,
};
use acadrust::Vector3;

use crate::geometry_core::{
    attrib_anchor_wcs, dimension_text_middle_wcs, ocs_arc_point_wcs, ocs_arc_wcs_angles_xy,
};
use cad_kernel::curves::ArcStepPolicy;
use cad_kernel::transform::{ocs_to_wcs_2d, Mat4};

/// WCS-normalized circular arc view.
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
pub struct WcsArc {
    pub center: [f64; 2],
    pub radius: f64,
    pub sweep_rad: f64,
    pub start_pt: [f64; 2],
    pub end_pt: [f64; 2],
    /// Exact WCS `(start_angle, end_angle)` when `normal` is ±Z; `None` when tilted in 3D.
    pub wcs_angles: Option<(f64, f64)>,
}

/// Convert `TEXT` visual anchor (honoring horizontal/vertical alignment) from OCS to WCS.
#[inline]
pub fn text_visual_anchor_wcs(t: &Text) -> [f64; 2] {
    let ap_valid = t.alignment_point.filter(|ap| {
        ap.x.abs() > 1e-12
            || ap.y.abs() > 1e-12
            || (t.insertion_point.x.abs() <= 1e-12 && t.insertion_point.y.abs() <= 1e-12)
    });
    let pt = match t.horizontal_alignment {
        TextHorizontalAlignment::Center
        | TextHorizontalAlignment::Middle
        | TextHorizontalAlignment::Right => ap_valid.unwrap_or(t.insertion_point),
        TextHorizontalAlignment::Aligned | TextHorizontalAlignment::Fit => {
            if let Some(ap) = ap_valid {
                Vector3::new(
                    0.5 * (t.insertion_point.x + ap.x),
                    0.5 * (t.insertion_point.y + ap.y),
                    t.insertion_point.z,
                )
            } else {
                t.insertion_point
            }
        }
        _ => {
            if matches!(
                t.vertical_alignment,
                TextVerticalAlignment::Top | TextVerticalAlignment::Middle
            ) {
                ap_valid.unwrap_or(t.insertion_point)
            } else {
                t.insertion_point
            }
        }
    };
    let (wx, wy) = ocs_to_wcs_2d(t.normal, pt.x, pt.y, pt.z);
    [wx, wy]
}

/// Convert `TEXT` insertion point from OCS to WCS.
#[inline]
pub fn text_insertion_wcs(t: &Text) -> [f64; 2] {
    let (wx, wy) = ocs_to_wcs_2d(
        t.normal,
        t.insertion_point.x,
        t.insertion_point.y,
        t.insertion_point.z,
    );
    [wx, wy]
}

/// Convert `ATTRIB` visual anchor from OCS to WCS.
#[inline]
pub fn attrib_anchor_wcs_2d(att: &AttributeEntity) -> [f64; 2] {
    let (wx, wy) = attrib_anchor_wcs(att);
    [wx, wy]
}

/// Extract `MTEXT` insertion point (already WCS per DXF spec).
#[inline]
pub fn mtext_anchor_wcs(m: &MText) -> [f64; 2] {
    [m.insertion_point.x, m.insertion_point.y]
}

/// Extract `TOLERANCE` insertion point (already WCS per DXF spec).
#[inline]
pub fn tolerance_anchor_wcs(tol: &Tolerance) -> [f64; 2] {
    [tol.insertion_point.x, tol.insertion_point.y]
}

/// Convert `DIMENSION` `text_middle_point` from OCS to WCS.
#[inline]
pub fn dimension_text_middle_wcs_2d(base: &DimensionBase) -> Option<[f64; 2]> {
    dimension_text_middle_wcs(base).map(|(x, y)| [x, y])
}

/// Convert `CIRCLE` center from OCS to WCS and return `(center_wcs, abs_radius)`.
#[inline]
pub fn circle_wcs(c: &Circle) -> ([f64; 2], f64) {
    let (wx, wy) = ocs_to_wcs_2d(c.normal, c.center.x, c.center.y, c.center.z);
    ([wx, wy], c.radius.abs())
}

/// Convert `ARC` geometry from OCS to a [`WcsArc`].
#[inline]
pub fn arc_wcs(a: &Arc) -> WcsArc {
    let (cx, cy) = ocs_to_wcs_2d(a.normal, a.center.x, a.center.y, a.center.z);
    let r = a.radius.abs();
    let sweep_rad = (a.end_angle - a.start_angle).rem_euclid(TAU);
    let (sx, sy) = ocs_arc_point_wcs(a.normal, a.center, a.radius, a.start_angle);
    let (ex, ey) = ocs_arc_point_wcs(a.normal, a.center, a.radius, a.end_angle);
    let wcs_angles = ocs_arc_wcs_angles_xy(a.normal, a.start_angle, a.end_angle);
    WcsArc {
        center: [cx, cy],
        radius: r,
        sweep_rad,
        start_pt: [sx, sy],
        end_pt: [ex, ey],
        wcs_angles,
    }
}

/// Sample an `ARC` directly in WCS via single-matrix `Mat4::IDENTITY.project_circle`
/// (handles 3D tilted normals and full-circle sweeps with O(1) OCS matrix construction).
pub fn sample_arc_wcs(a: &Arc, min_steps: usize, max_steps: usize) -> Vec<[f64; 2]> {
    let (start, end) = if (a.end_angle - a.start_angle).rem_euclid(TAU) <= 1e-9 {
        (a.start_angle, a.start_angle + TAU)
    } else {
        (a.start_angle, a.end_angle)
    };
    let Some(arc) = Mat4::IDENTITY.project_circle(a.center, a.radius, a.normal, start, end) else {
        return Vec::new();
    };
    let lo = min_steps.max(1);
    let hi = max_steps.max(lo);
    let policy = ArcStepPolicy::MaxAngle {
        rad: std::f64::consts::PI / 12.0,
        min: lo,
        max: hi,
    };
    arc.sample(policy, true)
}

/// Project an `ARC` into a WCS polyline via `Mat4::IDENTITY.project_circle`
/// (immune to `tan(sweep / 4)` singularities as `sweep -> TAU` and full-circle arcs).
#[allow(dead_code)]
pub fn project_arc_poly_wcs(a: &Arc, steps: impl Fn(f64, f64) -> usize) -> Vec<[f64; 2]> {
    let Some(arc) =
        Mat4::IDENTITY.project_circle(a.center, a.radius, a.normal, a.start_angle, a.end_angle)
    else {
        return Vec::new();
    };
    let n = steps(arc.sweep.abs(), a.radius.abs()).max(1);
    arc.sample_with_steps(n, true)
}

/// Convert `LWPOLYLINE` vertices from OCS to WCS 2D points.
pub fn lwpolyline_vertices_wcs(lp: &LwPolyline) -> Vec<[f64; 2]> {
    lp.vertices
        .iter()
        .map(|v| {
            let (wx, wy) = ocs_to_wcs_2d(lp.normal, v.location.x, v.location.y, lp.elevation);
            [wx, wy]
        })
        .collect()
}

/// Convert `POLYLINE2D` vertices from OCS to WCS 2D points.
pub fn polyline2d_vertices_wcs(p2: &Polyline2D) -> Vec<[f64; 2]> {
    p2.vertices
        .iter()
        .map(|v| {
            let (wx, wy) = ocs_to_wcs_2d(p2.normal, v.location.x, v.location.y, p2.elevation);
            [wx, wy]
        })
        .collect()
}

/// Convert `SOLID` 4 corners from OCS to WCS (DXF `SOLID` corners live in entity OCS).
#[inline]
pub fn solid_corners_wcs(so: &Solid) -> [[f64; 2]; 4] {
    let c0 = ocs_to_wcs_2d(so.normal, so.first_corner.x, so.first_corner.y, so.first_corner.z);
    let c1 = ocs_to_wcs_2d(so.normal, so.second_corner.x, so.second_corner.y, so.second_corner.z);
    let c2 = ocs_to_wcs_2d(so.normal, so.third_corner.x, so.third_corner.y, so.third_corner.z);
    let c3 = ocs_to_wcs_2d(so.normal, so.fourth_corner.x, so.fourth_corner.y, so.fourth_corner.z);
    [[c0.0, c0.1], [c1.0, c1.1], [c2.0, c2.1], [c3.0, c3.1]]
}

/// Extract `LEADER` vertices (WCS per DXF spec).
pub fn leader_vertices_wcs(ld: &Leader) -> Vec<[f64; 2]> {
    ld.vertices.iter().map(|v| [v.x, v.y]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b1_project_arc_poly_wcs_survives_near_full_and_full_circle_without_tan_singularity() {
        for &(label, start_deg, end_deg) in &[
            ("near_full_359_99", 0.0_f64, 359.99_f64),
            ("near_full_359_9999", 10.0, 369.9999),
            ("exact_full_360", 0.0, 360.0),
            ("shifted_full_20_380", 20.0, 380.0),
        ] {
            let mut arc = Arc::new();
            arc.center = Vector3::new(100.0, -50.0, 0.0);
            arc.radius = 25.0;
            arc.start_angle = start_deg.to_radians();
            arc.end_angle = end_deg.to_radians();

            let pts = project_arc_poly_wcs(&arc, |sweep, _| ((sweep / 0.1).ceil() as usize).clamp(4, 128));
            assert!(
                pts.len() >= 60,
                "{label}: expected full tessellation, got {} points",
                pts.len()
            );
            for p in &pts {
                assert!(p[0].is_finite() && p[1].is_finite(), "{label}: non-finite {p:?}");
                let r = (p[0] - 100.0).hypot(p[1] + 50.0);
                assert!(
                    (r - 25.0).abs() < 1e-9,
                    "{label}: point {p:?} drifted off circle (r={r})"
                );
            }
            // Span must cover all four quadrants around center (100, -50)
            let xmin = pts.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min);
            let xmax = pts.iter().map(|p| p[0]).fold(f64::NEG_INFINITY, f64::max);
            let ymin = pts.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min);
            let ymax = pts.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max);
            assert!(xmin < 76.0 && xmax > 124.0 && ymin < -74.0 && ymax > -26.0, "{label}: dropped arc bbox=({xmin},{ymin},{xmax},{ymax})");
        }
    }

    #[test]
    fn b1_sample_arc_wcs_handles_flipped_and_tilted_normals_and_degenerate_full_circle() {
        let mut flipped = Arc::new();
        flipped.normal = Vector3::new(0.0, 0.0, -1.0);
        flipped.center = Vector3::new(10.0, 20.0, 5.0);
        flipped.radius = 8.0;
        flipped.start_angle = 0.0;
        flipped.end_angle = std::f64::consts::FRAC_PI_2;

        let pts = sample_arc_wcs(&flipped, 4, 24);
        assert_eq!(pts.len(), 7); // 90 / 15 = 6 steps -> 7 points
        // Under -Z normal, OCS (10+8, 20) -> WCS (-18, 20) and OCS (10, 20+8) -> WCS (-10, 28)
        assert!((pts[0][0] - (-18.0)).abs() < 1e-9 && (pts[0][1] - 20.0).abs() < 1e-9);
        assert!((pts[6][0] - (-10.0)).abs() < 1e-9 && (pts[6][1] - 28.0).abs() < 1e-9);

        // Degenerate start == end treated as full circle in sample_arc_wcs
        let mut full = Arc::new();
        full.center = Vector3::new(0.0, 0.0, 0.0);
        full.radius = 10.0;
        full.start_angle = 0.0;
        full.end_angle = 0.0;
        let full_pts = sample_arc_wcs(&full, 4, 24);
        assert_eq!(full_pts.len(), 25);
    }
}
