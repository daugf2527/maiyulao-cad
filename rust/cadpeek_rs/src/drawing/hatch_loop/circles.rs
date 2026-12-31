//! Full circles have exact analytic nesting tests. A path made of half
//! circles must also retain any pick points that define that island.
use crate::CadError;
use acadrust::{
    entities::hatch::{BoundaryEdge, BoundaryPath, BoundaryPathFlags},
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
pub(super) struct Ring {
    center: Vector2,
    radius: f64,
}

pub(super) fn circle(doc: &CadDocument, h: Handle) -> Result<Ring, CadError> {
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

// Picked polylines store their endpoints independently of the source circle.
// Require the exact extremum or an adjacent representable coordinate, on
// the correct side of the center, before and after the move.
fn translate_extremum(x: f64, sign: f64, a: Ring, b: Ring, picked: bool) -> Result<f64, CadError> {
    let valid = |v: f64, ring: Ring| {
        let edge = ring.center.x + sign * ring.radius;
        v.is_finite()
            && edge.is_finite()
            && (v - ring.center.x) * sign > 0.
            && (edge - ring.center.x) * sign > 0.
            && (v == edge || (picked && (edge.next_down()..=edge.next_up()).contains(&v)))
    };
    if !valid(x, a) {
        return Err(CadError::invalid_args("unverified semicircle support"));
    }
    if a.center.x == b.center.x && a.radius == b.radius {
        return Ok(x);
    }
    let moved = if x == a.center.x + sign * a.radius || a.radius != b.radius {
        b.center.x + sign * b.radius
    } else {
        b.center.x + (x - a.center.x)
    };
    if !valid(moved, b) {
        return Err(CadError::invalid_args("unverified moved semicircle"));
    }
    Ok(moved)
}

pub(super) fn relocate(path: &mut BoundaryPath, a: Ring, b: Ring) -> Result<(), CadError> {
    match path.edges.as_mut_slice() {
        [BoundaryEdge::CircularArc(arc)]
            if arc.center == a.center
                && arc.radius == a.radius
                && (arc.end_angle - arc.start_angle).abs() == TAU =>
        {
            arc.center = b.center;
            arc.radius = b.radius;
        }
        [BoundaryEdge::Polyline(p)] if p.is_closed => {
            let [u, v] = p.vertices.as_mut_slice() else {
                return Err(CadError::invalid_args("expected two semicircles"));
            };
            let sign = if u.x < v.x { -1. } else { 1. };
            if u.z.abs() != 1. || u.z != v.z || u.y != a.center.y || v.y != a.center.y {
                return Err(CadError::invalid_args("unverified semicircle support"));
            }
            let picked = path.flags.is_derived() && path.flags.is_external();
            let ux = translate_extremum(u.x, sign, a, b, picked)?;
            let vx = translate_extremum(v.x, -sign, a, b, picked)?;
            if a.center != b.center || a.radius != b.radius {
                u.x = ux;
                v.x = vx;
                u.y = b.center.y;
                v.y = b.center.y;
            }
        }
        _ => return Err(CadError::invalid_args("unverified circular loop")),
    }
    Ok(())
}

// Only independent, picked islands can carry a displaced seed. The order
// of the picked points is independent of the order of the boundary paths.
fn carry_displaced_picks(rings: &[(Ring, Ring)], seeds: &mut [Vector2]) -> Result<(), CadError> {
    let mut assigned = std::collections::BTreeSet::new();
    if rings.len() != seeds.len() {
        return Err(CadError::invalid_args("expected one pick per hatch island"));
    }
    // Both sets of circles were proved pairwise disjoint. A strict interior
    // point therefore has at most one owner before and after translation.
    for seed in seeds {
        let Some((index, &(a, b))) = rings
            .iter()
            .enumerate()
            .find(|(_, (a, _))| a.contains(*seed))
        else {
            return Err(CadError::invalid_args("unowned hatch pick point"));
        };
        if !assigned.insert(index) {
            return Err(CadError::invalid_args("ambiguous hatch pick ownership"));
        }
        if !b.contains(*seed) {
            *seed = Vector2::new(
                b.center.x + (seed.x - a.center.x),
                b.center.y + (seed.y - a.center.y),
            );
            if !b.contains(*seed) {
                return Err(CadError::invalid_args(
                    "translated pick outside hatch island",
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn update(
    original: &CadDocument,
    doc: &CadDocument,
    paths: &mut [BoundaryPath],
    seeds: &mut [Vector2],
) -> Result<(), CadError> {
    let mut rings: Vec<(Ring, Ring)> = Vec::new();
    let mut independent = true;
    let mut displaced = false;
    let allowed = BoundaryPathFlags::EXTERNAL.bits()
        | BoundaryPathFlags::DERIVED.bits()
        | BoundaryPathFlags::POLYLINE.bits()
        | BoundaryPathFlags::OUTERMOST.bits();
    for path in paths {
        let &[h] = path.boundary_handles.as_slice() else {
            return Err(CadError::invalid_args("expected one support per circle"));
        };
        let (a, b) = (circle(original, h)?, circle(doc, h)?);
        if a.radius != b.radius {
            return Err(CadError::invalid_args("circle radius changed"));
        }
        independent &= path.flags.is_derived()
            && path.flags.is_external()
            && path.flags.bits() & !allowed == 0;
        displaced |=
            path.flags.is_derived() && seeds.iter().any(|s| a.contains(*s) != b.contains(*s));
        for &(old, new) in &rings {
            let original_relation = a.relation(old)?;
            if original_relation != b.relation(new)? {
                return Err(CadError::invalid_args("circle containment changed"));
            }
            independent &= original_relation == Nesting::Disjoint;
        }
        relocate(path, a, b)?;
        rings.push((a, b));
    }
    if displaced {
        if !independent {
            return Err(CadError::invalid_args("derived pick region changed"));
        }
        carry_displaced_picks(&rings, seeds)?;
    }
    Ok(())
}
