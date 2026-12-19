//! Canonical single-source geometry extraction for conic entities:
//! `CIRCLE`, `ARC`, and `ELLIPSE`.
//!
//! Shared by `scene_ir` (`SceneEntity` bbox / sampled points / length / area) and
//! `rich_ir::normalize` (`RichPrimitive::Circle` / tessellated conic stroke polylines).

use crate::geom2d::coord_is_valid;
use crate::transform::{Mat4, ProjectedArc};
use acadrust::entities::{Arc, Circle, Ellipse};
use acadrust::EntityType;
use std::f64::consts::TAU;

/// Kind of CAD conic entity extracted into [`ExtractedConic`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConicKind {
    Circle,
    Arc,
    Ellipse,
}

/// Canonical 2D projected conic geometry shared between `scene_ir` and `rich_ir`.
#[derive(Debug, Clone, Copy)]
pub struct ExtractedConic {
    pub arc: ProjectedArc,
    pub bbox: [f64; 4],
    pub major_radius: f64,
    pub is_closed: bool,
    /// True when the projected conic is a closed circular loop (`|u| == |v|` and `u perp v`).
    pub is_uniform_circle: bool,
    /// Major-axis rotation in degrees for `ELLIPSE` (0.0 for `CIRCLE` and `ARC`).
    pub rotation_deg: f64,
}

fn finalize_conic(kind: ConicKind, arc: ProjectedArc) -> Option<ExtractedConic> {
    let (x0, y0, x1, y1) = arc.bbox()?;
    let bbox = [x0, y0, x1, y1];
    if !bbox.iter().all(|&v| coord_is_valid(v)) {
        return None;
    }
    let sx = arc.u.0.hypot(arc.u.1);
    let sy = arc.v.0.hypot(arc.v.1);
    let major_radius = sx.max(sy);
    let minor_radius = sx.min(sy);
    if !major_radius.is_finite() || major_radius <= 0.0 || !minor_radius.is_finite() {
        return None;
    }
    let is_closed = arc.full();
    let dot = arc.u.0 * arc.v.0 + arc.u.1 * arc.v.1;
    let is_uniform_circle = is_closed
        && (sx - sy).abs() <= 1e-6 * major_radius
        && dot.abs() <= 1e-6 * major_radius * major_radius;
    let rotation_deg = if kind == ConicKind::Ellipse {
        arc.u.1.atan2(arc.u.0).to_degrees()
    } else {
        0.0
    };
    Some(ExtractedConic {
        arc,
        bbox,
        major_radius,
        is_closed,
        is_uniform_circle,
        rotation_deg,
    })
}

/// Extract canonical 2D projected conic geometry for a `CIRCLE`.
pub fn extract_circle(ci: &Circle, world: &Mat4) -> Option<ExtractedConic> {
    if !ci.radius.is_finite() || ci.radius.abs() <= 0.0 {
        return None;
    }
    let arc = world.project_circle(ci.center, ci.radius, ci.normal, 0.0, TAU)?;
    finalize_conic(ConicKind::Circle, arc)
}

/// Extract canonical 2D projected conic geometry for an `ARC`.
pub fn extract_arc(ar: &Arc, world: &Mat4) -> Option<ExtractedConic> {
    if !ar.radius.is_finite()
        || ar.radius.abs() <= 0.0
        || !ar.start_angle.is_finite()
        || !ar.end_angle.is_finite()
    {
        return None;
    }
    let arc = world.project_circle(ar.center, ar.radius, ar.normal, ar.start_angle, ar.end_angle)?;
    finalize_conic(ConicKind::Arc, arc)
}

/// Extract canonical 2D projected conic geometry for an `ELLIPSE`.
pub fn extract_ellipse(el: &Ellipse, world: &Mat4) -> Option<ExtractedConic> {
    if !el.minor_axis_ratio.is_finite()
        || el.minor_axis_ratio.abs() <= 0.0
        || !el.start_parameter.is_finite()
        || !el.end_parameter.is_finite()
    {
        return None;
    }
    let arc = world.project_ellipse(el)?;
    finalize_conic(ConicKind::Ellipse, arc)
}

/// Dispatch helper for `EntityType::Circle | Arc | Ellipse`.
pub fn extract_conic(e: &EntityType, world: &Mat4) -> Option<ExtractedConic> {
    match e {
        EntityType::Circle(ci) => extract_circle(ci, world),
        EntityType::Arc(ar) => extract_arc(ar, world),
        EntityType::Ellipse(el) => extract_ellipse(el, world),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::types::Vector3;
    use std::f64::consts::FRAC_PI_2;

    #[test]
    fn extract_circle_normal_and_nonuniform_scale() {
        let mut ci = Circle::new();
        ci.center = Vector3::new(10.0, 20.0, 0.0);
        ci.radius = 5.0;

        let uniform = extract_circle(&ci, &Mat4::IDENTITY).expect("unit circle");
        assert!(uniform.is_closed);
        assert!(uniform.is_uniform_circle);
        assert!((uniform.major_radius - 5.0).abs() < 1e-9);
        assert_eq!(uniform.bbox, [5.0, 15.0, 15.0, 25.0]);
        assert_eq!(uniform.rotation_deg, 0.0);

        let stretched = extract_circle(&ci, &Mat4::scale(2.0, 1.0, 1.0)).expect("stretched");
        assert!(stretched.is_closed);
        assert!(!stretched.is_uniform_circle);
        assert!((stretched.major_radius - 10.0).abs() < 1e-9);
        let minor = stretched
            .arc
            .u
            .0
            .hypot(stretched.arc.u.1)
            .min(stretched.arc.v.0.hypot(stretched.arc.v.1));
        assert!((minor - 5.0).abs() < 1e-9);
        assert_eq!(stretched.bbox, [10.0, 15.0, 30.0, 25.0]);
    }

    #[test]
    fn extract_circle_and_arc_reject_zero_and_nonfinite_inputs() {
        let mut zero_c = Circle::new();
        zero_c.radius = 0.0;
        assert!(extract_circle(&zero_c, &Mat4::IDENTITY).is_none());

        let mut nan_c = Circle::new();
        nan_c.radius = f64::NAN;
        assert!(extract_circle(&nan_c, &Mat4::IDENTITY).is_none());

        let mut inf_center = Circle::new();
        inf_center.center = Vector3::new(f64::INFINITY, 0.0, 0.0);
        inf_center.radius = 5.0;
        assert!(extract_circle(&inf_center, &Mat4::IDENTITY).is_none());

        let mut bad_arc = Arc::new();
        bad_arc.radius = 5.0;
        bad_arc.start_angle = f64::NAN;
        bad_arc.end_angle = FRAC_PI_2;
        assert!(extract_arc(&bad_arc, &Mat4::IDENTITY).is_none());
    }

    #[test]
    fn extract_arc_flipped_ocs_normal_maps_center_and_quadrant() {
        let mut ar = Arc::new();
        ar.normal = Vector3::new(0.0, 0.0, -1.0);
        ar.center = Vector3::new(10.0, 0.0, 0.0);
        ar.radius = 4.0;
        ar.start_angle = 0.0;
        ar.end_angle = FRAC_PI_2;

        let ex = extract_arc(&ar, &Mat4::IDENTITY).expect("flipped ocs arc");
        assert!(!ex.is_closed);
        assert!(!ex.is_uniform_circle);
        // Under OCS normal (0, 0, -1), OCS +X maps to WCS -X, so center (10, 0) -> (-10, 0)
        // and arc from 0 to pi/2 sweeps from (-14, 0) to (-10, 4).
        assert!((ex.arc.center.0 - (-10.0)).abs() < 1e-9);
        assert!((ex.bbox[0] - (-14.0)).abs() < 1e-9);
        assert!((ex.bbox[2] - (-10.0)).abs() < 1e-9);
        assert!((ex.bbox[1] - 0.0).abs() < 1e-9);
        assert!((ex.bbox[3] - 4.0).abs() < 1e-9);
    }

    #[test]
    fn extract_ellipse_reports_rotation_and_rejects_degenerate_ratio() {
        let mut el = Ellipse::new();
        el.center = Vector3::new(0.0, 0.0, 0.0);
        el.major_axis = Vector3::new(0.0, 10.0, 0.0); // 90 deg
        el.minor_axis_ratio = 0.5;
        el.start_parameter = 0.0;
        el.end_parameter = TAU;

        let ex = extract_ellipse(&el, &Mat4::IDENTITY).expect("valid ellipse");
        assert!(ex.is_closed);
        assert!(!ex.is_uniform_circle);
        assert!((ex.rotation_deg - 90.0).abs() < 1e-9);
        assert!((ex.major_radius - 10.0).abs() < 1e-9);
        let minor = ex
            .arc
            .u
            .0
            .hypot(ex.arc.u.1)
            .min(ex.arc.v.0.hypot(ex.arc.v.1));
        assert!((minor - 5.0).abs() < 1e-9);

        el.minor_axis_ratio = 0.0;
        assert!(extract_ellipse(&el, &Mat4::IDENTITY).is_none());
    }
}
