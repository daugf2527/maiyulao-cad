//! A picked endpoint can slide on a stationary support. Stretch a nested
//! LINE only at a physical endpoint, never at a cut in its interior.
use super::{invalid, Coverage, Proposal};
use crate::CadError;
use acadrust::{CadDocument, EntityType, Handle};
use kurbo::{Line, Point};
use std::collections::{BTreeMap, BTreeSet};

fn endpoint(line: Line, point: Point) -> bool {
    line.p0 == point || line.p1 == point
}

pub(super) fn constrain(
    doc: &CadDocument,
    proposal: &mut Proposal,
    coverage: &Coverage,
    stationary: &BTreeSet<Handle>,
    frozen: &mut BTreeSet<Handle>,
) -> Result<(), CadError> {
    let handles = &coverage.handles;
    let mut nested = BTreeSet::new();
    for &(index, inner, _) in &coverage.shared {
        nested.extend([handles[index], inner]);
    }
    let mut stretch = BTreeSet::new();
    for cut in &proposal.cuts {
        let [i, prev, next] = cut.indices;
        if nested.contains(&handles[i]) {
            return Err(invalid("cannot drive overlapping HATCH supports"));
        }
        // A stationary sibling fixes the opposite pick too. Keep both
        // cuts on their original finite intervals in this case.
        if stationary.contains(&handles[prev]) || stationary.contains(&handles[next]) {
            continue;
        }
        for (j, p) in [(prev, proposal.edges[i].p0), (next, proposal.edges[i].p1)] {
            let h = handles[j];
            if nested.contains(&h) && endpoint(super::super::identity::support(doc, h)?, p) {
                stretch.insert(j);
            }
        }
    }
    for (j, &h) in handles.iter().enumerate() {
        if (stationary.contains(&h) || (nested.contains(&h) && !stretch.contains(&j)))
            && matches!(doc.get_entity(h), Some(EntityType::Line(_)))
        {
            proposal
                .fixed
                .push((j, super::super::identity::support(doc, h)?));
            if stationary.contains(&h) {
                frozen.insert(h);
            }
        }
    }
    proposal.fixed.sort_unstable_by_key(|&(j, _)| j);
    Ok(())
}

fn moved_end(old: Line, new: Line) -> Result<(Point, Point), CadError> {
    match (old.p0 == new.p0, old.p1 == new.p1) {
        (true, false) => Ok((old.p1, new.p1)),
        (false, true) => Ok((old.p0, new.p0)),
        _ => Err(invalid("expected one changed nested endpoint")),
    }
}

pub(super) fn certify(
    doc: &CadDocument,
    coverage: &mut Coverage,
    edges: &[Line],
    changes: &mut BTreeMap<Handle, Line>,
    frozen: &mut BTreeSet<Handle>,
) -> Result<(), CadError> {
    for (index, inner, edge) in &mut coverage.shared {
        let outer = coverage.handles[*index];
        let next = edges[*index];
        let Some(&long) = changes.get(&outer) else {
            if next != *edge {
                return Err(invalid("cannot slide an overlapping HATCH cut"));
            }
            frozen.extend([outer, *inner]);
            continue;
        };
        let previous = super::super::identity::support(doc, outer)?;
        let short = super::super::identity::support(doc, *inner)?;
        let (from, to) = moved_end(previous, long)?;
        let nested = if next == *edge {
            // The opposite endpoint may stretch but cannot cross or
            // acquire an endpoint of the stationary inner support.
            if endpoint(short, from) || endpoint(short, to) {
                return Err(invalid("changed nested HATCH contact"));
            }
            frozen.insert(*inner);
            short
        } else {
            if moved_end(*edge, next)? != (from, to) || !endpoint(short, from) {
                return Err(invalid("not a common nested HATCH endpoint"));
            }
            let changed = super::super::clipped::neighbour(short, *edge, next)?
                .ok_or_else(|| invalid("missing paired HATCH stretch"))?;
            if moved_end(short, changed)? != (from, to)
                || changes
                    .insert(*inner, changed)
                    .is_some_and(|old| old != changed)
            {
                return Err(invalid("conflicting nested HATCH stretch"));
            }
            changed
        };
        if !super::super::clipped::nested_cut(long, nested, next) {
            return Err(invalid("lost nested HATCH interval"));
        }
        *edge = next;
    }
    Ok(())
}
