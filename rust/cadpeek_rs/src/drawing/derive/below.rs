//! LINE, ARC and LWPOLYLINE objects with the extrusion (0,0,-1) lie in the XY plane too, seen from
//! below. By the arbitrary axis algorithm their object X axis is the X axis of the drawing reversed:
//! a point (x, y) of the object is (-x, y) in the drawing, an angle `a` is `PI - a`, and the way
//! round is reversed. A corner is worked out on the object seen from above, and the result is put
//! back into the coordinates of the side that it is drawn from. A LINE is stored in drawing
//! coordinates, so only its extrusion differs.
use acadrust::{entities::LwPolyline, EntityType, Vector3};
use std::f64::consts::{PI, TAU};

/// An angle of the object seen from the other side.
pub(super) fn turned_angle(a: f64) -> f64 {
    (PI - a).rem_euclid(TAU)
}

/// Mirrors the vertices at the Y axis. Applied twice, it gives back the same numbers.
pub(super) fn turn_vertices(p: &mut LwPolyline) {
    for v in &mut p.vertices {
        v.location.x = -v.location.x;
        v.bulge = -v.bulge;
    }
}

/// The object seen from above, or nothing for an object that is not drawn from below.
pub(super) fn from_above(e: &EntityType) -> Option<EntityType> {
    let below = -Vector3::UNIT_Z;
    let mut e = e.clone();
    match &mut e {
        EntityType::Line(l) if l.normal == below => l.normal = Vector3::UNIT_Z,
        EntityType::Arc(a) if a.normal == below => {
            a.center.x = -a.center.x;
            (a.start_angle, a.end_angle) = (turned_angle(a.end_angle), turned_angle(a.start_angle));
            a.normal = Vector3::UNIT_Z;
        }
        EntityType::LwPolyline(p) if p.normal == below => {
            turn_vertices(p);
            p.normal = Vector3::UNIT_Z;
        }
        _ => return None,
    }
    Some(e)
}

#[cfg(test)]
mod tests {
    use super::{from_above, turned_angle};
    use acadrust::{
        entities::{Arc, Line, LwVertex},
        EntityType, LwPolyline, Vector2, Vector3,
    };
    use std::f64::consts::PI;

    #[test]
    fn an_arc_seen_from_below_is_the_mirrored_arc_seen_from_above() {
        // Seen from below, OCS (3,4) is (-3,4) and the way from 0 to 90 degrees runs clockwise.
        let mut arc = Arc::from_center_radius_angles(Vector3::new(3., 4., 0.), 5., 0., 0.5 * PI);
        arc.normal = -Vector3::UNIT_Z;
        let Some(EntityType::Arc(up)) = from_above(&EntityType::Arc(arc.clone())) else { panic!("turned") };
        assert_eq!((up.center.x, up.center.y, up.radius, up.normal), (-3., 4., 5., Vector3::UNIT_Z));
        assert!((up.start_angle - 0.5 * PI).abs() < 1e-15 && (up.end_angle - PI).abs() < 1e-15, "{up:?}");
        // Both ends are the same points of the drawing.
        let end = |c: f64, a: f64, mirror: f64| [mirror * (c + 5. * a.cos()), 4. + 5. * a.sin()];
        let near = |p: [f64; 2], q: [f64; 2]| (p[0] - q[0]).hypot(p[1] - q[1]) < 1e-12;
        assert!(near(end(3., arc.end_angle, -1.), end(-3., up.start_angle, 1.)));
        assert!(near(end(3., arc.start_angle, -1.), end(-3., up.end_angle, 1.)));
        assert_eq!(turned_angle(turned_angle(0.25)), 0.25);
        arc.normal = Vector3::UNIT_Z;
        assert!(from_above(&EntityType::Arc(arc.clone())).is_none());
        arc.normal = Vector3::new(0., 0.6, -0.8);
        assert!(from_above(&EntityType::Arc(arc)).is_none(), "a tilted plane stays as it is");
    }

    #[test]
    fn a_polyline_and_a_line_seen_from_below() {
        let mut poly = LwPolyline::new();
        poly.vertices = vec![
            LwVertex::with_bulge(Vector2::new(1., 2.), 0.5),
            LwVertex::with_bulge(Vector2::new(-4., 6.), 0.),
        ];
        poly.normal = -Vector3::UNIT_Z;
        let Some(EntityType::LwPolyline(up)) = from_above(&EntityType::LwPolyline(poly.clone())) else {
            panic!("turned")
        };
        let seen = |p: &LwPolyline| p.vertices.iter().map(|v| (v.location.x, v.location.y, v.bulge)).collect::<Vec<_>>();
        assert_eq!(seen(&up), [(-1., 2., -0.5), (4., 6., -0.)]);
        assert_eq!(up.normal, Vector3::UNIT_Z);
        let mut back = up.clone();
        super::turn_vertices(&mut back);
        assert_eq!(seen(&back), seen(&poly));
        let mut line = Line::from_points(Vector3::new(1., 2., 0.), Vector3::new(3., 4., 0.));
        line.normal = -Vector3::UNIT_Z;
        let Some(EntityType::Line(up)) = from_above(&EntityType::Line(line.clone())) else { panic!("turned") };
        assert_eq!((up.start, up.end, up.normal), (line.start, line.end, Vector3::UNIT_Z));
    }
}
