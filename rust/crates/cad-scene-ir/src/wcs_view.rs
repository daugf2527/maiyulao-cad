//! Canonical WCS-normalized geometry & annotation view for downstream domain analyzers.
//!
//! Architectural boundary (enforced by CI `[DOMAIN-NO-RAW-OCS]` gate):
//! Domain modules (`domains/mcad.rs`, `domains/aec_rooms.rs`, `domains/arrow_attr.rs`) MUST
//! obtain entity coordinates through this module instead of touching raw `acadrust` OCS fields
//! (`.insertion_point`, `.alignment_point`, `.text_middle_point`, `.start_angle`, `.end_angle`,
//! `.center`, `.first_corner`, etc.), eliminating `#12`-class OCS/WCS drift by construction.

use acadrust::entities::{Arc, AttributeEntity, Text, TextHorizontalAlignment};

use crate::geometry_core::attrib_anchor_wcs;
use cad_kernel::transform::{ocs_to_wcs_2d, Mat4};

/// Convert `TEXT` visual anchor (honoring horizontal/vertical alignment) from OCS to WCS.
#[inline]
pub fn text_visual_anchor_wcs(t: &Text) -> [f64; 2] {
    // Fit and Aligned use the baseline midpoint for domain analysis. Other
    // alignments have the same anchor as query, inspect and rendering.
    if matches!(
        t.horizontal_alignment,
        TextHorizontalAlignment::Aligned | TextHorizontalAlignment::Fit
    ) {
        if let Some(ap) = t.alignment_point {
            let start = t.insertion_point;
            let (x, y) = ocs_to_wcs_2d(
                t.normal,
                0.5 * (start.x + ap.x),
                0.5 * (start.y + ap.y),
                start.z,
            );
            return [x, y];
        }
    }
    crate::text_anchor_ocs(t).into()
}

/// Convert `ATTRIB` visual anchor from OCS to WCS.
#[inline]
pub fn attrib_anchor_wcs_2d(att: &AttributeEntity) -> [f64; 2] {
    let (wx, wy) = attrib_anchor_wcs(att);
    [wx, wy]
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

#[cfg(test)]
mod tests {
    use acadrust::Vector3;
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
}
