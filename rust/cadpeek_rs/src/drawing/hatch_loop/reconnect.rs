//! Reconnect intersects the offset driver with its adjacent supports by
//! default. Explicit stretch translates both shared vertices, allowing
//! neighbours to rotate about their opposite endpoints.
mod contacts;
mod nested;
mod textbox;
use super::{
    clipped::Coverage,
    identity::{ordered, region, validate_region},
    repartition::segments,
};
use crate::drawing::geometry::{corner, Span};
use crate::{drawing::geometry, CadError};
use acadrust::{
    entities::hatch::{BoundaryEdge, BoundaryPath, BoundaryPathFlags as Flags},
    CadDocument, EntityType, Handle, Vector2,
};
use geo::{kernels::RobustKernel, Intersects, Kernel, Orientation, Polygon, Relate};
use kurbo::{Line, Point, Vec2};
use std::collections::{BTreeMap, BTreeSet};

fn invalid(message: &'static str) -> CadError {
    CadError::invalid_args(message)
}

pub(in crate::drawing) fn validate_path(path: &BoundaryPath) -> Result<(), CadError> {
    let allowed = Flags::EXTERNAL.bits()
        | Flags::OUTERMOST.bits()
        | Flags::DERIVED.bits()
        | Flags::POLYLINE.bits();
    if path.flags.bits() & !allowed != 0 || path.flags.is_polyline() != path.is_polyline() {
        return Err(invalid("invalid or unsupported HATCH loop flags"));
    }
    Ok(())
}

pub(super) fn shifted(p: Point, offset: Vec2) -> Result<Point, CadError> {
    let q = p + offset;
    if !q.is_finite() || (offset.x != 0. && q.x == p.x) || (offset.y != 0. && q.y == p.y) {
        return Err(invalid("unrepresentable HATCH displacement"));
    }
    Ok(q)
}

pub(super) fn oriented(
    doc: &CadDocument,
    h: Handle,
    old: Line,
    new: Line,
) -> Result<Line, CadError> {
    let direction = (old.p1 - old.p0).dot(new.p1 - new.p0);
    if !direction.is_finite() || direction <= 0. || !new.length().is_finite() {
        return Err(invalid("collapsed or reversed HATCH support"));
    }
    let source = geometry::line(doc.get_entity(h).ok_or_else(|| invalid("missing LINE"))?)
        .map_err(CadError::invalid_args)?;
    // ordered() has already matched the two endpoints without direction.
    Ok(if source.p0 == old.p0 {
        new
    } else {
        new.reversed()
    })
}

fn write(path: &mut BoundaryPath, edges: &[Line]) {
    if let [BoundaryEdge::Polyline(poly)] = path.edges.as_mut_slice() {
        for (vertex, line) in poly.vertices.iter_mut().zip(edges) {
            vertex.x = line.p0.x;
            vertex.y = line.p0.y;
        }
    } else {
        for (edge, line) in path.edges.iter_mut().zip(edges) {
            if let BoundaryEdge::Line(edge) = edge {
                edge.start = Vector2::new(line.p0.x, line.p0.y);
                edge.end = Vector2::new(line.p1.x, line.p1.y);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(in crate::drawing) enum SupportChange {
    Straight(Line),
    PolylineEnds { first: Point, last: Point },
    ArcEndpoint { start: bool, angle: f64 },
    SplineControlDelta { start_delta: Option<[f64; 2]>, end_delta: Option<[f64; 2]> },
}

fn junction(old: Line, moved: Line, other: Span, first: bool) -> Result<Point, CadError> {
    if other.arc.is_some() {
        return super::arc_reconnect::intersection(old, moved, other, first);
    }
    corner(
        moved,
        if first {
            other.chord.reversed()
        } else {
            other.chord
        },
    )
}

pub(super) fn corners(
    old: Line,
    prev: Span,
    next: Span,
    delta: [f64; 2],
) -> Result<[Point; 2], CadError> {
    displaced(old, delta, Some((prev, next)))
}

fn displaced(
    old: Line,
    delta: [f64; 2],
    intersect: Option<(Span, Span)>,
) -> Result<[Point; 2], CadError> {
    let offset = Vec2::new(delta[0], delta[1]);
    let moved = Line::new(shifted(old.p0, offset)?, shifted(old.p1, offset)?);
    let direction = old.p1 - old.p0;
    let side = RobustKernel::orient2d(
        [0., 0.].into(),
        [direction.x, direction.y].into(),
        delta.into(),
    );
    if side == Orientation::Collinear {
        return Err(invalid("reconnect requires a transverse displacement"));
    }
    let (a, b) = match intersect {
        Some((prev, next)) => (
            junction(old, moved, prev, true)?,
            junction(old, moved, next, false)?,
        ),
        None => (moved.p0, moved.p1),
    };
    // A near-tangential offset can vanish on the original world grid.
    for p in [a, b] {
        if RobustKernel::orient2d(
            geometry::coords(old.p0).into(),
            geometry::coords(old.p1).into(),
            geometry::coords(p).into(),
        ) != side
        {
            return Err(invalid("lost transverse HATCH displacement"));
        }
    }
    Ok([a, b])
}

fn mixed(path: &BoundaryPath) -> bool {
    super::arc_reconnect::picked(path)
        || path
            .edges
            .iter()
            .any(|edge| matches!(edge, BoundaryEdge::CircularArc(_)))
}

#[derive(Default)]
pub(in crate::drawing) struct Proof {
    drivers: BTreeMap<Handle, DriverCuts>,
    mixed_drivers: BTreeSet<Handle>,
    braced_hatches: BTreeSet<Handle>,
    paths: BTreeMap<(Handle, usize), Coverage>,
    textboxes: BTreeMap<(Handle, usize), BoundaryPath>,
    frozen: BTreeSet<Handle>,
}
#[derive(Default)]
struct DriverCuts {
    owners: usize,
    intervals: Vec<(Line, Line)>,
    ties: contacts::Ties,
}

impl Proof {
    pub(in crate::drawing) fn shared_driver(&self, h: Handle) -> bool {
        !self.mixed_drivers.contains(&h) && self.drivers.get(&h).is_some_and(|cuts| cuts.owners > 1)
    }

    // An overhang of a local interval may be a constrained endpoint of
    // another HATCH. Solve all cuts in physical LINE order, then recheck
    // every path against the final finite support in verify_reconnected.
    pub(in crate::drawing) fn resolve_shared(
        &self,
        doc: &CadDocument,
        delta: [f64; 2],
        proposals: &mut BTreeMap<Handle, SupportChange>,
    ) -> Result<(), CadError> {
        for (&h, cuts) in &self.drivers {
            if self.shared_driver(h) {
                let source = super::identity::support(doc, h)?;
                let line = driver(source, cuts.intervals.iter(), delta, &cuts.ties)?;
                proposals.insert(h, SupportChange::Straight(line));
            }
        }
        Ok(())
    }

    pub(in crate::drawing) fn frozen(&self, h: Handle) -> bool {
        self.frozen.contains(&h)
    }
}

pub(in crate::drawing) fn verify_reconnected(
    doc: &CadDocument,
    id: Handle,
    target: Handle,
    proof: &Proof,
) -> Result<(), CadError> {
    let Some(EntityType::Hatch(fill)) = doc.get_entity(id) else {
        return Err(invalid("missing HATCH"));
    };
    // A previously clipped LINE can land exactly on the open ends. Do not
    // switch validation strategies based on the edited coordinates.
    let braced = proof.braced_hatches.contains(&id);
    if braced != super::clipped::brace::matches(doc, &fill.paths, target) {
        return Err(invalid("changed HATCH polyline endpoint ownership"));
    }
    if braced {
        super::clipped::brace::verify(doc, id, target)
    } else if super::arc_reconnect::sector_paths(&fill.paths) {
        super::arc_reconnect::sectors_verify(doc, id, target)
    } else if super::arc_reconnect::shared::matches(doc, &fill.paths, target) {
        super::arc_reconnect::shared::verify(doc, id, target)
    } else if fill.paths.len() == 1 && fill.paths.first().is_some_and(super::spline_reconnect::matches) {
        super::spline_reconnect::verify(doc, id, target)
    } else if fill.paths.len() == 1 && fill.paths.first().is_some_and(mixed) {
        super::arc_reconnect::verify(doc, id, target)
    } else {
        let mut found = false;
        for (index, path) in fill.paths.iter().enumerate() {
            let active = path.boundary_handles.contains(&target);
            super::identity::unique(path)?;
            if let Some(original) = proof.textboxes.get(&(id, index)) {
                if active || path != original {
                    return Err(invalid("changed stationary HATCH textbox"));
                }
                textbox::validate(doc, id, path)?;
                continue;
            }
            let (actual, _) = resolve(doc, path, &segments(path)?, !active)?;
            if proof.paths.get(&(id, index)) != Some(&actual) {
                return Err(invalid("changed HATCH interval ownership"));
            }
            found |= active;
        }
        found
            .then_some(())
            .ok_or_else(|| invalid("lost HATCH driver"))
    }
}

fn resolve(
    doc: &CadDocument,
    path: &BoundaryPath,
    edges: &[Line],
    stationary: bool,
) -> Result<(Coverage, bool), CadError> {
    match ordered(doc, path, edges, None) {
        Ok(handles) => Ok((
            Coverage {
                handles,
                shared: Vec::new(),
                fixed: Vec::new(),
            },
            false,
        )),
        Err(_)
            if path.is_polyline()
                || (edges.len() > path.boundary_handles.len()
                    && path.edges.iter().all(|e| matches!(e, BoundaryEdge::Line(_)))) =>
        {
            Ok((super::clipped::resolve(doc, path, edges, stationary)?, true))
        }
        Err(e) => Err(e),
    }
}

struct Proposal {
    edges: Vec<Line>,
    handles: Vec<Handle>,
    fixed: Vec<(usize, Line)>,
    clipped: bool,
    cuts: Vec<Cut>,
}

struct Cut {
    indices: [usize; 3],
    corners: [Point; 2],
}

struct Plan {
    before: Polygon,
    after: Polygon,
    edges: Vec<Line>,
    neighbours: Vec<(Handle, Line)>,
    intervals: Vec<(Line, Line)>,
}

fn solve(
    doc: &CadDocument,
    edges: Vec<Line>,
    target: Handle,
    (delta, stretch_neighbors): ([f64; 2], bool),
    (coverage, clipped): (&Coverage, bool),
) -> Result<Proposal, CadError> {
    let handles = coverage.handles.clone();
    if edges.len() < 3 {
        return Err(invalid("degenerate HATCH loop"));
    }
    let mut cuts = Vec::new();
    for (i, &h) in handles.iter().enumerate() {
        if h != target {
            continue;
        }
        // A valid simple ring has at least three edges. Keep both endpoints
        // of every unrelated segment, even at a one-ULP junction.
        let prev = (i + edges.len() - 1) % edges.len();
        let next = (i + 1) % edges.len();

        if stretch_neighbors {
            cuts.push(Cut {
                indices: [i, prev, next],
                corners: displaced(edges[i], delta, None)?,
            });
            continue;
        }
        let straight = |chord| Span { chord, arc: None };
        let support = |j: usize| {
            if clipped {
                super::clipped::aligned(
                    super::clipped::support(doc, handles[j], j, &coverage.fixed)?,
                    edges[j],
                )
            } else {
                Ok(edges[j])
            }
        };
        let wall = support(i)?;
        let sides = [support(prev)?, support(next)?];
        let mut corners = corners(wall, straight(sides[0]), straight(sides[1]), delta)?;
        if clipped {
            preserve_offsets(wall, edges[i], sides, delta, &mut corners)?;
            for (end, j) in [prev, next].into_iter().enumerate() {
                if coverage.fixed.binary_search_by_key(&j, |v| v.0).is_ok() {
                    let pick = if end == 0 { edges[i].p0 } else { edges[i].p1 };
                    super::clipped::preserve_fixed(wall, pick, sides[end], delta, &mut corners[end])?;
                }
            }
        }
        cuts.push(Cut {
            indices: [i, prev, next],
            corners,
        });
    }
    if cuts.is_empty() {
        return Err(invalid("missing moved HATCH support"));
    }
    Ok(Proposal {
        fixed: coverage.fixed.clone(),
        edges,
        handles,
        clipped,
        cuts,
    })
}

// Two paths can encode the same cut with different last bits. If the
// translation runs along the side, transport each existing interior pick
// without snapping it to a freshly computed intersection. This preserves
// the order of cuts and which endpoints touch on the two stored rings.
fn preserve_offsets(
    wall: Line,
    edge: Line,
    sides: [Line; 2],
    delta: [f64; 2],
    corners: &mut [Point; 2],
) -> Result<(), CadError> {
    use super::polyline::on_segment;
    let offset = Vec2::new(delta[0], delta[1]);
    let moved = Line::new(shifted(wall.p0, offset)?, shifted(wall.p1, offset)?);
    for ((q, side), p) in corners.iter_mut().zip(sides).zip([edge.p0, edge.p1]) {
        let axis = side.p1 - side.p0;
        if RobustKernel::orient2d([0., 0.].into(), [axis.x, axis.y].into(), delta.into())
            != Orientation::Collinear
        {
            continue;
        }
        let translated = shifted(p, offset)?;
        let orientation = |point| {
            RobustKernel::orient2d(
                geometry::coords(wall.p0).into(),
                geometry::coords(wall.p1).into(),
                geometry::coords(point).into(),
            )
        };
        // Orthogonal supports each supply one coordinate verbatim. Evaluating
        // the intersection along the other segment can round that coordinate
        // again before the stored pick has been tested.
        let exact = |line: Line| {
            if line.p0.y == line.p1.y && side.p0.x == side.p1.x {
                Some(Point::new(side.p0.x, line.p0.y))
            } else if line.p0.x == line.p1.x && side.p0.y == side.p1.y {
                Some(Point::new(line.p0.x, side.p0.y))
            } else {
                None
            }
        };
        let old_corner = exact(wall).map_or_else(|| corner(wall, side), Ok)?;
        let contact = exact(moved).unwrap_or(*q);
        let joint = [side.p0, side.p1].into_iter().any(|end| {
            let next = end + offset;
            next - offset == end
                && super::identity::adjacent(next, contact)
                && super::identity::adjacent(end, old_corner)
        });
        if (on_segment(side, translated) || joint)
            && translated - offset == p
            && on_segment(moved, translated)
            && orientation(translated) == orientation(*q)
            && super::identity::adjacent(contact, translated)
        {
            *q = translated;
        }
    }
    Ok(())
}

// The common rounding box is a subset of the first corner's box.
// Try unchanged components first, then the adjacent representable values.
// All points are rechecked against the original supports.
pub(super) fn rounding_box(p: Point) -> impl Iterator<Item = Point> {
    let values = |a: f64| [a, a.next_down(), a.next_up()];
    values(p.x)
        .into_iter()
        .flat_map(move |x| values(p.y).into_iter().map(move |y| Point::new(x, y)))
}

// Group only identical stored corners. Each choice must still be certified
// on the translated driver and every incident physical support. Never average
// the intersections or let traversal order choose the winner.
fn reconcile(
    doc: &CadDocument,
    plans: &mut BTreeMap<usize, Proposal>,
    source: Line,
    moved: Line,
) -> Result<(), CadError> {
    let mut groups = BTreeMap::new();
    for (&id, plan) in plans.iter() {
        for (slot, cut) in plan.cuts.iter().enumerate() {
            let [i, prev, next] = cut.indices;
            let edge = plan.edges[i];
            for (end, (point, j)) in [(edge.p0, prev), (edge.p1, next)].into_iter().enumerate() {
                let key = super::identity::edge(point, point);
                let side = super::clipped::support(doc, plan.handles[j], j, &plan.fixed)?;
                let neighbour = plan.edges[j];
                let anchor = if end == 0 { neighbour.p0 } else { neighbour.p1 };
                groups.entry(key).or_insert_with(Vec::new).push((
                    (id, slot),
                    end,
                    cut.corners[end],
                    side,
                    anchor,
                ));
            }
        }
    }
    for mut group in groups.into_values().filter(|g| g.len() > 1) {
        crate::drawing::path::check_pairs(group.len(), group.len())
            .map_err(CadError::invalid_args)?;
        group.sort_by(|a, b| a.2.x.total_cmp(&b.2.x).then(a.2.y.total_cmp(&b.2.y)));
        let first = group[0].2;
        let side = |p: Point| {
            RobustKernel::orient2d(
                geometry::coords(source.p0).into(),
                geometry::coords(source.p1).into(),
                geometry::coords(p).into(),
            )
        };
        let valid = |&p: &Point| {
            p.is_finite()
                && side(p) == side(first)
                && geometry::incident(moved, p)
                && group.iter().all(|t| geometry::incident(t.3, p))
        };
        // Picking the smaller rounded intersection on both moves can select
        // opposite supports on the way back, losing one ULP each cycle.
        // Rank certified candidates by the unchanged end of the neighbouring
        // edge, independent of traversal order, handle numbering and motion.
        let point = group
            .iter()
            .filter(|t| valid(&t.2))
            .min_by(|a, b| a.4.x.total_cmp(&b.4.x).then(a.4.y.total_cmp(&b.4.y)))
            .map(|t| t.2)
            .or_else(|| {
                rounding_box(first)
                    .find(|&p| group.iter().all(|t| super::identity::adjacent(t.2, p)) && valid(&p))
            })
            .ok_or_else(|| invalid("conflicting HATCH support positions"))?;
        for ((id, slot), end, _, _, _) in group {
            let plan = plans
                .get_mut(&id)
                .ok_or_else(|| invalid("missing HATCH proposal"))?;
            plan.cuts[slot].corners[end] = point;
        }
    }
    Ok(())
}

fn finish(doc: &CadDocument, proposal: Proposal, seeds: &[Vector2]) -> Result<Plan, CadError> {
    let Proposal {
        fixed,
        mut edges,
        handles,
        clipped,
        cuts,
    } = proposal;
    let mut intervals = Vec::new();
    let mut adjacent = BTreeMap::new();
    let first = cuts
        .first()
        .ok_or_else(|| invalid("missing HATCH cut"))?
        .indices[0];
    let before = region(&edges, edges[first])?;
    for Cut {
        indices: [i, prev, next],
        corners: [a, b],
    } in cuts
    {
        // Two distinct spans on one straight driver cannot share a side
        // unless that side is collinear or collapsed.
        if adjacent.insert(prev, edges[prev]).is_some()
            || adjacent.insert(next, edges[next]).is_some()
        {
            return Err(invalid("ambiguous shared HATCH neighbour"));
        }
        super::polyline_fixed::check_cut(doc, &handles, &fixed, [prev, next], [edges[i], Line::new(a, b)])?;
        intervals.push((edges[i], Line::new(a, b)));
        edges[prev].p1 = a;
        edges[i] = Line::new(a, b);
        edges[next].p0 = b;
    }
    let mut neighbours = Vec::new();
    for (j, previous) in adjacent {
        let h = handles[j];
        let line = if clipped {
            let Some(line) = super::clipped::adjust(doc, h, (j, &fixed), previous, edges[j])?
            else {
                continue;
            };
            line
        } else {
            oriented(doc, h, previous, edges[j])?
        };
        neighbours.push((h, line));
    }
    let after = region(&edges, edges[first])?;
    validate_region(&before, &after, seeds)?;
    Ok(Plan {
        before,
        after,
        intervals,
        edges,
        neighbours,
    })
}

// Each visible interval can occupy only part of the physical driver.
// A repeated corner must have one destination. Preserve the order of all
// cuts and use the outermost cuts to decide which free ends must extend.
fn driver<'a>(
    source: Line,
    intervals: impl Iterator<Item = &'a (Line, Line)>,
    delta: [f64; 2],
    ties: &contacts::Ties,
) -> Result<Line, CadError> {
    let mut cuts = Vec::new();
    let axis = source.p1 - source.p0;
    // Compare directly on the dominant component, as for interval
    // overlap. Subtracting a distant origin can collapse adjacent cuts.
    let project = |p: Point| {
        if axis.x.abs() >= axis.y.abs() {
            p.x * axis.x.signum()
        } else {
            p.y * axis.y.signum()
        }
    };
    for &(old, new) in intervals {
        for (p, q) in [(old.p0, new.p0), (old.p1, new.p1)] {
            if !project(p).is_finite() || !project(q).is_finite() {
                return Err(invalid("unrepresentable HATCH cut"));
            }
            cuts.push((p, q));
        }
    }
    cuts.sort_by(|a, b| project(a.0).total_cmp(&project(b.0)));
    cuts.dedup();
    for pair in cuts.windows(2) {
        let [(p, a), (q, b)] = [pair[0], pair[1]];
        if project(p) == project(q)
            && project(a) == project(b)
            && ties.contains(&super::identity::edge(p, q))
        {
            continue;
        }
        if project(p) >= project(q) || project(a) >= project(b) {
            return Err(invalid("conflicting HATCH support positions"));
        }
    }
    let (Some(&(a, c)), Some(&(b, d))) = (cuts.first(), cuts.last()) else {
        return Err(invalid("missing HATCH support"));
    };
    super::clipped::driver(source, Line::new(a, b), Line::new(c, d), delta)
}

// Equal polygon DE-9IM matrices alone allow a contact to migrate from
// one edge to another. Track the participating endpoints by edge index.
fn check_contacts(plan: &Plan, before: &Polygon, after: &Polygon) -> Result<(), CadError> {
    crate::drawing::path::check_pairs(plan.edges.len(), before.exterior().0.len())
        .map_err(CadError::invalid_args)?;
    let contacts = |a: geo::Line, b: geo::Line| {
        [
            b.intersects(&a.start),
            b.intersects(&a.end),
            a.intersects(&b.start),
            a.intersects(&b.end),
        ]
    };
    let stationary = before == after;
    for (a, b) in plan
        .before
        .exterior()
        .lines()
        .zip(plan.after.exterior().lines())
    {
        if a == b && stationary {
            continue;
        }
        for (c, d) in before.exterior().lines().zip(after.exterior().lines()) {
            if (a != b || c != d) && contacts(a, c) != contacts(b, d) {
                return Err(invalid("reconnect changes HATCH contact endpoints"));
            }
        }
    }
    Ok(())
}

fn check_regions(
    paths: &[BoundaryPath],
    plans: &BTreeMap<usize, Plan>,
    changes: &BTreeMap<Handle, Line>,
) -> Result<(), CadError> {
    for (i, path) in paths.iter().enumerate() {
        if let Some(plan) = plans.get(&i) {
            for (_, other) in plans.range(..i) {
                let old = plan.before.relate(&other.before);
                if !(old.is_disjoint() || old.is_touches())
                    || old != plan.after.relate(&other.after)
                {
                    return Err(invalid("reconnect changes shared HATCH adjacency"));
                }
                if old.is_touches() {
                    check_contacts(plan, &other.before, &other.after)?;
                }
            }
        } else {
            if path
                .boundary_handles
                .iter()
                .any(|h| changes.contains_key(h))
            {
                return Err(invalid("changed neighbour drives another HATCH path"));
            }
            let ring = segments(path)?;

            let first = *ring.first().ok_or_else(|| invalid("empty sibling loop"))?;
            let island = region(&ring, first)?;
            for plan in plans.values() {
                if textbox::marked(path) {
                    textbox::check(plan, &island)?;
                    continue;
                }
                let old = plan.before.relate(&island);
                if old.is_touches() && old == plan.after.relate(&island) {
                    check_contacts(plan, &island, &island)?;
                    continue;
                }
                if super::lines::nested(&plan.before, &island)?
                    != super::lines::nested(&plan.after, &island)?
                {
                    return Err(invalid("reconnect changes HATCH nesting"));
                }
            }
        }
    }
    Ok(())
}

pub(in crate::drawing) fn reconnect(
    doc: &mut CadDocument,
    id: Handle,
    target: Handle,
    (delta, stretch_neighbors): ([f64; 2], bool),
    proof: &mut Proof,
) -> Result<Vec<(Handle, SupportChange)>, CadError> {
    let Some(EntityType::Hatch(fill)) = doc.get_entity(id) else {
        return Err(invalid("missing HATCH"));
    };
    if !stretch_neighbors && super::clipped::brace::matches(doc, &fill.paths, target) {
        proof.mixed_drivers.insert(target);
        proof.braced_hatches.insert(id);
        return super::clipped::brace::reconnect(doc, id, target, delta);
    }
    if super::arc_reconnect::sector_paths(&fill.paths) {
        if stretch_neighbors {
            return Err(invalid("stretch_neighbors requires only LINE supports"));
        }
        proof.mixed_drivers.insert(target);
        return super::arc_reconnect::sectors_move(doc, id, target, delta);
    }
    if super::arc_reconnect::shared::matches(doc, &fill.paths, target) {
        if stretch_neighbors {
            return Err(invalid("stretch_neighbors requires only LINE supports"));
        }
        proof.mixed_drivers.insert(target);
        proof.frozen.extend(
            fill.paths
                .iter()
                .flat_map(|p| p.boundary_handles.iter().copied())
                .filter(|&h| h != target),
        );
        return super::arc_reconnect::shared::reconnect(doc, id, target, delta);
    }
    if let [path] = fill.paths.as_slice() {
        if super::spline_reconnect::matches(path) {
            if stretch_neighbors {
                return Err(invalid("stretch_neighbors requires only LINE supports"));
            }
            proof.mixed_drivers.insert(target);
            let sources = path.boundary_handles.clone();
            let changes = super::spline_reconnect::reconnect(doc, id, target, delta)?;
            proof.frozen.extend(
                sources
                    .into_iter()
                    .filter(|h| !changes.iter().any(|(changed, _)| h == changed)),
            );
            return Ok(changes);
        }
        if mixed(path) {
            if stretch_neighbors {
                return Err(invalid("stretch_neighbors requires only LINE supports"));
            }
            validate_path(path)?;
            proof.mixed_drivers.insert(target);
            let sources = path.boundary_handles.clone();
            let changes = super::arc_reconnect::reconnect(doc, id, target, delta)?;
            proof.frozen.extend(
                sources
                    .into_iter()
                    .filter(|h| !changes.iter().any(|(changed, _)| h == changed)),
            );
            return Ok(changes);
        }
    }
    // An endpoint of a picked interval need not be a free endpoint of
    // its LINE. A stationary sibling or a nested overlap owns the source
    // too. Slide the pick only within the existing finite support.
    let mut stationary = BTreeSet::new();
    for path in &fill.paths {
        if !path.boundary_handles.contains(&target) {
            stationary.extend(path.boundary_handles.iter().copied());
        }
    }
    let mut proposals = BTreeMap::new();
    for (i, path) in fill.paths.iter().enumerate() {
        crate::cache_version::check_cancelled()?;
        let active = path.boundary_handles.contains(&target);
        if !active && !stretch_neighbors && textbox::marked(path) {
            proof.frozen.insert(textbox::validate(doc, id, path)?);
            proof.textboxes.insert((id, i), path.clone());
            continue;
        }
        validate_path(path)?;
        super::identity::unique(path)?;
        let edges = segments(path)?;
        // DXF Boundary Path Data allows edge count (93) to exceed source object count (97)
        // when one finite LINE or LWPOLYLINE supports multiple straight edges.
        if edges.len() < path.boundary_handles.len() {
            return Err(invalid(
                "inconsistent support count across one or multiple HATCH paths",
            ));
        }
        let (coverage, clipped) = resolve(doc, path, &edges, !active)?;
        // A picked interval or even a one-ULP gap does not identify a
        // pair of coincident physical endpoints that can move together.
        if stretch_neighbors && (clipped || super::lines::pairs(&edges).any(|(a, b)| a.p1 != b.p0))
        {
            return Err(invalid(
                "stretch_neighbors requires exact closed LINE paths",
            ));
        }
        proof
            .frozen
            .extend(coverage.fixed.iter().map(|&(i, _)| coverage.handles[i]));
        if active {
            let mut proposal = solve(
                doc,
                edges,
                target,
                (delta, stretch_neighbors),
                (&coverage, clipped),
            )?;
            if clipped {
                nested::constrain(
                    doc,
                    &mut proposal,
                    &coverage,
                    &stationary,
                    &mut proof.frozen,
                )?;
            }
            proposals.insert(i, proposal);
        } else {
            for &(index, h, _) in &coverage.shared {
                proof.frozen.extend([h, coverage.handles[index]]);
            }
        }
        proof.paths.insert((id, i), coverage);
    }
    crate::drawing::path::check_pairs(proposals.len(), fill.paths.len())
        .map_err(CadError::invalid_args)?;
    let source = super::identity::support(doc, target)?;
    // The two translated driver endpoints are already unique by exact
    // source identity. Only intersection mode preserves adjacent axes.
    let mut ties = contacts::Ties::new();
    if proposals.len() > 1 && !stretch_neighbors {
        let offset = Vec2::new(delta[0], delta[1]);
        let moved = Line::new(shifted(source.p0, offset)?, shifted(source.p1, offset)?);
        reconcile(doc, &mut proposals, source, moved)?;
        ties = contacts::preserve(doc, &mut proposals, source, moved, offset)?;
    }
    let mut plans = BTreeMap::new();
    let mut changes = BTreeMap::new();
    for (i, proposal) in proposals {
        let plan = finish(doc, proposal, &fill.seed_points)?;
        for &(h, line) in &plan.neighbours {
            if changes.insert(h, line).is_some_and(|old| old != line) {
                return Err(invalid("conflicting HATCH support positions"));
            }
        }
        plans.insert(i, plan);
    }
    let intervals = plans.values().flat_map(|plan| plan.intervals.iter());
    let line = driver(source, intervals.clone(), delta, &ties)?;
    let cuts = proof.drivers.entry(target).or_default();
    cuts.owners += 1;
    cuts.intervals.extend(intervals.copied());
    cuts.ties.extend(ties);
    changes.insert(target, line);
    for (&index, plan) in &plans {
        let coverage = proof
            .paths
            .get_mut(&(id, index))
            .ok_or_else(|| invalid("missing HATCH support proof"))?;
        nested::certify(doc, coverage, &plan.edges, &mut changes, &mut proof.frozen)?;
    }
    check_regions(&fill.paths, &plans, &changes)?;
    let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(id) else {
        return Err(CadError::runtime("lost HATCH"));
    };
    for (index, plan) in plans {
        write(&mut fill.paths[index], &plan.edges);
    }
    fill.common.raw_record = None;
    Ok(changes
        .into_iter()
        .map(|(h, l)| (h, SupportChange::Straight(l)))
        .collect())
}
