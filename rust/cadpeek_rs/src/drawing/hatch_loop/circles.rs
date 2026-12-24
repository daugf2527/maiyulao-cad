//! Full circles have exact analytic nesting tests. A path made of half
//! circles must also retain any pick points that define that island.
use crate::CadError;
use acadrust::{
    entities::hatch::{BoundaryEdge, BoundaryPath},
    CadDocument, EntityType, Handle, Vector2,
};
use std::f64::consts::TAU;

#[derive(PartialEq, Eq)]
enum Nesting {
    Disjoint,
    Inside,
    Encloses,
}

#[derive(Clone, Copy)]
struct Ring {
    center: Vector2,
    radius: f64,
}

fn circle(doc: &CadDocument, h: Handle) -> Result<Ring, CadError> {
    let Some(EntityType::Circle(c)) = doc.get_entity(h) else {
        return Err(CadError::invalid_args("expected a circular support"));
    };
    if !(c.radius.is_finite() && c.radius > 0. && c.center.x.is_finite() && c.center.y.is_finite())
    {
        return Err(CadError::invalid_args("invalid circular support"));
    }
    Ok(Ring {
        center: Vector2::new(c.center.x, c.center.y),
        radius: c.radius,
    })
}

impl Ring {
    fn relation(self, other: Self) -> Result<Nesting, CadError> {
        let d = (self.center.x - other.center.x).hypot(self.center.y - other.center.y);
        if d.is_finite() && d > self.radius + other.radius {
            return Ok(Nesting::Disjoint);
        }
        if d < (self.radius - other.radius).abs() {
            return Ok(if self.radius < other.radius {
                Nesting::Inside
            } else {
                Nesting::Encloses
            });
        }
        Err(CadError::invalid_args(
            "touching or intersecting hatch circles",
        ))
    }

    fn contains(self, p: Vector2) -> bool {
        (self.center.x - p.x).hypot(self.center.y - p.y) < self.radius
    }
}

fn relocate(path: &mut BoundaryPath, a: Ring, b: Ring) -> Result<(), CadError> {
    match path.edges.as_mut_slice() {
        [BoundaryEdge::CircularArc(arc)]
            if arc.center == a.center
                && arc.radius == a.radius
                && (arc.end_angle - arc.start_angle).abs() == TAU =>
        {
            arc.center = b.center;
        }
        [BoundaryEdge::Polyline(p)] if p.is_closed => {
            let [u, v] = p.vertices.as_mut_slice() else {
                return Err(CadError::invalid_args("expected two semicircles"));
            };
            let sign = if u.x < v.x { -1. } else { 1. };
            if u.z.abs() != 1.
                || u.z != v.z
                || u.y != a.center.y
                || v.y != a.center.y
                || u.x != a.center.x + sign * a.radius
                || v.x != a.center.x - sign * a.radius
            {
                return Err(CadError::invalid_args("unverified semicircle support"));
            }
            u.x = b.center.x + sign * b.radius;
            v.x = b.center.x - sign * b.radius;
            u.y = b.center.y;
            v.y = b.center.y;
            if u.x == v.x {
                return Err(CadError::invalid_args("collapsed circle diameter"));
            }
        }
        _ => return Err(CadError::invalid_args("unverified circular loop")),
    }
    Ok(())
}

pub(super) fn update(
    original: &CadDocument,
    doc: &CadDocument,
    paths: &mut [BoundaryPath],
    seeds: &[Vector2],
) -> Result<(), CadError> {
    let mut rings: Vec<(Ring, Ring)> = Vec::new();
    for path in paths {
        let &[h] = path.boundary_handles.as_slice() else {
            return Err(CadError::invalid_args("expected one support per circle"));
        };
        let (a, b) = (circle(original, h)?, circle(doc, h)?);
        if a.radius != b.radius
            || (path.flags.is_derived() && seeds.iter().any(|s| a.contains(*s) != b.contains(*s)))
        {
            return Err(CadError::invalid_args(
                "circle radius or derived pick region changed",
            ));
        }
        for &(old, new) in &rings {
            if a.relation(old)? != b.relation(new)? {
                return Err(CadError::invalid_args("circle containment changed"));
            }
        }
        relocate(path, a, b)?;
        rings.push((a, b));
    }
    Ok(())
}
