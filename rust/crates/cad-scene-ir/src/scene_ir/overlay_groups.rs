//! Independent same-depth regions. Keep budget admission, diagnostics and
//! floating-point reduction in source order even when a worker finishes early.
use super::*;

struct Outcome {
    area: f64,
    shapes: usize,
    stats: OverlayError,
    curved: bool,
}

struct Job<'a> {
    members: Vec<&'a ContourNode>,
    steps: OverlaySampling,
    curved: bool,
}

impl Job<'_> {
    fn solve(&self) -> Option<Outcome> {
        if cad_kernel::request_ctx::request_cancelled() {
            return None;
        }
        let members = &self.members[..];
        if let [only] = members {
            return Some(Outcome {
                area: only.area,
                shapes: 1,
                stats: OverlayError::default(),
                curved: false,
            });
        }
        let steps = self.steps;
        let curved = self.curved;
        let mut stats = OverlayError::default();
        let mut used_curve_discretization = curved;
        let bound = curved.then(|| steps.sampling_bound(members));
        if let Some(bound) = bound {
            crate::cad_trace!("area.union_sampling",
                "scope" => "same_depth_group_before_quantization",
                "rings" => members.len(), "disks" => members.iter().filter(|n| n.arc.is_some()).count(),
                "segmented" => members.iter().filter(|n| n.curve_segments.is_some()).count(),
                "recovered" => members.iter().filter(|n| matches!(n.sampled_bound, Some(Ok(_)))).count(),
                "points" => steps.estimated, "weighted" => steps.weighted.is_some(), "area_bound" => bound.ok(),
                "unavailable" => bound.err());
        }
        if steps.estimated > MAX_OVERLAY_CONIC_POINTS {
            let (area, shapes) =
                batched_curve_union(members, steps, MAX_OVERLAY_CONIC_POINTS, &mut stats)?;
            if let Some(bound) = bound {
                stats.sample(bound);
            }
            return Some(Outcome {
                area,
                shapes,
                stats,
                curved: true,
            });
        }
        let mut point_budget = MAX_OVERLAY_CONIC_POINTS;
        let mut raw = Vec::with_capacity(members.len());
        for &node in members {
            let (pts, node_approx) =
                materialize_contour_node_for_overlay(node, steps, &mut point_budget)?;
            used_curve_discretization |= node_approx;
            raw.push(pts);
        }
        let mut group_stats = OverlayError::default();
        let (sampled, shapes) =
            solve_components(raw, acadrust::entities::HatchStyleType::Ignore, |bb, _| {
                group_stats.local_grid(bb)
            });
        // A pair of faces can share an extremal vertex without sharing any
        // interior. Keep integrated areas there, and the solver's shape count.
        let area = match members {
            // Distinct bounded faces from the same noded spline partition
            // share edges, not interiors. Rotation changes bbox overlap,
            // not additivity. Still use the overlay's connected shape count.
            [first, rest @ ..] if first.spline_partition.is_some()
                && rest.iter().all(|n| n.spline_partition == first.spline_partition) =>
            {
                members.iter().map(|n| n.area).sum()
            }
            [a, b]
                if a.is_curved
                    && b.is_curved
                    && a.arc.is_none()
                    && b.arc.is_none()
                    && a.curve_segments.is_none()
                    && b.curve_segments.is_none()
                    && (0..2).any(|axis| {
                        a.bbox[axis + 2] <= b.bbox[axis] || b.bbox[axis + 2] <= a.bbox[axis]
                    }) =>
            {
                a.area + b.area
            }
            _ => {
                if let Some(bound) = bound {
                    group_stats.sample(bound);
                }
                stats = group_stats;
                sampled
            }
        };
        Some(Outcome {
            area,
            shapes,
            curved: used_curve_discretization,
            stats,
        })
    }
}

pub(super) const MAX_OVERLAY_INTERVALS: usize = 16;

/// Whether `batched_curve_union` runs out of intervals on rings of these lengths.
/// This assumes that later unions retain no points. Retained points only shorten
/// an interval, so the real sweep never gets further: `true` proves that it fails.
pub(super) fn sweep_must_fail(
    lengths: &[usize],
    mut remaining: usize,
    flushes: usize,
    limit: usize,
) -> bool {
    let mut used = flushes;
    for &n in lengths {
        if n > remaining {
            used += 1;
            if used >= MAX_OVERLAY_INTERVALS || n > limit {
                crate::cad_trace!("area.overlay_refused", "flushes" => flushes, "rings" => lengths.len());
                return true;
            }
            remaining = limit;
        }
        remaining -= n;
    }
    false
}

fn ring_edges(pts: &[[f64; 2]]) -> impl Iterator<Item = ([f64; 2], [f64; 2])> + '_ {
    pts.iter()
        .copied()
        .zip(pts.iter().copied().cycle().skip(1))
        .filter(|(a, b)| a != b)
}

// The overlay can split both edges at a crossing or a collinear overlap.
// Charge the same 16 units per candidate as mixed_curve_intersections. Query
// before inserting each ring so we never count self-pairs or store a pair list.
fn admit_straight_edges(members: &[&ContourNode], budget: &OverlayBudget) -> bool {
    use std::ops::ControlFlow;
    let mut rings = members
        .iter()
        .filter(|n| !n.is_curved && n.arc.is_none() && n.curve_segments.is_none())
        .peekable();
    let mut previous = RTree::<Rectangle<[f64; 2]>>::new();
    while let Some(node) = rings.next() {
        if previous.size() > 0 {
            for (a, b) in ring_edges(&node.pts) {
                let result = previous.locate_in_envelope_intersecting_int(AABB::from_corners(a, b), |_| {
                    if budget.loop_work.charge_work(16, "boolean_overlay") {
                        ControlFlow::Continue(())
                    } else {
                        ControlFlow::Break(())
                    }
                });
                if result.is_break() {
                    return false;
                }
            }
        }
        if rings.peek().is_some() {
            for (a, b) in ring_edges(&node.pts) {
                previous.insert(Rectangle::from_corners(a, b));
            }
        }
    }
    true
}

pub(super) fn evaluate(
    nodes: &[&ContourNode],
    stats: &mut OverlayError,
    budget: &OverlayBudget,
    #[cfg(any(test, feature = "test-probes"))] mut trace: Option<&mut area_trace::Component>,
    #[cfg(any(test, feature = "test-probes"))] depth: usize,
) -> Option<(f64, usize, bool)> {
    let groups: Vec<Vec<usize>> = partition_by_bounds(nodes.len(), 0.0, |i| nodes[i].bbox)
        .into_iter()
        .flat_map(|g| {
            if g.len() <= 1 {
                vec![g]
            } else {
                refine_overlapping_subgroups(nodes, &g)
            }
        })
        .collect();
    let mut total = 0.;
    let mut count = 0;
    let mut curved = false;
    // Limit both scratch space and task count. Oversized jobs run alone.
    const WINDOW: usize = 64;
    const POINTS: usize = MAX_OVERLAY_CONIC_POINTS / 8;
    let mut work = groups.into_iter().peekable();
    let mut jobs = Vec::new();
    while work.peek().is_some() {
        if cad_kernel::request_ctx::request_cancelled() || budget.loop_work.is_exceeded() {
            return None;
        }
        jobs.clear();
        let mut points = 0usize;
        let mut unions = 0;
        while let Some(group) = work.peek() {
            if group.len() == 1 && jobs.is_empty() {
                if !budget.loop_work.charge_work(1, "boolean_overlay") {
                    return None;
                }
                let node = nodes[group[0]];
                total += node.area;
                count += 1;
                #[cfg(any(test, feature = "test-probes"))]
                if let Some(t) = trace.as_deref_mut() {
                    t.record(depth, &[node], node.area, "single");
                }
                work.next();
                continue;
            }
            let members: Vec<_> = group.iter().map(|&i| nodes[i]).collect();
            let multi = group.len() > 1;
            let has_curve = multi
                && members
                    .iter()
                    .any(|n| n.is_curved || n.arc.is_some() || n.curve_segments.is_some());
            let steps = if multi {
                union_overlay_steps(&members)
            } else {
                OverlaySampling {
                    uniform: 0,
                    weighted: None,
                    estimated: 0,
                }
            };
            if !jobs.is_empty() && points.saturating_add(steps.estimated) > POINTS {
                break;
            }
            if multi {
                let union_pts = if has_curve {
                    steps.estimated
                } else {
                    members.iter().map(|n| n.pts.len()).sum::<usize>()
                };
                if !budget
                    .loop_work
                    .charge_work((union_pts as u64).saturating_mul(2).max(4), "boolean_overlay")
                {
                    return None;
                }
            } else if !budget.loop_work.charge_work(1, "boolean_overlay") {
                return None;
            }
            if has_curve && !budget.charge(steps.estimated) {
                return None;
            }
            if multi && !admit_straight_edges(&members, budget) {
                return None;
            }
            work.next();
            points += steps.estimated;
            unions += usize::from(multi);
            jobs.push(Job {
                members,
                steps,
                curved: has_curve,
            });
            if jobs.len() >= WINDOW || points >= POINTS {
                break;
            }
        }
        let parallel = !budget.loop_work.is_active()
            && unions >= 2
            && points >= 2048
            && cad_runtime::compute_pool::compute_pool_threads()
                .unwrap_or_else(rayon::current_num_threads)
                > 1;
        let room = parallel
            .then(|| crate::memory_budget::try_scratch(points * 128))
            .flatten();
        let results: Vec<_> = if room.is_some() {
            crate::cad_trace!("area.parallel_groups", "unions"=>unions, "points"=>points);
            let request = cad_kernel::request_ctx::RequestContext::capture();
            cad_runtime::compute_pool::run_in_compute_pool(|| {
                jobs.par_iter()
                    .map(|job| request.run(|| job.solve()))
                    .collect()
            })
        } else {
            jobs.iter().map(Job::solve).collect()
        };
        for (_job, result) in jobs.iter().zip(results) {
            let r = result?;
            #[cfg(any(test, feature = "test-probes"))]
            if let Some(t) = trace.as_deref_mut() {
                let method = if _job.members.len() == 1 {
                    "single"
                } else if _job.steps.estimated > MAX_OVERLAY_CONIC_POINTS {
                    "batch"
                } else {
                    "union"
                };
                t.record(depth, &_job.members, r.area, method);
            }
            stats.merge(r.stats, 1.);
            total += r.area;
            count += r.shapes;
            curved |= r.curved;
        }
    }
    Some((total, count, curved))
}

#[test]
fn straight_overlay_charges_closing_edges_and_collinear_spans_once() {
    let square = |x: f64| {
        ContourNode::new(
            vec![[x, 0.], [x + 2., 0.], [x + 2., 2.], [x, 2.]],
            [x, 0., x + 2., 2.],
            4.,
            None,
            0.,
        )
    };
    let a = square(0.);
    let b = square(1.);
    let mut curved = square(0.);
    curved.is_curved = true;
    // Two collinear spans and four perpendicular contacts, two on b's closing edge.
    let limit = 6 * 16;
    let budget = OverlayBudget::with_work_limit(limit);
    assert!(admit_straight_edges(&[&a, &curved, &b], &budget));
    assert_eq!(budget.loop_work.work_used(), limit);

    // The implicit ceiling must work even when no custom budget is active.
    let default = OverlayBudget::default();
    let work = &default.loop_work;
    assert!(work.charge_work(work.effective_work_limit() - limit + 1, "previous_space"));
    assert!(!admit_straight_edges(&[&b, &a], &default));
    assert!(work.is_exceeded());
}

#[test]
fn sweep_refusal_at_its_extremes() {
    // Nothing to place, or only empty rings, never needs another interval.
    assert!(!sweep_must_fail(&[], 0, 0, 0));
    assert!(!sweep_must_fail(&[0, 0], 0, 0, 0));
    // A ring fits exactly, or is longer than any interval.
    assert!(!sweep_must_fail(&[4], 4, 0, 4));
    assert!(sweep_must_fail(&[5], 4, 0, 4));
    // Sixteen full intervals fit; a seventeenth does not.
    let full = [4; MAX_OVERLAY_INTERVALS + 1];
    assert!(!sweep_must_fail(&full[1..], 4, 0, 4));
    assert!(sweep_must_fail(&full, 4, 0, 4));
    // Earlier flushes count against the same sixteen intervals.
    let last = MAX_OVERLAY_INTERVALS - 1;
    assert!(!sweep_must_fail(&[4, 4], 4, last - 1, 4));
    assert!(sweep_must_fail(&[4, 4], 4, last, 4));
    assert!(!sweep_must_fail(&[4], 4, last, 4));
    // Retained points only shrink the current interval; the next one is empty.
    assert!(!sweep_must_fail(&[3], 2, last - 1, 4));
    assert!(sweep_must_fail(&[3], 2, last, 4));
    // Counts at the top of usize neither overflow nor refuse.
    assert!(!sweep_must_fail(&[usize::MAX, 1], usize::MAX, 0, usize::MAX));
}

#[test]
fn overlapping_instances_are_unioned_in_order_with_or_without_scratch() {
    let mut nodes = Vec::new();
    for x in [0., 10., 20., 30.] {
        for cx in [x, x + 1.] {
            let arc = crate::transform::ProjectedArc {
                center: (cx, 0.),
                u: (1., 0.),
                v: (0., 1.),
                start: 0.,
                sweep: TAU,
            };
            nodes.push(ContourNode::new(
                overlay_conic(&arc, 32),
                [cx - 1., -1., cx + 1., 1.],
                PI,
                Some(arc),
                1e-9,
            ));
        }
    }
    let refs: Vec<_> = nodes.iter().collect();
    let run = |threads, limit| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap()
            .install(|| {
                crate::memory_budget::with_test_limit(limit, || {
                    let mut stats = OverlayError::default();
                    let result =
                        evaluate(&refs, &mut stats, &OverlayBudget::default(), None, 0).unwrap();
                    assert_eq!(result.1, 4);
                    assert!(result.2);
                    let expected = 4. * (4. * PI / 3. + 3_f64.sqrt() / 2.);
                    assert!((result.0 - expected).abs() < 2e-5);
                    (result, serde_json::to_string(&stats).unwrap())
                })
            })
    };
    let serial = run(1, usize::MAX);
    assert_eq!(serial, run(4, usize::MAX));
    assert_eq!(serial, run(4, 0));
    let mut budget = OverlayBudget::default();
    budget.limit = union_overlay_steps(&refs[..2]).estimated;
    assert!(evaluate(&refs, &mut OverlayError::default(), &budget, None, 0).is_none());
    assert!(budget.exhausted());
}
