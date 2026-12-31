//! Preserve separate picks on adjacent rings when both correspond to
//! one interior crossing. Merging them changes which endpoints touch.
use super::{invalid, Proposal};
use crate::drawing::hatch_loop::{identity, polyline::on_segment};
use crate::{drawing::geometry, CadError};
use acadrust::{CadDocument, Handle};
use kurbo::{Line, Point, Vec2};
use std::collections::{BTreeMap, BTreeSet};

pub(super) type Ties = BTreeSet<[[u64; 2]; 2]>;

struct Pick {
    path: usize,
    slot: usize,
    end: usize,
    side: Handle,
    point: Point,
    other: f64,
}

fn interior(line: Line, p: Point) -> bool {
    let v = line.p1 - line.p0;
    let along = |q: Point| if v.x.abs() >= v.y.abs() { q.x } else { q.y };
    let (a, b) = (along(line.p0), along(line.p1));
    a.min(b) < along(p) && along(p) < a.max(b) && on_segment(line, p)
}

// Both intervals must straddle the same cut along the driver, and each
// stored offset must survive a round trip on the two finite supports.
pub(super) fn preserve(
    doc: &CadDocument,
    plans: &mut BTreeMap<usize, Proposal>,
    source: Line,
    moved: Line,
    offset: Vec2,
) -> Result<Ties, CadError> {
    let mut ties = Ties::new();
    let horizontal = source.p0.y == source.p1.y && offset.x == 0.;
    let vertical = source.p0.x == source.p1.x && offset.y == 0.;
    if !horizontal && !vertical {
        return Ok(ties);
    }
    let along = |p: Point| if horizontal { p.x } else { p.y };
    let across = |p: Point| if horizontal { p.y } else { p.x };
    let mut groups = BTreeMap::new();
    for (&path, plan) in plans.iter() {
        for (slot, cut) in plan.cuts.iter().enumerate() {
            let [i, prev, next] = cut.indices;
            let edge = plan.edges[i];
            let ends = [(edge, prev), (edge.reversed(), next)];
            for (end, (span, j)) in ends.into_iter().enumerate() {
                let x = along(span.p0);
                let key = if x == 0. { 0 } else { x.to_bits() };
                groups.entry(key).or_insert_with(Vec::new).push(Pick {
                    path,
                    slot,
                    end,
                    point: span.p0,
                    side: plan.handles[j],
                    other: along(span.p1),
                });
            }
        }
    }
    for group in groups.values() {
        let [a, b] = group.as_slice() else { continue };
        let (p, q) = (a.point, b.point);
        if a.path == b.path || a.side != b.side || p == q || !identity::adjacent(p, q) {
            continue;
        }
        let (u, v) = (a.other, b.other);
        if !(u.min(v) < along(p) && along(p) < u.max(v)) {
            continue;
        }
        let side = identity::support(doc, a.side)?;
        let old = geometry::corner(side, source)?;
        let new = geometry::corner(side, moved)?;
        let valid = |point: Point| {
            let next = point + offset;
            let from = across(source.p0);
            let to = across(moved.p0);
            let transverse = if to > from {
                across(next) > from
            } else {
                across(next) < from
            };
            transverse
                && next != point
                && next - offset == point
                && interior(source, point)
                && interior(side, point)
                && interior(moved, next)
                && interior(side, next)
                && identity::adjacent(old, point)
                && identity::adjacent(new, next)
        };
        if !valid(p) || !valid(q) || !identity::adjacent(p + offset, q + offset) {
            return Err(invalid("conflicting HATCH support positions"));
        }
        for pick in [a, b] {
            let plan = plans
                .get_mut(&pick.path)
                .ok_or_else(|| invalid("missing HATCH plan"))?;
            plan.cuts[pick.slot].corners[pick.end] = pick.point + offset;
        }
        ties.insert(identity::edge(p, q));
    }
    Ok(ties)
}
