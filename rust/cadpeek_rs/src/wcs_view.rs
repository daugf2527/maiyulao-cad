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
use cad_kernel::transform::ocs_to_wcs_2d;

/// WCS-normalized circular arc view.
#[derive(Debug, Clone, Copy)]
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

/// Sample an `ARC` directly in WCS via exact OCS→WCS evaluation (handles 3D tilted normals).
pub fn sample_arc_wcs(a: &Arc, min_steps: usize, max_steps: usize) -> Vec<[f64; 2]> {
    let r = a.radius.abs();
    let mut sweep = (a.end_angle - a.start_angle).rem_euclid(TAU);
    if sweep <= 1e-9 {
        sweep = TAU;
    }
    let n = ((sweep.to_degrees() / 15.0).ceil() as usize).clamp(min_steps.max(1), max_steps.max(1));
    let mut pts = Vec::with_capacity(n + 1);
    for k in 0..=n {
        let ang = a.start_angle + sweep * (k as f64) / (n as f64);
        let (px, py) = ocs_arc_point_wcs(a.normal, a.center, r, ang);
        pts.push([px, py]);
    }
    pts
}

/// Project an `ARC` into a WCS polyline via `curves::project_bulge_poly`.
pub fn project_arc_poly_wcs(a: &Arc, steps: impl Fn(f64, f64) -> usize) -> Vec<[f64; 2]> {
    let sweep = (a.end_angle - a.start_angle).rem_euclid(TAU);
    if sweep <= 0.0 {
        return Vec::new();
    }
    let end = |angle: f64| {
        [
            a.center.x + a.radius * angle.cos(),
            a.center.y + a.radius * angle.sin(),
        ]
    };
    let vertices = [
        (end(a.start_angle), (sweep * 0.25).tan()),
        (end(a.end_angle), 0.0),
    ];
    crate::curves::project_bulge_poly(
        vertices.into_iter(),
        false,
        a.center.z,
        a.normal,
        steps,
        |p| Some([p.x, p.y]),
    )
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
