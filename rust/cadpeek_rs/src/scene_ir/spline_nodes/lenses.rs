//! Stage the whole connected set. Never move a crossing on just one branch.
use super::{split_at_contacts, NormalizedScene, OpenSeg};
use crate::curves::{SplineContact, SplineMap};
use std::collections::BTreeMap;
use std::ops::Range;

type Pieces = BTreeMap<usize, Vec<OpenSeg>>;

pub(super) fn recover(
    scene: &NormalizedScene,
    segs: &[&OpenSeg],
    rows: &BTreeMap<usize, Range<usize>>,
    groups: &[Vec<usize>],
    result: &mut Pieces,
) {
    let mut budget = 16384;
    for group in groups {
        if budget == 0 || cad_kernel::request_ctx::request_cancelled() {
            crate::cad_trace!("topo.lens_skip", "reason"=>"budget_or_cancelled");
            break;
        }
        if !(1..=8).contains(&group.len())
            || group
                .iter()
                .any(|id| !rows.contains_key(id) || result.range(rows[id].clone()).next().is_some())
        {
            crate::cad_trace!("topo.lens_skip", "reason"=>"group_size_or_existing_split", "count"=>group.len());
            continue;
        }
        if let Some(parts) = partition(scene, segs, rows, group, &mut budget) {
            crate::cad_trace!("topo.spline_lenses", "rows"=>group, "chords"=>parts.len());
            result.extend(parts);
        } else {
            crate::cad_trace!("topo.lens_skip", "reason"=>"unverified_partition", "rows"=>group);
        }
    }
}

fn contacts(a: &SplineMap, b: &SplineMap) -> Option<Vec<SplineContact>> {
    if let ([a], [b]) = (a.spans.as_slice(), b.spans.as_slice()) {
        if let Some(pair) = a.quadratic_lens(b) {
            return Some(
                pair.into_iter()
                    .map(|(local, xy)| SplineContact {
                        spans: [0, 0],
                        local,
                        xy,
                    })
                    .collect(),
            );
        }
    }
    a.graph_contacts(b)
}

fn folded_contacts(a: &SplineMap, b: &SplineMap) -> Option<Vec<SplineContact>> {
    let ([a], [b]) = (a.spans.as_slice(), b.spans.as_slice()) else {
        return None;
    };
    a.cubic_quad_contacts(b).or_else(|| {
        let mut hits = b.cubic_quad_contacts(a)?;
        for hit in &mut hits {
            hit.local.reverse();
        }
        Some(hits)
    })
}

#[derive(Clone, Copy)]
struct Cut {
    span: usize,
    t: f64,
    point: (f64, f64),
}

fn partition(
    scene: &NormalizedScene,
    segs: &[&OpenSeg],
    rows: &BTreeMap<usize, Range<usize>>,
    group: &[usize],
    budget: &mut usize,
) -> Option<Pieces> {
    let get = |row: usize| {
        let map = scene.entities[row].spline_map.as_deref()?;
        if map.ends.len() != rows[&row].len() || !(1..=16).contains(&map.spans.len()) {
            crate::cad_trace!("topo.lens_skip", "row"=>row, "chords"=>map.ends.len(),
                "selected"=>rows[&row].len(), "spans"=>map.spans.len());
            return None;
        }
        Some(map)
    };
    let mut cuts = vec![Vec::<Cut>::new(); group.len()];
    if let [row] = group {
        let [span] = get(*row)?.spans.as_slice() else {
            return None;
        };
        let hit = span.cubic_loop()?;
        crate::cad_trace!("topo.spline_self", "row"=>row,"parameters"=>hit.local,"point"=>hit.xy);
        cuts[0].extend(hit.local.map(|t| Cut {
            span: 0,
            t,
            point: hit.xy.into(),
        }));
    }
    let mut aligned = false;
    for (i, &a) in group.iter().enumerate() {
        let left = get(a)?;
        for (j, &b) in group.iter().enumerate().skip(i + 1) {
            let right = get(b)?;
            *budget = budget.checked_sub(left.spans.len() * right.spans.len())?;
            let common = || match (left.spans.as_slice(), right.spans.as_slice()) {
                ([a], [b]) if group.len() == 2 => a.common_projection(b),
                _ => None,
            };
            let crossings = if let Some(hits) = contacts(left, right) {
                hits
            } else if let Some(common) = common() {
                // Matching only the roots still allows two different chord
                // grids to cross between them. Union both station sets,
                // including on the tails outside the bounded faces.
                *budget = budget.checked_sub(left.ends.len() + right.ends.len())?;
                for (index, own, other) in [(0, left, right), (1, right, left)] {
                    let mut stations: Vec<_> = other
                        .ends
                        .iter()
                        .map(|&t| if common.reversed { 1. - t } else { t })
                        .collect();
                    for pair in common.contacts.windows(2) {
                        let (u, v) = (pair[0].local[index], pair[1].local[index]);
                        stations.extend((1..8).map(|k| u + (v - u) * (k as f64 / 8.)));
                    }
                    let tol = 256. * f64::EPSILON;
                    stations.sort_by(f64::total_cmp);
                    stations.dedup_by(|x, y| (*x - *y).abs() <= tol);
                    for t in stations {
                        let k = own.ends.partition_point(|&u| u < t - tol);
                        if t <= tol
                            || t >= 1. - tol
                            || own.ends.get(k).is_some_and(|u| *u <= t + tol)
                            || common
                                .contacts
                                .iter()
                                .any(|c| (c.local[index] - t).abs() <= tol)
                        {
                            continue;
                        }
                        let (xy, ..) = own.spans[0].measure_piece(0., t)?;
                        cuts[index].push(Cut {
                            span: 0,
                            t,
                            point: xy.into(),
                        });
                    }
                }
                aligned = true;
                crate::cad_trace!("topo.common_projection","rows"=>group,"reversed"=>common.reversed);
                common.contacts
            } else if group.len() == 2 {
                folded_contacts(left, right)?
            } else {
                return None;
            };
            crate::cad_trace!("topo.lens_contacts", "pair"=>[a,b], "hits"=>crossings.iter()
                .map(|hit| (hit.spans, hit.local, hit.xy)).collect::<Vec<_>>());
            for mut hit in crossings {
                let mut point = (hit.xy[0], hit.xy[1]);
                // Only share a previous junction if both current curves
                // verify its position, not just two nearby root parameters.
                for (axis, index) in [i, j].into_iter().enumerate() {
                    let (span, t) = (hit.spans[axis], hit.local[axis]);
                    if let Some(c) = cuts[index]
                        .iter()
                        .find(|c| c.span == span && (c.t - t).abs() < f64::EPSILON.sqrt())
                    {
                        let other = 1 - axis;
                        let curve = &[left, right][other].spans[hit.spans[other]];
                        let Some(u) = curve.parameter_at_contact(hit.local[other], c.point.into())
                        else {
                            continue;
                        };
                        hit.local[axis] = c.t;
                        hit.local[other] = u;
                        point = c.point;
                        break;
                    }
                }
                for (axis, index) in [i, j].into_iter().enumerate() {
                    let span = hit.spans[axis];
                    if !cuts[index]
                        .iter()
                        .any(|c| c.span == span && c.point == point)
                    {
                        cuts[index].push(Cut {
                            span,
                            t: hit.local[axis],
                            point,
                        });
                    }
                }
            }
        }
    }
    let mut parts = Pieces::new();
    for (&row, mut cuts) in group.iter().zip(cuts) {
        if !aligned && cuts.len() < 2 {
            return None;
        }
        let map = get(row)?;
        cuts.sort_by(|a, b| a.span.cmp(&b.span).then(a.t.total_cmp(&b.t)));
        // If a root is already a sample, both incident chords must share
        // its position; don't emit a microscopic additional edge.
        for Cut { span, t, .. } in &mut cuts {
            let end = map
                .spans
                .get(*span + 1)
                .map_or(map.ends.len(), |s| s.first_chord);
            let ends = map.ends.get(map.spans[*span].first_chord..end)?;
            let k = ends.partition_point(|end| *end < *t);
            if let Some(&end) = ends[k.saturating_sub(1)..]
                .iter()
                .take(2)
                .find(|&&end| (end - *t).abs() <= 256. * f64::EPSILON)
            {
                *t = end;
            }
        }
        let (first, last) = if aligned {
            ((0, 0.), (0, 1.))
        } else {
            let (l, r) = (cuts.first()?, cuts.last()?);
            ((l.span, l.t), (r.span, r.t))
        };
        let mut found = 0;
        let mut span = 0;
        let mut previous = None;
        for (i, id) in rows[&row].clone().enumerate() {
            *budget = budget.checked_sub(1)?;
            let seg = segs[id];
            let src = seg.origin?;
            if src.chord != [row, i] || src.interval != [0., 1.] {
                return None;
            }
            while map.spans.get(span + 1).is_some_and(|s| s.first_chord <= i) {
                span += 1;
            }
            let range = src.spline_parameters(scene)?;
            let [lo, hi] = range.local;
            if (span, hi) < first || (span, lo) > last {
                continue;
            }
            let curve = &map.spans[span];
            if range.span != curve.index || lo >= hi {
                crate::cad_trace!("topo.lens_skip", "row"=>row, "reason"=>"interval", "interval"=>[lo,hi]);
                return None;
            }
            let start = cuts.partition_point(|c| (c.span, c.t) <= (span, lo));
            let end = cuts.partition_point(|c| (c.span, c.t) < (span, hi));
            let mut roots: Vec<_> = cuts[start..end].iter().map(|c| (c.t, c.point)).collect();
            let at_end = cuts
                .get(end)
                .filter(|c| (c.span, c.t) == (span, hi))
                .map(|c| (c.t, c.point));
            found += roots.len() + usize::from(at_end.is_some());
            let a = previous.unwrap_or(seg.a);
            let b = if let Some((_, point)) = at_end {
                point
            } else if range.projected && (span, hi) < last {
                let ([x, y], ..) = curve.measure_piece(lo, hi)?;
                (x, y)
            } else {
                seg.b
            };
            previous = Some(b);
            let covered = [(
                if first.0 == span { first.1 } else { 0. },
                if last.0 == span { last.1 } else { 1. },
            )];
            let measure = |a, b| curve.measure_piece(a, b);
            let Some(split) = (if aligned {
                super::line_contacts::split_steps(
                    seg,
                    [a, b],
                    [lo, hi],
                    &mut roots,
                    &covered,
                    1,
                    measure,
                )
            } else {
                split_at_contacts(seg, [a, b], [lo, hi], &mut roots, &covered, measure)
            }) else {
                crate::cad_trace!("topo.lens_skip", "row"=>row, "reason"=>"split", "interval"=>[lo,hi],"cuts"=>roots);
                return None;
            };
            parts.insert(id, split);
        }
        if found != cuts.len() {
            return None;
        }
    }
    Some(parts)
}
