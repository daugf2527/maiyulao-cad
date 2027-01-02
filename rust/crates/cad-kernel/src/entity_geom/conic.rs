//! Canonical single-source geometry extraction for conic entities:
//! `CIRCLE`, `ARC`, and `ELLIPSE`.
//!
//! Shared by `scene_ir` (`SceneEntity` bbox / sampled points / length / area) and
//! `rich_ir::normalize` (`RichPrimitive::Circle` / tessellated conic stroke polylines).

use crate::geom2d::{coord_is_valid, xyz_is_valid};
use crate::transform::{ocs_normal_is_defined, Mat4, ProjectedArc};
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

#[inline]
fn vec3_is_valid(v: &acadrust::types::Vector3) -> bool {
    xyz_is_valid(v.x, v.y, v.z)
}

/// Defined-geometry rule for `CIRCLE`: center (Z included) and radius within the safe range,
/// and a defined OCS normal ([`ocs_normal_is_defined`]).
///
/// Single source shared with the loader probe (`entity_has_invalid_coords`). A plan
/// projection multiplies the center Z by `0`, so an out-of-range Z (`1e300`) would otherwise
/// be measured while the probe reports the entity as `invalid_coordinates`. The normal is the
/// plane the center and radius live in: a NaN/Inf component names no plane, and
/// [`crate::transform::normalize_ocs_normal`] would otherwise silently measure the circle on
/// `+Z`. This is the same rule `LWPOLYLINE`/`POLYLINE2D` apply to their normal.
#[inline]
pub fn circle_is_valid(ci: &Circle) -> bool {
    ocs_normal_is_defined(&ci.normal) && vec3_is_valid(&ci.center) && coord_is_valid(ci.radius)
}

/// Defined-geometry rule for `ARC`: [`circle_is_valid`]'s rule (normal included) plus finite
/// angles.
#[inline]
pub fn arc_is_valid(ar: &Arc) -> bool {
    ocs_normal_is_defined(&ar.normal)
        && vec3_is_valid(&ar.center)
        && coord_is_valid(ar.radius)
        && ar.start_angle.is_finite()
        && ar.end_angle.is_finite()
}

/// Defined-geometry rule for `ELLIPSE`: center and major axis (Z included), a defined normal,
/// a finite ratio and finite start/end parameters.
///
/// The parameters bound the sampled sweep exactly like an `ARC`'s angles, so a NaN/Inf one
/// names no curve; [`extract_ellipse`] rejects it, and the loader probe must count it as
/// `invalid_coordinates` instead of the entity vanishing from measurement unreported. The
/// normal spans the minor axis (`normal x major`), so a NaN/Inf one names no minor axis and is
/// rejected by the same [`ocs_normal_is_defined`] rule instead of falling back to `+Z`.
#[inline]
pub fn ellipse_is_valid(el: &Ellipse) -> bool {
    ocs_normal_is_defined(&el.normal)
        && vec3_is_valid(&el.center)
        && vec3_is_valid(&el.major_axis)
        && el.minor_axis_ratio.is_finite()
        && el.start_parameter.is_finite()
        && el.end_parameter.is_finite()
}

/// Extract canonical 2D projected conic geometry for a `CIRCLE`.
pub fn extract_circle(ci: &Circle, world: &Mat4) -> Option<ExtractedConic> {
    if !circle_is_valid(ci) || ci.radius.abs() <= 0.0 {
        return None;
    }
    let arc = world.project_circle(ci.center, ci.radius, ci.normal, 0.0, TAU)?;
    finalize_conic(ConicKind::Circle, arc)
}

/// Extract canonical 2D projected conic geometry for an `ARC`.
pub fn extract_arc(ar: &Arc, world: &Mat4) -> Option<ExtractedConic> {
    if !arc_is_valid(ar) || ar.radius.abs() <= 0.0 {
        return None;
    }
    let arc = world.project_circle(ar.center, ar.radius, ar.normal, ar.start_angle, ar.end_angle)?;
    finalize_conic(ConicKind::Arc, arc)
}

/// Extract canonical 2D projected conic geometry for an `ELLIPSE`.
pub fn extract_ellipse(el: &Ellipse, world: &Mat4) -> Option<ExtractedConic> {
    if !ellipse_is_valid(el) || el.minor_axis_ratio.abs() <= 0.0 {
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
    fn stored_center_z_is_validated_like_the_loader_probe() {
        use crate::geom2d::MAX_SAFE_COORD;
        // A plan transform multiplies Z by 0: a finite out-of-range Z survived projection.
        for z in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1e300, -MAX_SAFE_COORD * 10.0] {
            let mut ci = Circle::new();
            ci.center = Vector3::new(10.0, 10.0, z);
            ci.radius = 5.0;
            assert!(!circle_is_valid(&ci) && extract_circle(&ci, &Mat4::IDENTITY).is_none(), "{z}");

            let mut ar = Arc::new();
            ar.center = Vector3::new(10.0, 10.0, z);
            ar.radius = 5.0;
            ar.end_angle = FRAC_PI_2;
            assert!(!arc_is_valid(&ar) && extract_arc(&ar, &Mat4::IDENTITY).is_none(), "{z}");

            for bad_axis in [false, true] {
                let mut el = Ellipse::new();
                el.major_axis = Vector3::new(10.0, 0.0, if bad_axis { z } else { 0.0 });
                el.center = Vector3::new(0.0, 0.0, if bad_axis { 0.0 } else { z });
                el.minor_axis_ratio = 0.5;
                el.start_parameter = 0.0;
                el.end_parameter = TAU;
                assert!(!ellipse_is_valid(&el), "{z} axis={bad_axis}");
                assert!(extract_ellipse(&el, &Mat4::IDENTITY).is_none(), "{z} axis={bad_axis}");
            }
        }
        // Radius past the safe ceiling is undefined even though it is finite.
        let mut huge = Circle::new();
        huge.radius = MAX_SAFE_COORD * 10.0;
        assert!(!circle_is_valid(&huge) && extract_circle(&huge, &Mat4::IDENTITY).is_none());

        // Defined extremes stay measurable: Z at the ceiling and far from the drawing plane.
        for z in [MAX_SAFE_COORD, -MAX_SAFE_COORD, -1e14, 7.0] {
            let mut ci = Circle::new();
            ci.center = Vector3::new(10.0, 10.0, z);
            ci.radius = 5.0;
            let ex = extract_circle(&ci, &Mat4::IDENTITY).expect("defined circle z");
            assert!((ex.bbox[2] - ex.bbox[0] - 10.0).abs() < 1e-6, "{z} {:?}", ex.bbox);
            let mut ar = Arc::new();
            ar.center = Vector3::new(10.0, 10.0, z);
            ar.radius = 5.0;
            ar.end_angle = FRAC_PI_2;
            assert!(extract_arc(&ar, &Mat4::IDENTITY).is_some(), "{z}");
        }
    }

    #[test]
    fn ellipse_parameters_follow_one_rule_in_probe_and_extraction() {
        use std::f64::consts::PI;
        let el = |start: f64, end: f64| {
            let mut el = Ellipse::new();
            el.center = Vector3::new(5.0, 5.0, 0.0);
            el.major_axis = Vector3::new(10.0, 0.0, 0.0);
            el.minor_axis_ratio = 0.5;
            el.start_parameter = start;
            el.end_parameter = end;
            el
        };
        // A NaN/Inf parameter names no sweep: extraction always rejected it, and the rule the
        // loader probe reads must reject it too instead of the entity vanishing unreported.
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            for e in [el(bad, TAU), el(0.0, bad), el(bad, bad)] {
                assert!(!ellipse_is_valid(&e), "{bad}");
                assert!(extract_ellipse(&e, &Mat4::IDENTITY).is_none(), "{bad}");
                assert!(extract_conic(&EntityType::Ellipse(Box::new(e)), &Mat4::IDENTITY).is_none());
            }
        }
        // Defined sweeps stay: full, half, wrap-around (start > end), negative and far from 0.
        for (start, end) in [
            (0.0, TAU),
            (-FRAC_PI_2, FRAC_PI_2),
            (3.0 * FRAC_PI_2, FRAC_PI_2),
            (-100.0 * TAU, -100.0 * TAU + PI),
        ] {
            let e = el(start, end);
            assert!(ellipse_is_valid(&e), "{start}..{end}");
            let ex = extract_ellipse(&e, &Mat4::IDENTITY).expect("defined ellipse sweep");
            assert!((ex.major_radius - 10.0).abs() < 1e-9, "{start}..{end}");
            assert!(ex.bbox.iter().all(|v| v.is_finite()), "{start}..{end}");
        }
    }

    #[test]
    fn ocs_normal_follows_one_rule_for_conics_and_planar_polylines() {
        use crate::entity_geom::polyline::{lwpolyline_is_valid, polyline2d_is_valid};
        use acadrust::entities::{LwPolyline, Polyline2D};
        let circle = |n: Vector3| {
            let mut ci = Circle::new();
            ci.normal = n;
            ci.center = Vector3::new(3.0, 4.0, 0.0);
            ci.radius = 2.0;
            ci
        };
        let arc = |n: Vector3| {
            let mut ar = Arc::new();
            ar.normal = n;
            ar.center = Vector3::new(3.0, 4.0, 0.0);
            ar.radius = 2.0;
            ar.start_angle = 0.0;
            ar.end_angle = FRAC_PI_2;
            ar
        };
        let ellipse = |n: Vector3| {
            let mut el = Ellipse::new();
            el.normal = n;
            el.center = Vector3::new(3.0, 4.0, 0.0);
            el.major_axis = Vector3::new(10.0, 0.0, 0.0);
            el.minor_axis_ratio = 0.5;
            el.start_parameter = 0.0;
            el.end_parameter = TAU;
            el
        };
        let lw = |n: Vector3| {
            let mut lp = LwPolyline::new();
            lp.normal = n;
            lp
        };
        let p2 = |n: Vector3| {
            let mut p = Polyline2D::new();
            p.normal = n;
            p
        };
        // The rule the loader probe reads must agree with every conic extractor on every
        // normal, and with the rule the planar polylines already apply to theirs.
        let agrees = |n: Vector3| {
            let at = [n.x, n.y, n.z];
            let w = Mat4::IDENTITY;
            let ok = ocs_normal_is_defined(&n);
            let (ci, ar, el) = (circle(n), arc(n), ellipse(n));
            assert_eq!(circle_is_valid(&ci), ok, "circle {at:?}");
            assert_eq!(arc_is_valid(&ar), ok, "arc {at:?}");
            assert_eq!(ellipse_is_valid(&el), ok, "ellipse {at:?}");
            assert_eq!(extract_circle(&ci, &w).is_some(), ok, "circle {at:?}");
            assert_eq!(extract_arc(&ar, &w).is_some(), ok, "arc {at:?}");
            assert_eq!(extract_ellipse(&el, &w).is_some(), ok, "ellipse {at:?}");
            for e in [EntityType::Circle(ci), EntityType::Arc(ar), EntityType::Ellipse(Box::new(el))] {
                assert_eq!(extract_conic(&e, &w).is_some(), ok, "conic {at:?}");
            }
            assert_eq!(lwpolyline_is_valid(&lw(n)), ok, "lwpolyline {at:?}");
            assert_eq!(polyline2d_is_valid(&p2(n)), ok, "polyline2d {at:?}");
            ok
        };
        // A NaN/Inf component names no plane: normalize_ocs_normal used to fall back to +Z
        // and the conic was measured there while the polyline rule rejected the same normal.
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            for axis in 0..3 {
                let mut c = [0.0, 0.0, 1.0];
                c[axis] = bad;
                assert!(!agrees(Vector3::new(c[0], c[1], c[2])), "{bad} on axis {axis}");
            }
            assert!(!agrees(Vector3::new(bad, bad, bad)), "{bad} on every axis");
        }
        // Only the direction matters: flipped, tilted, huge, f64::MAX, smallest-normal and
        // zero-length (the DXF +Z default) normals stay defined and measurable.
        for n in [
            Vector3::new(0.0, 0.0, -1.0),
            Vector3::new(0.6, 0.0, 0.8),
            Vector3::new(1e300, -1e300, 1e300),
            Vector3::new(0.0, 0.0, f64::MAX),
            Vector3::new(0.0, 0.0, -f64::MAX),
            Vector3::new(0.0, 0.0, f64::MIN_POSITIVE),
            Vector3::new(0.0, 0.0, 0.0),
        ] {
            assert!(agrees(n), "{:?}", [n.x, n.y, n.z]);
        }
        // A huge normal names the same plane as its unit direction, and the zero-length
        // default is exactly +Z.
        let w = Mat4::IDENTITY;
        let pairs = [
            (Vector3::new(0.0, 0.0, -1.0), Vector3::new(0.0, 0.0, -f64::MAX)),
            (Vector3::new(0.0, 0.0, 1.0), Vector3::new(0.0, 0.0, 0.0)),
        ];
        let bbox_of = |n: Vector3| {
            let conics = [
                EntityType::Circle(circle(n)),
                EntityType::Arc(arc(n)),
                EntityType::Ellipse(Box::new(ellipse(n))),
            ];
            conics.map(|e| extract_conic(&e, &w).expect("defined conic").bbox)
        };
        for (unit, other) in pairs {
            for (a, b) in bbox_of(unit).into_iter().zip(bbox_of(other)) {
                for (x, y) in a.into_iter().zip(b) {
                    assert!((x - y).abs() < 1e-9, "{a:?} {b:?}");
                }
            }
        }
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
