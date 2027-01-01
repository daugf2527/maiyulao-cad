//! Maximum one-to-one geometric evidence for auto-alignment (#1650).
//! The R-tree supplies neighbors on demand. Stacked copies can have a quadratic
//! number of eligible pairs, but we only keep state per entity.

use super::{diff_geom_within_tol, DiffEnt};
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use std::mem::size_of;

#[derive(Clone, Default)]
struct Visit {
    owner: Option<usize>,
    from_b: usize,
    epoch: usize,
}

// Canonicalize the R-tree input and root order once, not every edge.
// The cardinality itself does not depend on which augmenting path we find.
fn remaining(entities: &[DiffEnt], locked: &[bool]) -> Vec<usize> {
    let mut indices = Vec::with_capacity(entities.len());
    indices.extend((0..entities.len()).filter(|&i| !locked[i]));
    indices.sort_unstable_by(|&i, &j| {
        let (a, b) = (&entities[i], &entities[j]);
        a.bbox
            .0
            .total_cmp(&b.bbox.0)
            .then_with(|| a.bbox.1.total_cmp(&b.bbox.1))
            .then_with(|| a.bbox.2.total_cmp(&b.bbox.2))
            .then_with(|| a.bbox.3.total_cmp(&b.bbox.3))
            .then_with(|| a.anchor_xy.0.total_cmp(&b.anchor_xy.0))
            .then_with(|| a.anchor_xy.1.total_cmp(&b.anchor_xy.1))
            .then_with(|| a.etype.cmp(b.etype))
            .then_with(|| a.layer.cmp(&b.layer))
            .then_with(|| a.text_val.cmp(&b.text_val))
            .then_with(|| a.exact_sig.cmp(&b.exact_sig))
    });
    indices
}

pub(super) fn match_remaining(
    a: &[DiffEnt],
    b: &[DiffEnt],
    tol: f64,
    used: &mut [bool],
    matched_b: &mut [bool],
) -> Result<usize, crate::CadError> {
    // The spatial index is part of the existing diff workspace. Charge the
    // extra orders, mates, path state and bounded search queue before allocation.
    let bytes_a = a
        .len()
        .saturating_mul(size_of::<Visit>() + size_of::<usize>());
    let bytes_b = b
        .len()
        .saturating_mul(size_of::<Option<usize>>() + 2 * size_of::<usize>());
    let _budget = crate::memory_budget::reserve_typed(
        "diff alignment matching",
        bytes_a.saturating_add(bytes_b),
    )?;
    let sources = remaining(a, used);
    let roots = remaining(b, matched_b);
    let limit = sources.len().min(roots.len());
    let tree = RTree::bulk_load(
        sources
            .into_iter()
            .map(|ai| {
                let (x0, y0, x1, y1) = a[ai].bbox;
                GeomWithData::new(Rectangle::from_corners([x0, y0], [x1, y1]), ai)
            })
            .collect(),
    );
    let neighbors = |bi: usize| {
        let (x0, y0, x1, y1) = b[bi].bbox;
        let bounds = AABB::from_corners([x0 - tol, y0 - tol], [x1 + tol, y1 + tol]);
        tree.locate_in_envelope_intersecting(bounds)
            .map(|item| item.data)
    };
    let mut visits = vec![Visit::default(); a.len()];
    let mut mates = vec![None; b.len()];
    let mut count = 0;
    // Seed cheaply with free partners. Exact pairs are absent from both sides.
    for &bi in &roots {
        if let Some(ai) =
            neighbors(bi).find(|&ai| !used[ai] && diff_geom_within_tol(&a[ai], &b[bi], tol, false))
        {
            visits[ai].owner = Some(bi);
            mates[bi] = Some(ai);
            used[ai] = true;
            matched_b[bi] = true;
            count += 1;
            if count == limit {
                return Ok(count);
            }
        }
    }
    if count == 0 {
        return Ok(0);
    }

    // BFS over alternating paths. Each owned A leads to one distinct B, so
    // the queue cannot exceed the number of roots, even for a very long path.
    let mut queue = Vec::with_capacity(roots.len());
    'root: for root in roots {
        if matched_b[root] {
            continue;
        }
        queue.clear();
        queue.push(root);
        let mut next = 0;
        while next < queue.len() {
            let bi = queue[next];
            next += 1;
            for ai in neighbors(bi) {
                // Failed searches remain exhausted until a successful path
                // changes the matching. The count is a nonzero epoch here.
                let visit = &mut visits[ai];
                if visit.epoch == count || !diff_geom_within_tol(&a[ai], &b[bi], tol, false) {
                    continue;
                }
                visit.epoch = count;
                visit.from_b = bi;
                if let Some(owner) = visit.owner {
                    queue.push(owner);
                    continue;
                }
                // Only the two endpoints change inclusion in exploded_support.
                used[ai] = true;
                matched_b[root] = true;
                let mut free = Some(ai);
                while let Some(i) = free {
                    let j = visits[i].from_b;
                    visits[i].owner = Some(j);
                    free = mates[j].replace(i);
                }
                count += 1;
                if count == limit {
                    return Ok(count);
                }
                continue 'root;
            }
        }
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::super::{
        alignment_support, extract_diff_entities_aligned, improves_alignment, DiffAlignmentInfo,
        DiffEnt,
    };
    use acadrust::{
        entities::{Circle, LwPolyline},
        types::Vector2,
        CadDocument, EntityType,
    };

    fn shapes(sizes: &[f64], rect: bool, x: f64) -> Vec<DiffEnt> {
        let mut doc = CadDocument::new();
        for &r in sizes {
            let entity = if rect {
                let mut poly = LwPolyline::new();
                poly.is_closed = true;
                for (dx, y) in [(-r, -4.), (r, -4.), (r, 4.), (-r, 4.)] {
                    poly.add_point(Vector2::new(x + dx, y));
                }
                EntityType::LwPolyline(poly)
            } else {
                EntityType::Circle(Circle::from_coords(x, 0., 0., r))
            };
            doc.add_entity(entity).unwrap();
        }
        extract_diff_entities_aligned(&doc, None, "Model", false, None, 1000.)
            .unwrap()
            .1
    }

    #[test]
    fn concentric_support_and_alignment_decision_ignore_input_order() {
        // 10.4 can use either mate, but 9.6 needs 10. The third, exact pair
        // takes the evidence over the two-landmark threshold only if both match.
        for rect in [false, true] {
            for a in [[10., 10.8], [10.8, 10.]] {
                for b in [[10.4, 9.6], [9.6, 10.4]] {
                    let source = [a[0], a[1], 30.];
                    let before = shapes(&source, rect, -500.);
                    let aligned = shapes(&source, rect, 0.);
                    let target = shapes(&[b[0], b[1], 30.], rect, 0.);
                    for (lhs, rhs) in [(&aligned, &target), (&target, &aligned)] {
                        assert_eq!(
                            alignment_support(lhs, rhs, 0.5).unwrap(),
                            3,
                            "{rect} {a:?} {b:?}"
                        );
                    }
                    let mut info = DiffAlignmentInfo {
                        requested: true,
                        applied: true,
                        method: "similarity".into(),
                        scale: 1.,
                        rotation_deg: 0.,
                        translation: [500., 0.],
                        inliers: 2,
                        total_landmarks: 2,
                        rms_error: 0.,
                    };
                    assert!(
                        improves_alignment(&before, &aligned, &target, 0.5, &mut info).unwrap()
                    );
                    assert!(
                        !improves_alignment(&before, &aligned, &target[..2], 0.5, &mut info)
                            .unwrap()
                    );
                }
            }
        }
    }

    #[test]
    fn stacked_support_never_reuses_a_partner_or_a_locked_exact_match() {
        let a = shapes(&[10., 10.8, 40.], false, 0.);
        let b = shapes(&[10.4; 64], false, 0.);
        assert_eq!(alignment_support(&a, &b, 0.5).unwrap(), 2);
        assert_eq!(alignment_support(&b, &a, 0.5).unwrap(), 2);
        let locked = shapes(&[10., 9.6], false, 0.);
        assert_eq!(alignment_support(&a, &locked, 0.5).unwrap(), 1);
    }

    #[test]
    fn alignment_budget_failure_propagates_but_exact_pairs_need_no_search() {
        let a = shapes(&[10., 10.8], false, 0.);
        let b = shapes(&[10.4, 9.6], false, 0.);
        crate::memory_budget::with_test_limit(1, || {
            assert_eq!(alignment_support(&a, &a, 0.5).unwrap(), 2);
            let err = alignment_support(&a, &b, 0.5).unwrap_err();
            assert!(String::from(err).contains("diff alignment matching"));
        });
    }

    #[test]
    fn tolerance_chains_match_an_exhaustive_assignment_in_both_directions() {
        fn best(a: &[f64], b: &[f64], taken: usize) -> usize {
            let Some((&r, rest)) = a.split_first() else {
                return 0;
            };
            let mut result = best(rest, b, taken);
            for (i, &s) in b.iter().enumerate() {
                if taken & (1 << i) == 0 && (r - s).abs() <= 0.5 {
                    result = result.max(1 + best(rest, b, taken | (1 << i)));
                }
            }
            result
        }
        // Disjoint radius sets avoid Tier 1. Enumerate the nonempty vertex subsets
        // on both sides of a four-pair chain, including unbalanced components.
        let subsets = |start: f64| {
            (1..16)
                .map(|mask| {
                    let radii: Vec<_> = (0..4)
                        .filter(|&i| mask & (1 << i) != 0)
                        .map(|i| start + 0.8 * f64::from(i))
                        .collect();
                    let entities = shapes(&radii, false, 0.);
                    (radii, entities)
                })
                .collect::<Vec<_>>()
        };
        let targets = subsets(9.6);
        for (a, lhs) in subsets(10.) {
            for (b, rhs) in &targets {
                let expected = best(&a, b, 0);
                assert_eq!(alignment_support(&lhs, rhs, 0.5).unwrap(), expected);
                assert_eq!(alignment_support(rhs, &lhs, 0.5).unwrap(), expected);
            }
        }
    }
}
