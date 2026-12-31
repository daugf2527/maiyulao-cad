//! An open polyline may provide an entire chain, with one closing LINE.
//! When its endpoints are the line's actual endpoints, a transverse move
//! changes both ends of that chain. Interior picks remain read-only.
use super::super::{
    identity, lines,
    reconnect::{corners, shifted, validate_path, SupportChange},
};
use crate::{drawing::geometry::Span, CadError};
use acadrust::{
    entities::hatch::{BoundaryEdge, BoundaryPath},
    CadDocument, EntityType, Handle, Vector2, Vector3,
};
use geo::{kernels::RobustKernel, Kernel, Orientation};
use kurbo::{Line, Point, Vec2};

fn invalid() -> CadError {
    CadError::invalid_args("unverified closing LINE and open HATCH polyline")
}

struct Chain {
    handle: Handle,
    vertices: Vec<Point>,
    driver: Line,
}

fn chain(doc: &CadDocument, paths: &[BoundaryPath], target: Handle) -> Option<Chain> {
    let [path] = paths else { return None };
    let &[a, b] = path.boundary_handles.as_slice() else {
        return None;
    };
    let h = if a == target {
        b
    } else if b == target {
        a
    } else {
        return None;
    };
    let EntityType::LwPolyline(poly) = doc.get_entity(h)? else {
        return None;
    };
    let driver = identity::support(doc, target).ok()?;
    let [BoundaryEdge::Polyline(outline)] = path.edges.as_slice() else {
        return None;
    };
    if poly.is_closed
        || poly.vertices.len() < 3
        || poly.vertices.len() != outline.vertices.len()
        || poly.common.reactors.len() != 1
    {
        return None;
    }
    let vertices: Vec<_> = poly
        .vertices
        .iter()
        .map(|v| Point::new(v.location.x, v.location.y))
        .collect();
    let ends = identity::edge(vertices[0], *vertices.last()?);
    (ends == identity::edge(driver.p0, driver.p1)).then_some(Chain {
        handle: h,
        vertices,
        driver,
    })
}

pub(in crate::drawing::hatch_loop) fn matches(
    doc: &CadDocument,
    paths: &[BoundaryPath],
    target: Handle,
) -> bool {
    chain(doc, paths, target).is_some()
}

// The saved ring may start anywhere and run in either direction. Match
// vertices bijectively before comparing cyclic order. A neighbouring
// representable value is legal only on the HATCH, never on the join
// between the two physical entities.
fn bind(vertices: &[Point], picks: &[Point]) -> Result<Vec<usize>, CadError> {
    let n = vertices.len();
    if n != picks.len() || n < 3 {
        return Err(invalid());
    }
    crate::drawing::path::check_pairs(n, n).map_err(CadError::invalid_args)?;
    let mut slots = Vec::new();
    for &v in vertices {
        let mut hits = picks
            .iter()
            .enumerate()
            .filter(|&(_, &p)| identity::adjacent(v, p));
        let (i, _) = hits.next().ok_or_else(invalid)?;
        if hits.next().is_some() {
            return Err(invalid());
        }
        slots.push(i);
    }
    if !lines::pairs(&slots).all(|(&i, &j)| (i + 1) % n == j)
        && !lines::pairs(&slots).all(|(&i, &j)| (j + 1) % n == i)
    {
        return Err(invalid());
    }
    Ok(slots)
}

struct Ring {
    chain: Chain,
    picks: Vec<Point>,
    slots: Vec<usize>,
}

fn read(doc: &CadDocument, id: Handle, target: Handle) -> Result<Ring, CadError> {
    let Some(EntityType::Hatch(fill)) = doc.get_entity(id) else {
        return Err(invalid());
    };
    let chain = chain(doc, &fill.paths, target).ok_or_else(invalid)?;
    let path = &fill.paths[0];
    validate_path(path)?;
    let Some(EntityType::LwPolyline(poly)) = doc.get_entity(chain.handle) else {
        return Err(invalid());
    };
    if !path.is_polyline()
        || poly.common.reactors != [id]
        || poly.normal != Vector3::UNIT_Z
        || poly.elevation != 0.
        || poly.thickness != 0.
        || poly.constant_width != 0.
        || poly
            .vertices
            .iter()
            .any(|v| v.bulge != 0. || v.start_width != 0. || v.end_width != 0.)
    {
        return Err(invalid());
    }
    let picks = lines::vertices(path)?;
    let slots = bind(&chain.vertices, &picks)?;
    let (outline, saved) = (lines::polygon(&chain.vertices)?, lines::polygon(&picks)?);
    identity::validate_seeds(Some(&outline), &saved, &fill.seed_points, true)?;
    Ok(Ring {
        chain,
        picks,
        slots,
    })
}

pub(in crate::drawing::hatch_loop) fn verify(
    doc: &CadDocument,
    id: Handle,
    target: Handle,
) -> Result<(), CadError> {
    read(doc, id, target).map(|_| ())
}

// Solve in polyline order. Precision loss on the return leg would
// change which endpoints coincide on the next save, so prove the
// inverse against the changed supports before publishing either end.
fn positions(points: &[Point], delta: [f64; 2]) -> Result<[Point; 2], CadError> {
    let last = points.len() - 1;
    let wall = Line::new(points[0], points[last]);
    let side = |a: usize, b: usize| Span {
        chord: Line::new(points[a], points[b]),
        arc: None,
    };
    let prev = side(1, 0);
    let next = side(last, last - 1);
    let parallel = |d: Vec2| {
        RobustKernel::orient2d([0., 0.].into(), [d.x, d.y].into(), delta.into())
            == Orientation::Collinear
    };
    if parallel(wall.p1 - wall.p0) {
        return Err(invalid());
    }
    if parallel(prev.chord.p1 - prev.chord.p0) && parallel(next.chord.p1 - next.chord.p0) {
        let v = Vec2::new(delta[0], delta[1]);
        return Ok([shifted(wall.p0, v)?, shifted(wall.p1, v)?]);
    }
    corners(wall, prev, next, delta)
}

fn slide(
    points: &mut [Point],
    slots: [usize; 2],
    ends: [Point; 2],
    seeds: &[Vector2],
) -> Result<(), CadError> {
    let before = lines::polygon(points)?;
    let original = points.to_vec();
    for (i, p) in slots.into_iter().zip(ends) {
        points[i] = p;
    }
    for ((a, b), (u, v)) in lines::pairs(&original).zip(lines::pairs(points)) {
        let d = (*b - *a).dot(*v - *u);
        if !d.is_finite() || d <= 0. {
            return Err(invalid());
        }
    }
    identity::validate_region(&before, &lines::polygon(points)?, seeds)
}

pub(in crate::drawing::hatch_loop) fn reconnect(
    doc: &mut CadDocument,
    id: Handle,
    target: Handle,
    delta: [f64; 2],
) -> Result<Vec<(Handle, SupportChange)>, CadError> {
    let Ring {
        mut chain,
        mut picks,
        slots,
    } = read(doc, id, target)?;
    let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(id) else {
        return Err(invalid());
    };
    let last = chain.vertices.len() - 1;
    let old = [chain.vertices[0], chain.vertices[last]];
    let new = positions(&chain.vertices, delta)?;
    slide(&mut chain.vertices, [0, last], new, &fill.seed_points)?;
    if positions(&chain.vertices, [-delta[0], -delta[1]])? != old {
        return Err(invalid());
    }
    let mut saved = new;
    for (i, j) in [slots[0], slots[last]].into_iter().enumerate() {
        let p = picks[j];
        if p != old[i] {
            let offset = new[i] - old[i];
            saved[i] = shifted(p, offset)?;
            if saved[i] - offset != p {
                return Err(invalid());
            }
        }
    }
    slide(
        &mut picks,
        [slots[0], slots[last]],
        saved,
        &fill.seed_points,
    )?;
    if bind(&chain.vertices, &picks)? != slots {
        return Err(invalid());
    }
    let [BoundaryEdge::Polyline(poly)] = fill.paths[0].edges.as_mut_slice() else {
        return Err(invalid());
    };
    for i in [slots[0], slots[last]] {
        poly.vertices[i].x = picks[i].x;
        poly.vertices[i].y = picks[i].y;
    }
    fill.common.raw_record = None;
    let mut driver = Line::new(new[0], new[1]);
    if chain.driver.p0 == old[1] {
        driver = driver.reversed();
    }
    Ok(vec![
        (target, SupportChange::Straight(driver)),
        (
            chain.handle,
            SupportChange::PolylineEnds {
                first: chain.vertices[0],
                last: chain.vertices[last],
            },
        ),
    ])
}
