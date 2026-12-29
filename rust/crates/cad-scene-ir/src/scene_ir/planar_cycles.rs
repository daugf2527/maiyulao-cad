//! Extracted from `scene_ir.rs` — pure mechanical move, no behavior change.
use super::*;

// ---------------------------------------------------------------------------
// Open-segment RTree noding & planar minimal-cycle extraction + i_overlay
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct OpenSeg {
    pub origin: Option<EdgeSource>,
    pub a: (f64, f64),
    pub b: (f64, f64),
    pub layer: Arc<str>,
    /// Exact Green's-theorem signed circular-segment area correction between directed edge `a -> b`
    /// and its straight chord `a -> b` (`0.0` for straight segments).
    pub delta_area: f64,
    /// Exact arc length along `a -> b` (`None` or `<= 0.0` falls back to straight chord length).
    pub exact_len: f64,
    /// True when this segment came from a discretized curve approximation (e.g. open SPLINE,
    /// non-analytic ELLIPSE/ARC chord, or a chord split at an internal intersection), so any
    /// cycle stitched from it is `Approximate`.
    pub is_approx: bool,
    /// Exact sub-arc geometry along `a -> b` when the segment originates from an unsplit `ARC` /
    /// `ELLIPSE` / open bulge edge so stitched curved loops preserve full conic accuracy during
    /// polygonal Boolean overlays.
    pub src_arc: Option<crate::transform::ProjectedArc>,
}

pub fn chord_angle_offset(sweep: f64, t: f64) -> Option<f64> {
    if !sweep.is_finite() || !(0.0..=1.0).contains(&t) { return None; }
    if t == 0.0 { return Some(0.0); }
    if t == 1.0 { return Some(sweep); }
    let h = sweep * 0.5;
    if h.abs() >= PI * 0.5 { return None; }
    Some(h + ((2.0 * t - 1.0) * h.sin()).asin())
}

impl OpenSeg {
    /// Map a chord fraction to the point above it in the source circle's
    /// coordinate system. The affine projection preserves this partition.
    /// The area from A to the cut is a circular segment plus triangle AQM,
    /// where Q lies on the arc and M remains the shared graph vertex.
    pub fn arc_partition(&self, t: f64) -> Option<(f64, f64, f64)> {
        let arc = self.src_arc?;
        if t == 0.0 { return Some((0.0, 0.0, 0.0)); }
        if t == 1.0 { return Some((arc.sweep, self.delta_area, self.exact_len)); }
        let h = arc.sweep * 0.5;
        let q = chord_angle_offset(arc.sweep, t)?;
        let triangle = 2.0 * t * (q * 0.5).sin() * h.sin() * (h - q * 0.5).sin();
        let area = arc.det() * (0.5 * (q - q.sin()) + triangle);
        let len = ArcMetric::xy(arc.u, arc.v).length(arc.start, q);
        (area.is_finite() && len.is_finite()).then_some((q, area, len))
    }

    #[inline]
    pub fn straight(a: (f64, f64), b: (f64, f64), layer: impl Into<Arc<str>>) -> Self {
        Self {
            origin: None,
            a,
            b,
            layer: layer.into(),
            delta_area: 0.0,
            exact_len: 0.0,
            is_approx: false,
            src_arc: None,
        }
    }
}

pub struct StitchedCycleLocal {
    pub origins: LoopOrigins,
    pub line_resolution: f64,
    pub pts: Vec<[f64; 2]>,
    pub layer: String,
    pub is_mixed: bool,
    pub reuse_for_layer: bool,
    pub source_layers: Vec<String>,
    pub used_approx: bool,
    pub exact_area: Option<f64>,
    pub exact_perim: Option<f64>,
    pub curve_segments: Option<Vec<PolyCurveSeg>>,
    pub tagged_edge_count: usize,
}

/// Keep the CAD coordinate convention (positive for a counterclockwise turn).
#[inline]
pub fn orient2d_pt(a: (f64, f64), b: (f64, f64), c: (f64, f64)) -> f64 {
    let coord = |(x, y)| robust::Coord { x, y };
    robust::orient2d(coord(a), coord(b), coord(c))
}

/// Use geo for the topological decision. A rounded XY intersection may
/// land on an endpoint, so keep the source fraction in determinant form.
pub fn proper_line_crossing(
    a: (f64, f64), b: (f64, f64), c: (f64, f64), d: (f64, f64),
) -> bool {
    use geo::line_intersection::line_intersection;
    line_intersection(geo::Line::new(a, b), geo::Line::new(c, d))
        .is_some_and(|hit| hit.is_proper())
}

pub fn noding_budget_ms() -> u64 {
    cad_runtime::runtime_config::RuntimeConfig::from_env().noding_budget_ms
}

#[derive(Default, Clone, Copy)]
pub struct FacePolicy<'a> {
    pub polygon_plane: Option<(&'a NormalizedScene, Result<f64, &'static str>)>,
    pub strict_split: bool,
    pub strict_cluster: bool,
    pub small_faces: bool,
    pub minimal: bool,
}

impl FacePolicy<'_> {
    pub const LINE: Self = Self {
        polygon_plane: None,
        strict_split: true, strict_cluster: true, small_faces: true, minimal: true,
    };

    pub fn measurement() -> Self {
        #[cfg(any(test, feature = "test-probes"))]
        return Self {
            polygon_plane: None,
            strict_split: layer_probe::review_option("split"),
            strict_cluster: layer_probe::review_option("cluster"),
            small_faces: layer_probe::review_option("area"),
            minimal: layer_probe::review_option("faces"),
        };
        #[cfg(not(any(test, feature = "test-probes")))]
        Self::default()
    }
}

// Split-parameter scratch is reserved for a fixed worker count so the memory
// budget verdict does not depend on the rayon pool size.
const NODING_SCRATCH_WORKERS: usize = 8;

// Stitch uses one millionth of the local diagonal as its drafting tolerance.
pub fn local_roundoff(tol: f64) -> f64 {
    tol * 1e6 * (512.0 * f64::EPSILON)
}

#[inline]
fn check_noding_cancelled(
    flag: Option<&cad_kernel::request_ctx::CancelFlag>,
    tripped: &std::sync::atomic::AtomicBool,
) -> bool {
    if flag.is_some_and(|f| f.load(std::sync::atomic::Ordering::Acquire)) {
        tripped.store(true, std::sync::atomic::Ordering::Relaxed);
        return true;
    }
    false
}

/// Node local segments with scale-relative tolerances and robust orientation tests.
#[allow(clippy::too_many_arguments)]
pub(super) fn node_open_segments_local_with_limits(
    segments: &[OpenSeg],
    snap_tol: f64,
    eps_len: f64,
    budget_ms: Option<u64>,
    max_total_splits: usize,
    max_pair_checks: Option<u64>,
    precision: Option<&spline_nodes::Precision>,
    strict_split: bool,
) -> (Vec<OpenSeg>, Option<String>) {
    let n = segments.len();
    if n < 2 {
        return (segments.to_vec(), None);
    }
    if budget_ms == Some(0) || max_pair_checks == Some(0) {
        return (
            segments.to_vec(),
            Some(format!(
                "loop_noding_budget_exceeded(n_segments={n}, processed=0)"
            )),
        );
    }
    // Purely deterministic operation step budget (zero wall-clock Instant::now() non-determinism).
    let mut eff_max_pair_checks: u64 = max_pair_checks.unwrap_or_else(|| {
        budget_ms
            .map(|ms| ms.saturating_mul(200).min(6_000_000).max(1))
            .unwrap_or(6_000_000)
    });

    let aligned = match arc_overlap::align(segments, max_total_splits, &mut eff_max_pair_checks) {
        Ok(arcs) => arcs,
        Err(reason) => return (Vec::new(), Some(reason)),
    };
    let segments = aligned.as_ref().map_or(segments, |a| a.segments.as_slice());
    let max_total_splits = max_total_splits - (segments.len() - n);
    let n = segments.len();
    let items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = segments
        .iter()
        .enumerate()
        .map(|(i, s)| {
            GeomWithData::new(
                Rectangle::from_corners(
                    [s.a.0.min(s.b.0), s.a.1.min(s.b.1)],
                    [s.a.0.max(s.b.0), s.a.1.max(s.b.1)],
                ),
                i,
            )
        })
        .collect();
    let tree = RTree::bulk_load(items);
    let mut splits: Vec<Vec<f64>> = vec![Vec::new(); n];
    let t_eps = if strict_split || precision.is_some() { 64. * f64::EPSILON } else { 1e-6 };
    let margin = snap_tol.max(eps_len);
    let margin = if strict_split { local_roundoff(margin) } else { margin };
    let min_seg = if strict_split {
        margin
    } else {
        (precision.map_or(eps_len, |p| p.tol) * 0.01).max(f64::MIN_POSITIVE)
    };
    let min_seg2 = min_seg * min_seg;
    // Precompute segment geometry once in O(n) (dx, dy, len, inv_len2, half-plane bound, inflated AABB)
    // to avoid repeated `hypot`/divisions inside the candidate loop.
    let mut seg_dx = Vec::with_capacity(n);
    let mut seg_dy = Vec::with_capacity(n);
    let mut seg_lens = Vec::with_capacity(n);
    let mut seg_inv_len2 = Vec::with_capacity(n);
    let mut seg_m = Vec::with_capacity(n);
    let mut seg_bb = Vec::with_capacity(n);
    for s in segments {
        let dx = s.b.0 - s.a.0;
        let dy = s.b.1 - s.a.1;
        let len2 = dx * dx + dy * dy;
        let len = len2.sqrt();
        seg_dx.push(dx);
        seg_dy.push(dy);
        seg_lens.push(len);
        seg_inv_len2.push(if len2 > min_seg2 { 1.0 / len2 } else { 0.0 });
        seg_m.push(margin * len);
        seg_bb.push([
            s.a.0.min(s.b.0) - margin,
            s.a.1.min(s.b.1) - margin,
            s.a.0.max(s.b.0) + margin,
            s.a.1.max(s.b.1) + margin,
        ]);
    }

    let proj_t = |p: (f64, f64), idx: usize, limit2: f64| -> Option<f64> {
        let bb = seg_bb[idx];
        if p.0 < bb[0] || p.0 > bb[2] || p.1 < bb[1] || p.1 > bb[3] {
            return None;
        }
        let inv_len2 = seg_inv_len2[idx];
        if inv_len2 == 0.0 {
            return None;
        }
        let a = segments[idx].a;
        let dx = seg_dx[idx];
        let dy = seg_dy[idx];
        let t = ((p.0 - a.0) * dx + (p.1 - a.1) * dy) * inv_len2;
        if t <= t_eps || t >= 1.0 - t_eps {
            return None;
        }
        let ex = p.0 - (a.0 + t * dx);
        let ey = p.1 - (a.1 + t * dy);
        if ex * ex + ey * ey <= limit2 {
            Some(t)
        } else {
            None
        }
    };

    let check_pair = |i: usize, j: usize, out_i: &mut Vec<f64>| {
        if precision.is_some_and(|p| p.contains(&segments[i]) && p.contains(&segments[j])
            && p.already_noded
            && segments[i].origin.map(|s| s.chord[0]) != segments[j].origin.map(|s| s.chord[0])) {
            // Both source intervals were already cut at their Curvo contacts.
            return;
        }
        let l1 = seg_lens[i];
        let l2 = seg_lens[j];
        if l2 <= min_seg {
            return;
        }
        let a = segments[i].a;
        let b = segments[i].b;
        let c = segments[j].a;
        let d = segments[j].b;
        let m1 = seg_m[i];
        let o1 = orient2d_pt(a, b, c);
        let o2 = orient2d_pt(a, b, d);
        // Exact half-plane rejection theorem: if both endpoints of `cd` lie strictly on the same
        // side of infinite line `ab` by > `margin`, then neither strict crossing, endpoint projection,
        // nor near-crossing within `margin` is geometrically possible.
        if (o1 > m1 && o2 > m1) || (o1 < -m1 && o2 < -m1) {
            return;
        }
        let o3 = orient2d_pt(c, d, a);
        let o4 = orient2d_pt(c, d, b);
        let m2 = seg_m[j];
        if (o3 > m2 && o4 > m2) || (o3 < -m2 && o4 < -m2) {
            return;
        }

        if proper_line_crossing(a, b, c, d) {
            let t = o3 / (o3 - o4);
            if t > t_eps && t < 1.0 - t_eps {
                out_i.push(t);
            }
        } else {
            // Exact perpendicular-distance gate: `|orient2d(a,b,p)| / l1` IS the distance from `p` to
            // line `ab`, so `proj_t(p, i)` can only succeed when `|o| <= margin * l1`.
            // A verified narrow loop can be thinner than the drawing snap
            // tolerance. Keep interior spline samples off the crossing line.
            let margin = precision.filter(|p| !p.already_noded
                && (p.contains(&segments[i]) || p.contains(&segments[j])))
                .map_or(margin, |p| p.tol.min(margin));
            let limit2 = margin * margin;
            let mut hit_proj = false;
            if o1.abs() <= m1 {
                if let Some(t) = proj_t(c, i, limit2) {
                    out_i.push(t);
                    hit_proj = true;
                }
            }
            if o2.abs() <= m1 {
                if let Some(t) = proj_t(d, i, limit2) {
                    out_i.push(t);
                    hit_proj = true;
                }
            }
            hit_proj |= (o3.abs() <= m2 && proj_t(a, j, limit2).is_some())
                || (o4.abs() <= m2 && proj_t(b, j, limit2).is_some());
            if !hit_proj {
                let denom = o3 - o4;
                let denom_u = o1 - o2;
                if denom.abs() > 1e-12 * l1 * l2 && denom_u.abs() > 1e-12 * l1 * l2 {
                    let t = o3 / denom;
                    let u = o1 / denom_u;
                    let tol_t = margin / l1;
                    let tol_u = margin / l2;
                    if t >= -tol_t && t <= 1.0 + tol_t && u >= -tol_u && u <= 1.0 + tol_u {
                        if t > t_eps && t < 1.0 - t_eps {
                            out_i.push(t);
                        }
                    }
                }
            }
        }
    };

    // A worker owns one edge at a time. Evaluate each candidate in both
    // directions so no cross-worker list of raw contacts has to survive.
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    let pairs = AtomicU64::new(0);
    let rev_pairs = AtomicU64::new(0);
    let raw = AtomicUsize::new(0);
    let unique = AtomicUsize::new(0);
    let workers = NODING_SCRATCH_WORKERS.min(n);
    let scratch = max_total_splits.min(n.saturating_mul(n.saturating_sub(1)).saturating_mul(2))
        .saturating_mul(std::mem::size_of::<f64>())
        .saturating_add(workers.saturating_mul(n).saturating_mul(4 * std::mem::size_of::<f64>()));
    let _split_workspace = match crate::memory_budget::reserve("split parameters", scratch) {
        Ok(guard) => guard,
        Err(reason) => return (Vec::new(), Some(reason)),
    };
    // Gather and the pair recount walk the same candidates, so their filters cannot drift.
    let pair_candidates = |i: usize| {
        let bb = seg_bb[i];
        let env = AABB::from_corners([bb[0], bb[1]], [bb[2], bb[3]]);
        let lens = &seg_lens;
        tree.locate_in_envelope_intersecting(env)
            .map(|c| c.data)
            .filter(move |&j| j != i && lens[j] > min_seg)
    };
    let capped_pair_count = |i: usize| -> u64 {
        if seg_lens[i] <= min_seg {
            return 0;
        }
        let cap = usize::try_from(eff_max_pair_checks).unwrap_or(usize::MAX).saturating_add(1);
        pair_candidates(i).filter(|&j| j > i).take(cap).count() as u64
    };
    let cancel_flag = cad_kernel::request_ctx::current_request();
    let cancelled = std::sync::atomic::AtomicBool::new(false);
    let gather = |(i, sp): (usize, &mut Vec<f64>)| -> Result<(), String> {
        if check_noding_cancelled(cancel_flag.as_ref(), &cancelled) { return Err("cancelled".to_string()); }
        if seg_lens[i] <= min_seg { return Ok(()); }
        let (mut checks, mut rev_checks, mut iter) = (0u64, 0u64, 0u64);
        for j in pair_candidates(i) {
            iter += 1;
            if iter.is_multiple_of(256) && check_noding_cancelled(cancel_flag.as_ref(), &cancelled) {
                return Err("cancelled".to_string());
            }
            let c = if j > i { &mut checks } else { &mut rev_checks };
            *c += 1;
            if *c > eff_max_pair_checks { break; }
            check_pair(i, j, sp);
        }
        let fwd_over = pairs.fetch_add(checks, Ordering::Relaxed) + checks > eff_max_pair_checks;
        let rev_over = rev_pairs.fetch_add(rev_checks, Ordering::Relaxed) + rev_checks > eff_max_pair_checks;
        if fwd_over || rev_over { return Err(format!("loop_noding_budget_exceeded(n_segments={n}, pair_limit={eff_max_pair_checks})")); }
        if sp.is_empty() { return Ok(()); }
        raw.fetch_add(sp.len(), Ordering::Relaxed);
        sp.sort_unstable_by(f64::total_cmp);
        // A cut inside an already verified endpoint cluster would be
        // merged back immediately, but lose the entire source correction.
        let endpoint_eps = precision.filter(|p| p.contains(&segments[i])
            && segments[i].exact_len > 0. && segments[i].src_arc.is_none())
            .map_or(t_eps, |p| t_eps.max(p.tol / seg_lens[i]));
        let mut last = 0.0;
        sp.retain(|&t| {
            if t > endpoint_eps && t - last > t_eps && 1.0 - t > endpoint_eps {
                last = t;
                true
            } else {
                false
            }
        });
        sp.shrink_to_fit();
        if unique.fetch_add(sp.len(), Ordering::Relaxed) + sp.len() > max_total_splits {
            return Err(format!("loop_noding_budget_exceeded(n_segments={n}, split_limit={max_total_splits})"));
        }
        Ok(())
    };
    let collected = if n >= 2048 && max_pair_checks.is_none() {
        cad_runtime::compute_pool::run_in_compute_pool(|| {
            splits.par_iter_mut().enumerate().try_for_each(gather)
        })
    } else {
        splits.iter_mut().enumerate().try_for_each(gather)
    };
    let total_splits = unique.into_inner();
    let raw = raw.into_inner();
    if raw > 100_000 {
        crate::cad_trace!("topo.split_counts", "raw" => raw, "unique" => total_splits,
            "pairs" => pairs.into_inner());
    }
    if collected.is_err() {
        if cancelled.load(Ordering::Relaxed) || check_noding_cancelled(cancel_flag.as_ref(), &cancelled) {
            return (Vec::new(), Some("cancelled".to_string()));
        }
        // Which budget a worker hit first depends on scheduling. Decide from the
        // input instead: gather's pair count never exceeds this capped sum, so a
        // sum over the budget means the pair budget overflowed (it wins when both
        // do). The sum runs in index order and stops once it exceeds the budget,
        // so the recount costs at most eff_max_pair_checks + 1 counted candidates.
        let pair_over = (0..n)
            .try_fold(0u64, |acc, i| {
                let sum = acc.saturating_add(capped_pair_count(i));
                if sum > eff_max_pair_checks {
                    std::ops::ControlFlow::Break(())
                } else {
                    std::ops::ControlFlow::Continue(sum)
                }
            })
            .is_break();
        let reason = if pair_over {
            format!("loop_noding_budget_exceeded(n_segments={n}, pair_limit={eff_max_pair_checks})")
        } else {
            format!("loop_noding_budget_exceeded(n_segments={n}, split_limit={max_total_splits})")
        };
        return (Vec::new(), Some(reason));
    }
    let _output = match crate::memory_budget::reserve(
        "split segments", total_splits.saturating_mul(std::mem::size_of::<OpenSeg>()),
    ) {
        Ok(guard) => guard,
        Err(reason) => return (Vec::new(), Some(reason)),
    };
    let mut out = Vec::with_capacity(n + total_splits);
    for (i, seg) in segments.iter().enumerate() {
        let sp = &splits[i];
        if sp.is_empty() {
            if seg_lens[i] > min_seg {
                out.push(seg.clone());
            }
            continue;
        }
        // Stream the existing cuts, retaining source endpoints exactly.
        let was_curved_split =
            seg.delta_area.abs() > 0.0 || seg.exact_len > 0.0 || seg.src_arc.is_some();
        let mut prev = seg.arc_partition(0.0);
        let (mut t0, mut pa) = (0., seg.a);
        for t1 in sp.iter().copied().chain(std::iter::once(1.)) {
            let dt = t1 - t0;
            let end = seg.arc_partition(t1);
            let part = match (seg.src_arc, prev, end) {
                (Some(arc), Some((q0, a0, l0)), Some((q1, a1, l1))) if l1 > l0 => {
                    Some((a1 - a0, l1 - l0, Some(crate::transform::ProjectedArc {
                        start: arc.start + q0, sweep: q1 - q0, ..arc
                    })))
                }
                _ => None,
            };
            prev = end;
            let pb = if t1 == 1. {
                seg.b
            } else {
                (seg.a.0 + seg_dx[i] * t1, seg.a.1 + seg_dy[i] * t1)
            };
            if (pb.0 - pa.0).hypot(pb.1 - pa.1) > min_seg {
                // A subsequent graph cut has a chord fraction, not a
                // verified spline parameter. Never prorate a Green integral.
                let (delta_area, exact_len, src_arc) = part.unwrap_or_else(|| {
                    if seg.is_approx && seg.src_arc.is_none() {
                        (0., 0., None)
                    } else {
                        (seg.delta_area * dt, seg.exact_len * dt, None)
                    }
                });
                out.push(OpenSeg {
                    origin: seg.origin.map(|s| s.portion(t0, t1)),
                    a: pa,
                    b: pb,
                    layer: seg.layer.clone(),
                    delta_area,
                    exact_len,
                    is_approx: seg.is_approx || was_curved_split,
                    src_arc,
                });
            }
            (t0, pa) = (t1, pb);
        }
    }
    (out, None)
}



/// The caller removes self-loops and merges parallel edges (including reversed
/// contributors). On this simple graph every dangling tree edge is a bridge.
pub fn prune_dangles_and_bridges(v_count: usize, edges: &[(usize, usize)]) -> Vec<bool> {
    use petgraph::{algo::bridges, graph::{NodeIndex, UnGraph}, visit::EdgeRef};
    if edges.len() < 3 {
        return vec![false; edges.len()];
    }
    let mut graph = UnGraph::<(), (), usize>::with_capacity(v_count, edges.len());
    for _ in 0..v_count {
        graph.add_node(());
    }
    // No removals, so graph edge IDs index the original provenance arrays.
    for &(u, v) in edges {
        debug_assert!(u < v && v < v_count);
        graph.add_edge(NodeIndex::new(u), NodeIndex::new(v), ());
    }
    let mut alive = vec![true; edges.len()];
    for bridge in bridges(&graph) {
        alive[bridge.id().index()] = false;
    }
    alive
}

pub fn surviving_components(nodes: usize, pairs: &[(usize, usize)], alive: &[bool]) -> Vec<usize> {
    debug_assert_eq!(pairs.len(), alive.len());
    let mut sets = UnionFind::new(nodes);
    for (&(u, v), &keep) in pairs.iter().zip(alive) {
        if keep {
            sets.union(u, v);
        }
    }
    crate::components::first_members(sets)
}

#[test]
pub fn bridge_mask_matches_edge_deletion_on_all_five_vertex_graphs() {
    let pairs: Vec<_> = (0..5).flat_map(|u| ((u + 1)..5).map(move |v| (u, v))).collect();
    for bits in 0..(1usize << pairs.len()) {
        let edges: Vec<_> = pairs.iter().enumerate()
            .filter_map(|(i, &pair)| (bits & (1 << i) != 0).then_some(pair)).collect();
        let alive = prune_dangles_and_bridges(5, &edges);
        let roots = surviving_components(5, &edges, &alive);
        let mut reachable = [1u8, 2, 4, 8, 16];
        for (&(u, v), &keep) in edges.iter().zip(&alive) {
            if keep {
                reachable[u] |= 1 << v;
                reachable[v] |= 1 << u;
            }
        }
        for k in 0..5 {
            for i in 0..5 {
                if reachable[i] & (1 << k) != 0 {
                    reachable[i] |= reachable[k];
                }
            }
        }
        assert_eq!(roots, reachable.map(|r| r.trailing_zeros() as usize), "{edges:?}");
        for (omit, &(a, b)) in edges.iter().enumerate() {
            let mut connected = crate::components::UnionFind::new(5);
            for (id, &(u, v)) in edges.iter().enumerate() {
                if id != omit {
                    connected.union(u, v);
                }
            }
            assert_eq!(alive[omit], connected.equiv(a, b), "{edges:?}, edge {omit}");
        }
    }
}

#[test]
fn clique_endpoint_clustering_matches_bruteforce_and_survives_dense_blob() {
    let tol = 10.0_f64;
    let mut segs: Vec<OpenSeg> = Vec::new();
    // Deterministic scattered points straddling cell boundaries & (+/-2, +/-2) corners.
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next_u = || {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((state >> 11) as f64) / ((1u64 << 53) as f64)
    };
    for _ in 0..80 {
        let a = (next_u() * 45.0, next_u() * 45.0);
        let b = (next_u() * 45.0, next_u() * 45.0);
        segs.push(OpenSeg::straight(a, b, String::new()));
    }
    // Add two dense clusters separated by 1.05 * tol (must NOT merge) plus exact corner pair.
    for k in 0..25 {
        let f = (k as f64) * 0.01;
        segs.push(OpenSeg::straight((100.0 + f, 100.0 + f), (110.5 + f, 100.0 + f), String::new()));
    }
    segs.push(OpenSeg::straight((200.0, 200.0), (200.0 + tol * 0.705, 200.0 + tol * 0.705), String::new()));

    let pts: Vec<(f64, f64)> = segs.iter().flat_map(|s| [s.a, s.b]).collect();
    let mut uf_clique = UnionFind::new(pts.len());
    let cancelled = std::sync::atomic::AtomicBool::new(false);
    assert!(cluster_endpoints_uniform_clique(&segs, tol, &mut uf_clique, None, &cancelled));

    let mut uf_brute = UnionFind::new(pts.len());
    for i in 0..pts.len() {
        for j in (i + 1)..pts.len() {
            let dx = pts[j].0 - pts[i].0;
            let dy = pts[j].1 - pts[i].1;
            if dx * dx + dy * dy <= tol * tol {
                uf_brute.union(i, j);
            }
        }
    }
    let m1 = crate::components::first_members(uf_clique);
    let m2 = crate::components::first_members(uf_brute);
    assert_eq!(m1, m2, "clique grid diverged from exact brute-force Euclidean clustering");

    // Dense 3,000-point blob within a single tolerance disk must complete cleanly in one root.
    let blob: Vec<OpenSeg> = (0..1500)
        .map(|k| {
            let d = (k as f64) * 0.001;
            OpenSeg::straight((500.0 + d, 500.0 + d), (500.0 + d + 0.5, 500.0 + d + 0.5), String::new())
        })
        .collect();
    let mut uf_blob = UnionFind::new(blob.len() * 2);
    assert!(cluster_endpoints_uniform_clique(&blob, tol, &mut uf_blob, None, &cancelled));
    let root0 = uf_blob.find(0);
    assert!((0..(blob.len() * 2)).all(|idx| uf_blob.find(idx) == root0));
}

pub const MIXED_LAYER_ID: u32 = 0;

#[derive(Clone, Copy)]
pub struct EdgeCurveMeta {
    pub layer_id: u32,
    /// Directed signed Green's-theorem area correction along canonical `(u < v)`.
    pub delta_area_uv: f64,
    /// Exact arc length (`> 0` if curved, `0.0` if straight).
    pub exact_len: f64,
    pub has_curve: bool,
    pub is_approx: bool,
    pub endpoint_moved: bool,
    pub conflicting_geometry: bool,
    /// Exact sub-arc oriented along canonical `(u < v)`.
    pub src_arc_uv: Option<crate::transform::ProjectedArc>,
}

#[derive(Clone, Copy)]
pub struct FaceEdgeStep {
    pub layer_id: u32,
    pub edge_idx: u32,
    /// Signed Green's-theorem area correction in the direction of this half-edge.
    pub delta_area: f64,
    /// Exact edge length (`> 0` if curved, `0.0` if straight chord).
    pub exact_len: f64,
    pub has_curve: bool,
    pub is_approx: bool,
    pub endpoint_moved: bool,
    /// Exact sub-arc oriented in the direction of this half-edge.
    pub src_arc: Option<crate::transform::ProjectedArc>,
}

impl EdgeCurveMeta {
    pub fn step(&self, eid: usize, reverse: bool) -> FaceEdgeStep {
        FaceEdgeStep {
            layer_id: self.layer_id,
            edge_idx: eid as u32,
            delta_area: if reverse { -self.delta_area_uv } else { self.delta_area_uv },
            exact_len: self.exact_len,
            has_curve: self.has_curve,
            is_approx: self.is_approx,
            endpoint_moved: self.endpoint_moved,
            src_arc: if reverse { self.src_arc_uv.map(reverse_projected_arc) } else { self.src_arc_uv },
        }
    }
}

#[inline]
pub fn reverse_projected_arc(arc: crate::transform::ProjectedArc) -> crate::transform::ProjectedArc {
    crate::transform::ProjectedArc {
        center: arc.center,
        u: arc.u,
        v: arc.v,
        start: arc.start + arc.sweep,
        sweep: -arc.sweep,
    }
}

/// Preserve the (-pi, pi] branch cut. Pass original coordinates to robust
/// so near-collinear directions survive cancellation in endpoint subtraction.
#[inline]
pub fn cmp_polar_dir(origin: [f64; 2], a: [f64; 2], b: [f64; 2]) -> std::cmp::Ordering {
    let half = |[x, y]: [f64; 2]| {
        if y < origin[1] {
            0
        } else if y > origin[1] || x >= origin[0] {
            1
        } else {
            2
        }
    };
    half(a).cmp(&half(b)).then_with(|| {
        let turn = orient2d_pt(a.into(), b.into(), origin.into());
        0.0_f64.total_cmp(&turn)
    })
}

/// Decompose a closed DCEL face walk into elementary simple cycles at any repeated
/// (pinch / cut) vertices (`V6-11`), using O(1) reusable timestamp arrays (zero per-face hashing).
#[derive(Default)]
pub struct EdgeOrigins {
    pub primary: Vec<Option<EdgeSource>>,
    pub extra: FxHashMap<usize, Vec<EdgeSource>>,
    pub(super) moved: FxHashMap<usize, ([usize; 2], loop_measure::ChordMovement)>,
}

impl EdgeOrigins {
    // Opposite rays must continue the same source chord at an interior parameter.
    pub fn crosses(&self, [a, b, c, d]: [usize; 4]) -> bool {
        let sources = |he: usize| {
            let id = he / 2;
            self.primary[id].iter().chain(self.extra.get(&id).into_iter().flatten())
                .map(move |s| s.oriented(he & 1 != 0))
        };
        let through = |left, right| sources(left).any(|s| {
            let [t, end] = s.interval;
            t > 0. && t < 1. && sources(right).any(|r| {
                r.chord == s.chord && r.interval[0] == t
                    && (end - t) * (r.interval[1] - t) < 0.
            })
        });
        through(a, c) && through(b, d)
    }

    pub fn resolve(&self, nodes: &[usize], steps: &[FaceEdgeStep]) -> LoopOrigins {
        debug_assert_eq!(nodes.len(), steps.len());
        let mut origins = LoopOrigins::default();
        for (i, step) in steps.iter().enumerate() {
            let id = step.edge_idx as usize;
            if step.endpoint_moved {
                let evidence = origins.cluster.get_or_insert_with(Default::default);
                evidence.moved_edges += 1;
                if let Some(&(sample, movement)) = self.moved.get(&id) {
                    evidence.sample.get_or_insert(sample);
                    evidence.movement.add_edge(movement);
                } else {
                    evidence.movement.missing = true;
                }
            }
            let reverse = nodes[i] > nodes[(i + 1) % nodes.len()];
            if let Some(&Some(source)) = self.primary.get(id) {
                origins.edges.push((i, source.oriented(reverse)));
            }
            if let Some(more) = self.extra.get(&id) {
                origins.edges.extend(more.iter().map(|&s| (i, s.oriented(reverse))));
            }
        }
        origins
    }
}

#[allow(clippy::too_many_arguments)]
pub fn emit_simple_face(
    sub_nodes: &[usize],
    sub_steps: &[FaceEdgeStep],
    nodes: &[[f64; 2]],
    layer_table: &[String],
    coincident_edge_layers: &FxHashMap<usize, Vec<u32>>,
    edge_origins: &EdgeOrigins,
    v_layer_id: Option<u32>,
    eps_area: f64,
) -> Option<StitchedCycleLocal> {
    if sub_nodes.len() < 3 {
        return None;
    }
    let pts: Vec<[f64; 2]> = sub_nodes.iter().map(|&nid| nodes[nid]).collect();
    let mut sum_delta = 0.0_f64;
    let mut sum_len = 0.0_f64;
    let mut has_curve = false;
    let mut used_approx = false;
    let mut any_src_arc = false;
    let mut cyc_layer_id: Option<u32> = None;
    let mut tagged_edge_count = 0usize;
    let k = pts.len();
    for i in 0..k {
        let st = sub_steps[i];
        if v_layer_id == Some(st.layer_id) {
            tagged_edge_count += 1;
        }
        // Endpoint clustering affects certainty, not arc connector geometry.
        used_approx |= st.is_approx || st.endpoint_moved;
        if st.src_arc.is_some() {
            any_src_arc = true;
        } else if st.has_curve {
            // A split chord cannot be lifted off its intersection. Keep the other arcs.
            used_approx = true;
        }
        if st.has_curve {
            has_curve = true;
            sum_delta += st.delta_area;
            sum_len += st.exact_len;
        } else {
            let p0 = pts[i];
            let p1 = pts[(i + 1) % k];
            sum_len += (p1[0] - p0[0]).hypot(p1[1] - p0[1]);
        }
        cyc_layer_id = Some(match cyc_layer_id {
            None => st.layer_id,
            Some(prev) if prev == st.layer_id => prev,
            Some(_) => MIXED_LAYER_ID,
        });
    }
    let chord_area = contour_signed_area(&pts);
    if chord_area > eps_area {
        // A lifted arc can cross the opposite side of a thin chord face.
        // Never treat the reversed walk as another bounded face. Use the
        // actual noded boundary for area and overlay in this case.
        let signed = chord_area + sum_delta;
        let inverted = !signed.is_finite() || signed <= eps_area;
        if inverted {
            used_approx = true;
            crate::cad_trace!("topo.arc_orientation_conflict", "edges" => k,
                "chord_area" => chord_area, "lifted_area" => signed);
        }
        let lid_u32 = cyc_layer_id.unwrap_or(MIXED_LAYER_ID);
        let is_mixed = lid_u32 == MIXED_LAYER_ID;
        let lid = lid_u32 as usize;
        let source_layers = if is_mixed {
            let mut src_ids: Vec<u32> = Vec::new();
            for st in sub_steps {
                if st.layer_id != MIXED_LAYER_ID {
                    if !src_ids.contains(&st.layer_id) {
                        src_ids.push(st.layer_id);
                    }
                } else if let Some(list) = coincident_edge_layers.get(&(st.edge_idx as usize)) {
                    for &cid in list {
                        if cid != MIXED_LAYER_ID && !src_ids.contains(&cid) {
                            src_ids.push(cid);
                        }
                    }
                }
            }
            let mut names: Vec<String> = src_ids
                .into_iter()
                .filter_map(|id| layer_table.get(id as usize).cloned())
                .collect();
            names.sort();
            names.dedup();
            names
        } else {
            Vec::new()
        };
        let curve_segments = if any_src_arc && !inverted {
            let mut segs = Vec::with_capacity(k);
            for i in 0..k {
                if let Some(arc) = sub_steps[i].src_arc {
                    // Preserve the graph crossing in the overlay as well.
                    // Opposite connectors cancel when adjacent faces join.
                    if shallow::use_chord(arc.sweep) && !sub_steps[i].is_approx && !sub_steps[i].endpoint_moved {
                        segs.push(PolyCurveSeg::Shallow(arc, [pts[i], pts[(i + 1) % k]]));
                        continue;
                    }
                    if sub_steps[i].is_approx {
                        let (x, y) = arc.point(arc.start);
                        segs.push(PolyCurveSeg::Line(pts[i], [x, y]));
                    }
                    segs.push(PolyCurveSeg::Arc(arc));
                    if sub_steps[i].is_approx {
                        let (x, y) = arc.point(arc.start + arc.sweep);
                        segs.push(PolyCurveSeg::Line([x, y], pts[(i + 1) % k]));
                    }
                } else {
                    segs.push(PolyCurveSeg::Line(pts[i], pts[(i + 1) % k]));
                }
            }
            Some(segs)
        } else {
            None
        };
        if used_approx && crate::cad_trace::is_enabled() {
            let moved = sub_steps.iter().filter(|s| s.endpoint_moved).count();
            if moved > 0 {
                crate::cad_trace!("topo.moved_face", "edges" => k, "area" => signed,
                    "moved_edges" => moved, "curved" => has_curve);
            }
        }
        if has_curve && crate::cad_trace::is_enabled() && k >= 16 {
            crate::cad_trace!("topo.curved_face", "edges" => k, "area" => signed,
                "arcs" => sub_steps.iter().filter(|s| s.src_arc.is_some()).count(),
                "missing" => sub_steps.iter().filter(|s| s.has_curve && s.src_arc.is_none()).count(),
                "approximate" => sub_steps.iter().filter(|s| s.is_approx).count(),
                "moved_edges" => sub_steps.iter().filter(|s| s.endpoint_moved).count());
        }
        Some(StitchedCycleLocal {
            origins: edge_origins.resolve(sub_nodes, sub_steps),
            line_resolution: 0.,
            pts,
            layer: layer_table
                .get(lid)
                .cloned()
                .unwrap_or_else(|| "MIXED".to_string()),
            is_mixed,
            reuse_for_layer: false,
            source_layers,
            used_approx,
            exact_area: (has_curve && !inverted).then_some(signed),
            exact_perim: has_curve.then_some(sum_len),
            curve_segments,
            tagged_edge_count,
        })
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
pub fn decompose_face_at_pinch_vertices(
    node_ids: &[usize],
    edge_steps: &[FaceEdgeStep],
    nodes: &[[f64; 2]],
    layer_table: &[String],
    coincident_edge_layers: &FxHashMap<usize, Vec<u32>>,
    edge_origins: &EdgeOrigins,
    v_layer_id: Option<u32>,
    eps_area: f64,
    seen_stamp: &mut [u32],
    cur_stamp: &mut u32,
    out: &mut Vec<StitchedCycleLocal>,
) {
    let emit_simple = |ids: &[usize], steps: &[FaceEdgeStep]| {
        emit_simple_face(ids, steps, nodes, layer_table, coincident_edge_layers, edge_origins, v_layer_id, eps_area)
    };

    // O(1) stamp check: verify if all vertices are distinct (simple cycle, common 99.9% case).
    *cur_stamp = cur_stamp.wrapping_add(1);
    if *cur_stamp == 0 {
        seen_stamp.fill(0);
        *cur_stamp = 1;
    }
    let stamp = *cur_stamp;
    let mut has_dup = false;
    for &nid in node_ids {
        if seen_stamp[nid] == stamp {
            has_dup = true;
            break;
        }
        seen_stamp[nid] = stamp;
    }
    if !has_dup {
        out.extend(emit_simple(node_ids, edge_steps));
        return;
    }

    let mut stack_nodes: Vec<usize> = Vec::with_capacity(node_ids.len());
    let mut stack_steps: Vec<FaceEdgeStep> = Vec::with_capacity(node_ids.len());
    let mut stack_pos: FxHashMap<usize, usize> = FxHashMap::default();
    stack_pos.reserve(node_ids.len());

    for (&nid, &step) in node_ids.iter().zip(edge_steps.iter()) {
        if let Some(&pos) = stack_pos.get(&nid) {
            out.extend(emit_simple(&stack_nodes[pos..], &stack_steps[pos..]));
            for rm in stack_nodes.drain(pos..) {
                stack_pos.remove(&rm);
            }
            stack_steps.truncate(pos);
        }
        stack_pos.insert(nid, stack_nodes.len());
        stack_nodes.push(nid);
        stack_steps.push(step);
    }
    out.extend(emit_simple(&stack_nodes, &stack_steps));
}

pub fn extract_cycles_from_open_segments_local(
    segments: &[OpenSeg],
    snap_tol: f64,
    eps_len: f64,
    eps_area: f64,
) -> (Vec<StitchedCycleLocal>, bool, Option<String>) {
    extract_cycles_from_open_segments_local_with_limits(
        segments,
        snap_tol,
        eps_len,
        eps_area,
        Some(noding_budget_ms()),
        1_500_000,
        None,
        FacePolicy::measurement(),
        None,
    )
}

struct EndpointCell {
    rep: usize,
    bbox: [f64; 4],
    pts: Vec<usize>,
}

#[inline]
fn point_bbox_min_max_d2(p: (f64, f64), bb: [f64; 4]) -> (f64, f64) {
    let dx_min = (bb[0] - p.0).max(0.0).max(p.0 - bb[2]);
    let dy_min = (bb[1] - p.1).max(0.0).max(p.1 - bb[3]);
    let dx_max = (p.0 - bb[0]).abs().max((p.0 - bb[2]).abs());
    let dy_max = (p.1 - bb[1]).abs().max((p.1 - bb[3]).abs());
    (dx_min * dx_min + dy_min * dy_min, dx_max * dx_max + dy_max * dy_max)
}

#[inline]
fn coord_key(p: (f64, f64)) -> (u64, u64) {
    let x = if p.0 == 0.0 { 0.0 } else { p.0 };
    let y = if p.1 == 0.0 { 0.0 } else { p.1 };
    (x.to_bits(), y.to_bits())
}

/// Exact uniform-tolerance endpoint clustering via `0.7 * tol` sub-cell cliques.
/// Every point in a cell lies within `sqrt(2) * 0.7 * tol < 0.99 * tol` of every
/// other point in that cell (guaranteed under `max_abs / cell < 1e12`), so each
/// cell shares one `UnionFind` representative and neighbor checks short-circuit in
/// O(1) via component equivalence and bbox min/max squared-distance bounds.
fn cluster_endpoints_uniform_clique(
    noded: &[OpenSeg],
    tol: f64,
    uf: &mut UnionFind,
    cancel_flag: Option<&cad_kernel::request_ctx::CancelFlag>,
    cancelled: &std::sync::atomic::AtomicBool,
) -> bool {
    let cell_size = tol * 0.7;
    let inv_cell = 1.0 / cell_size;
    let tol2 = tol * tol;
    let m = noded.len();
    let mut grid: FxHashMap<(i64, i64), EndpointCell> = FxHashMap::default();
    grid.reserve((m / 2).max(1));
    let mut seen_coords: FxHashMap<(u64, u64), ()> = FxHashMap::default();
    seen_coords.reserve(m);
    let endpoint = |idx: usize| {
        let s = &noded[idx / 2];
        if idx % 2 == 0 { s.a } else { s.b }
    };
    for (i, p) in noded.iter().flat_map(|seg| [seg.a, seg.b]).enumerate() {
        if i.is_multiple_of(1024) && check_noding_cancelled(cancel_flag, cancelled) {
            return false;
        }
        let cx = (p.0 * inv_cell).floor() as i64;
        let cy = (p.1 * inv_cell).floor() as i64;
        let is_new_coord = seen_coords.insert(coord_key(p), ()).is_none();
        let own = grid.entry((cx, cy)).or_insert_with(|| EndpointCell {
            rep: i,
            bbox: [p.0, p.1, p.0, p.1],
            pts: Vec::new(),
        });
        let own_rep = own.rep;
        if own_rep != i {
            uf.union(own_rep, i);
        }
        if is_new_coord {
            own.bbox[0] = own.bbox[0].min(p.0);
            own.bbox[1] = own.bbox[1].min(p.1);
            own.bbox[2] = own.bbox[2].max(p.0);
            own.bbox[3] = own.bbox[3].max(p.1);
            own.pts.push(i);
            for dx_c in -2i64..=2 {
                for dy_c in -2i64..=2 {
                    if dx_c == 0 && dy_c == 0 {
                        continue;
                    }
                    let Some(nb) = grid.get(&(cx + dx_c, cy + dy_c)) else {
                        continue;
                    };
                    if uf.equiv(nb.rep, i) {
                        continue;
                    }
                    let (min_d2, max_d2) = point_bbox_min_max_d2(p, nb.bbox);
                    if min_d2 > tol2 {
                        continue;
                    }
                    if max_d2 <= tol2 {
                        uf.union(nb.rep, i);
                        continue;
                    }
                    for &j in &nb.pts {
                        let q = endpoint(j);
                        let dx = q.0 - p.0;
                        let dy = q.1 - p.1;
                        if dx * dx + dy * dy <= tol2 {
                            uf.union(nb.rep, i);
                            break;
                        }
                    }
                }
            }
        }
    }
    if m > 10000 {
        crate::cad_trace!("topo.endpoints", "mode" => "clique_grid", "cells" => grid.len(),
            "capacity" => grid.capacity(), "unique_pts" => seen_coords.len(),
            "segments_bytes" => noded.len() * std::mem::size_of::<OpenSeg>(),
            "grid_payload_bytes" => grid.capacity() * std::mem::size_of::<((i64, i64), EndpointCell)>());
    }
    true
}

fn cluster_endpoints_all(
    noded: &[OpenSeg],
    tol: f64,
    uniform_tol: bool,
    uf: &mut UnionFind,
    endpoint_tol2: &dyn Fn(usize, usize) -> f64,
) -> bool {
    let cancel_flag = cad_kernel::request_ctx::current_request();
    let cancelled = std::sync::atomic::AtomicBool::new(false);
    let m = noded.len();
    let total_pts = m * 2;
    let tol2 = tol * tol;
    let endpoints = || noded.iter().flat_map(|seg| [seg.a, seg.b]);
    let max_abs = endpoints().fold(0.0_f64, |v, (x, y)| v.max(x.abs()).max(y.abs()));
    if uniform_tol && tol > 0.0 && max_abs / (tol * 0.7) < 1e12 {
        return cluster_endpoints_uniform_clique(noded, tol, uf, cancel_flag.as_ref(), &cancelled);
    }
    if tol > 0.0 && max_abs / tol < 1e14 {
        let inv_tol = 1.0 / tol;
        let mut grid: FxHashMap<(i64, i64), Vec<usize>> = FxHashMap::default();
        grid.reserve(total_pts / 4);
        for (i, p) in endpoints().enumerate() {
            if i.is_multiple_of(1024) && check_noding_cancelled(cancel_flag.as_ref(), &cancelled) {
                return false;
            }
            let cx = (p.0 * inv_tol).floor() as i64;
            let cy = (p.1 * inv_tol).floor() as i64;
            for dx_c in -1i64..=1 {
                for dy_c in -1i64..=1 {
                    if let Some(bucket) = grid.get(&(cx + dx_c, cy + dy_c)) {
                        for &j in bucket {
                            if uf.equiv(j, i) {
                                continue;
                            }
                            let seg = &noded[j / 2];
                            let q = if j % 2 == 0 { seg.a } else { seg.b };
                            let dx = q.0 - p.0;
                            let dy = q.1 - p.1;
                            if dx * dx + dy * dy <= endpoint_tol2(i, j) {
                                uf.union(j, i);
                            }
                        }
                    }
                }
            }
            grid.entry((cx, cy)).or_default().push(i);
        }
        if m > 10000 {
            crate::cad_trace!("topo.endpoints", "mode" => "grid", "cells" => grid.len(), "capacity" => grid.capacity(),
                "segments_bytes" => noded.len() * std::mem::size_of::<OpenSeg>(),
                "grid_payload_bytes" => grid.capacity() * std::mem::size_of::<((i64,i64),Vec<usize>)>());
        }
        return true;
    }
    let tree = RTree::bulk_load(endpoints().enumerate()
        .map(|(i, p)| GeomWithData::<[f64; 2], _>::new(p.into(), i)).collect());
    for (i, p) in endpoints().enumerate() {
        if i.is_multiple_of(1024) && check_noding_cancelled(cancel_flag.as_ref(), &cancelled) {
            return false;
        }
        for candidate in tree.locate_within_distance(p.into(), tol2) {
            let j = candidate.data;
            if j <= i || uf.equiv(i, j) {
                continue;
            }
            if uniform_tol || rstar::PointDistance::distance_2(candidate, &p.into()) <= endpoint_tol2(i, j) {
                uf.union(i, j);
            }
        }
    }
    if m > 10000 {
        crate::cad_trace!("topo.endpoints", "mode" => "rtree", "points" => total_pts);
    }
    true
}

#[allow(clippy::too_many_arguments)]
pub(super) fn extract_cycles_from_open_segments_local_with_limits(
    segments: &[OpenSeg],
    snap_tol: f64,
    eps_len: f64,
    eps_area: f64,
    budget_ms: Option<u64>,
    max_total_splits: usize,
    max_pair_checks: Option<u64>,
    policy: FacePolicy,
    precision: Option<&spline_nodes::Precision>,
) -> (Vec<StitchedCycleLocal>, bool, Option<String>) {
    if segments.len() < 3 {
        return (Vec::new(), false, None);
    }
    let (noded, budget_reason) = node_open_segments_local_with_limits(
        segments,
        snap_tol,
        eps_len,
        budget_ms,
        max_total_splits,
        max_pair_checks,
        precision,
        policy.strict_split,
    );
    if budget_reason.is_some() {
        crate::cad_trace!(
            "topo.planar_stitch",
            "input_segments" => segments.len(),
            "cycles" => 0,
            "aborted" => true,
            "reason" => budget_reason.as_deref().unwrap_or("")
        );
        return (Vec::new(), false, budget_reason);
    }
    let tol = snap_tol.max(eps_len);
    let tol = if policy.strict_cluster { local_roundoff(tol) } else { tol };
    let eps_area = if policy.small_faces { local_roundoff(eps_len).powi(2) } else { eps_area };

    let m = noded.len();
    if m < 3 {
        if let Some((_, Err(reason))) = policy.polygon_plane {
            crate::cad_trace!("topo.polygonizer", "used"=>"skipped", "reason"=>reason,
                "stage"=>"noding", "input_edges"=>segments.len(), "edges"=>m);
        }
        return (Vec::new(), false, budget_reason);
    }
    // Charge the incremental graph before allocating endpoint and half-edge tables.
    let extra = m.saturating_sub(segments.len());
    let split_bytes = extra.saturating_mul(
        std::mem::size_of::<OpenSeg>() + 2 * std::mem::size_of::<EdgeCurveMeta>()
            + 2 * std::mem::size_of::<[f64; 2]>() + 24 * std::mem::size_of::<usize>()
            + std::mem::size_of::<Option<EdgeSource>>() + 2 * std::mem::size_of::<(usize, EdgeSource)>(),
    );
    let _graph_workspace = match crate::memory_budget::reserve("split edge graph", split_bytes) {
        Ok(guard) => guard,
        Err(reason) => return (Vec::new(), false, Some(reason)),
    };
    let total_pts = m * 2;
    let endpoints = || noded.iter().flat_map(|seg| [seg.a, seg.b]);
    let mut uf = UnionFind::new(total_pts);
    let tol2 = tol * tol;
    // A line crossing two close splines has two distinct split points too.
    // Protect all copies against transitive union through that line.
    let protected = precision.map(|p| {
        let contacts = RTree::bulk_load(noded.iter().filter(|s| p.contains(s))
            .flat_map(|s| [s.a.into(), s.b.into()]).collect::<Vec<[f64; 2]>>());
        endpoints().map(|q| contacts.locate_within_distance(q.into(), p.tol * p.tol)
            .next().is_some()).collect::<Vec<_>>()
    });
    let endpoint_tol2 = |i: usize, j: usize| match (precision, &protected) {
        (Some(p), Some(flags)) if flags[i] || flags[j] => p.tol * p.tol,
        _ => tol2,
    };
    #[cfg(any(test, feature = "test-probes"))]
    let selected_ends = layer_probe::strict_ends(&noded);
    #[cfg(any(test, feature = "test-probes"))]
    let endpoint_tol2 = |i: usize, j: usize| {
        let normal = endpoint_tol2(i, j);
        if selected_ends.as_ref().is_some_and(|ids| ids.contains(&i) || ids.contains(&j)) {
            normal.min(local_roundoff(snap_tol.max(eps_len)).powi(2))
        } else {
            normal
        }
    };
    let uniform_tol = protected.is_none() && {
        #[cfg(any(test, feature = "test-probes"))]
        { selected_ends.is_none() }
        #[cfg(not(any(test, feature = "test-probes")))]
        { true }
    };
    if !cluster_endpoints_all(&noded, tol, uniform_tol, &mut uf, &|i, j| endpoint_tol2(i, j)) {
        return (Vec::new(), false, Some("cancelled".to_string()));
    }

    let mut pt_node_id = crate::components::first_members(uf);
    let mut node_sums = Vec::with_capacity(m);
    let endpoint = |i: usize| {
        let s = &noded[i / 2];
        if i % 2 == 0 { s.a } else { s.b }
    };
    for (i, (x, y)) in endpoints().enumerate() {
        let root = pt_node_id[i];
        if root == i {
            pt_node_id[i] = node_sums.len();
            node_sums.push((x, y, 1usize, Some(root)));
            continue;
        }
        let nid = pt_node_id[root];
        let (sx, sy, count, exact) = &mut node_sums[nid];
        *sx += x;
        *sy += y;
        *count += 1;
        if endpoint(root) != (x, y) { *exact = None; }
        pt_node_id[i] = nid;
    }

    let nodes: Vec<[f64; 2]> = node_sums
        .into_iter()
        .map(|(sx, sy, cnt, exact)| {
            // Averaging three identical coordinates can move a shared vertex.
            if let Some(root) = exact { return endpoint(root).into(); }
            let inv = 1.0 / cnt as f64;
            [sx * inv, sy * inv]
        })
        .collect();

    // Intern case-insensitive layer names into compact `u32` IDs (zero `String::clone` in DCEL!).
    // Slot 0 (`MIXED_LAYER_ID`) is strictly an internal cross-layer sentinel and NEVER aliases a
    // real CAD layer literally named `"MIXED"`.
    let mut layer_table: Vec<String> = vec!["MIXED".to_string()];
    let mut layer_ci_map: FxHashMap<String, u32> = FxHashMap::default();
    let mut v_layer_id: Option<u32> = None;
    let mut intern_layer = |raw_layer: &str| -> u32 {
        let key = raw_layer.to_ascii_lowercase();
        if let Some(&id) = layer_ci_map.get(&key) {
            if raw_layer == "V" && v_layer_id.is_none() {
                v_layer_id = Some(id);
            }
            return id;
        }
        let id = layer_table.len() as u32;
        layer_table.push(raw_layer.to_string());
        layer_ci_map.insert(key, id);
        if raw_layer == "V" {
            v_layer_id = Some(id);
        }
        id
    };

    let mut edge_index_map: FxHashMap<(usize, usize), usize> = FxHashMap::default();
    edge_index_map.reserve(m);
    let mut edge_pairs: Vec<(usize, usize)> = Vec::with_capacity(m);
    let mut edge_metas: Vec<EdgeCurveMeta> = Vec::with_capacity(m);
    let mut coincident_edge_layers: FxHashMap<usize, Vec<u32>> = FxHashMap::default();
    let mut edge_origins = EdgeOrigins::default();

    let roundoff = local_roundoff(eps_len);
    let displacement = |id: usize, p: (f64, f64)| {
        let [x, y] = nodes[id];
        (x - p.0).abs().max((y - p.1).abs())
    };
    for (i, seg) in noded.iter().enumerate() {
        let u = pt_node_id[i * 2];
        let v = pt_node_id[i * 2 + 1];
        if u == v {
            continue;
        }
        let (key, dir_sign) = if u < v {
            ((u, v), 1.0_f64)
        } else {
            ((v, u), -1.0_f64)
        };
        let oriented_arc = seg.src_arc.map(|a| {
            if dir_sign > 0.0 {
                a
            } else {
                reverse_projected_arc(a)
            }
        });
        // Store every contributor in canonical node order before merging.
        let source = seg.origin.map(|s| s.oriented(u > v));
        let lid = intern_layer(&seg.layer);
        let seg_is_curved = seg.exact_len > 0.0 || seg.delta_area.abs() > 0.0;
        let endpoint_moved = displacement(u, seg.a) > roundoff || displacement(v, seg.b) > roundoff;
        if endpoint_moved {
            crate::cad_trace!("topo.moved_edge", "roundoff" => roundoff,
                "max_shift" => displacement(u, seg.a).max(displacement(v, seg.b)));
        }
        let prior = edge_index_map.get(&key).copied();
        if let Some(s) = source.filter(|_| endpoint_moved) {
            let movement = loop_measure::ChordMovement::new(seg, nodes[u], nodes[v]);
            edge_origins.moved.entry(prior.unwrap_or(edge_pairs.len()))
                .and_modify(|(_, worst)| worst.include_coincident(movement))
                .or_insert((s.chord, movement));
        }
        if let Some(eid) = prior {
            if let Some(source) = source {
                edge_origins.extra.entry(eid).or_default().push(source);
            }
            let existing = &mut edge_metas[eid];
            // Record disagreement before replacing a straight representative
            // with a curve. Further contributors cannot undo an earlier conflict.
            existing.conflicting_geometry |= existing.src_arc_uv != oriented_arc
                || existing.has_curve != seg_is_curved
                || existing.is_approx != seg.is_approx
                || existing.delta_area_uv != seg.delta_area * dir_sign
                || existing.exact_len != seg.exact_len
                || source.is_none();
            if existing.layer_id != lid {
                let prev_id = existing.layer_id;
                let entry = coincident_edge_layers.entry(eid).or_default();
                if prev_id != MIXED_LAYER_ID && !entry.contains(&prev_id) {
                    entry.push(prev_id);
                }
                if !entry.contains(&lid) {
                    entry.push(lid);
                }
                existing.layer_id = MIXED_LAYER_ID;
            }
            existing.is_approx |= seg.is_approx;
            existing.endpoint_moved |= endpoint_moved;
            if !existing.has_curve && seg_is_curved {
                existing.delta_area_uv = seg.delta_area * dir_sign;
                existing.exact_len = seg.exact_len;
                existing.has_curve = true;
                existing.src_arc_uv = oriented_arc;
            } else if existing.src_arc_uv.is_none() && oriented_arc.is_some() {
                existing.src_arc_uv = oriented_arc;
            }
        } else {
            let eid = edge_pairs.len();
            edge_index_map.insert(key, eid);
            edge_pairs.push(key);
            edge_origins.primary.push(source);
            edge_metas.push(EdgeCurveMeta {
                layer_id: lid,
                delta_area_uv: seg.delta_area * dir_sign,
                exact_len: seg.exact_len,
                has_curve: seg_is_curved,
                is_approx: seg.is_approx,
                endpoint_moved,
                conflicting_geometry: false,
                src_arc_uv: oriented_arc,
            });
        }
    }

    #[cfg(any(test, feature = "test-probes"))]
    if segments.len() <= 128 && noded.len() <= 8192 && crate::cad_trace::is_enabled() {
        crate::cad_trace!("review.nodes", "tol" => tol, "eps_area" => eps_area,
            "input" => segments.iter().map(|s| (s.a, s.b, s.origin)).collect::<Vec<_>>(),
            "split" => noded.iter().map(|s| (s.a, s.b, s.origin)).collect::<Vec<_>>(),
            "vertex" => pt_node_id, "nodes" => nodes, "edges" => edge_pairs);
    }
    // Keep endpoint, edge and half-edge workspaces out of each other's peak.
    drop((noded, pt_node_id, edge_index_map, layer_ci_map));
    // Prune all degree-1 dangles & cut-edges (bridges) before minimal-face traversal.
    let mut alive = prune_dangles_and_bridges(nodes.len(), &edge_pairs);

    // Build flat half-edge DCEL (`he = 2*ke` is `u -> v`, twin `he ^ 1` is `v -> u`).
    let mut alive_count = alive.iter().filter(|&&a| a).count();
    if alive_count < 3 {
        if let Some((_, Err(reason))) = policy.polygon_plane {
            crate::cad_trace!("topo.polygonizer", "used"=>"skipped", "reason"=>reason,
                "stage"=>"pruning", "input_edges"=>segments.len(), "edges"=>alive_count);
        }
        return (Vec::new(), false, budget_reason);
    }
    let mut comp_id = surviving_components(nodes.len(), &edge_pairs, &alive);
    let mut accepted = Vec::new();
    if let Some((scene, height)) = policy.polygon_plane {
        let spline = |i: usize| edge_metas[i].is_approx
            && (!edge_metas[i].has_curve || (edge_metas[i].src_arc_uv.is_none()
                && edge_origins.primary[i].is_some_and(|s| precision.is_some_and(|p| p.keys.contains(&s.chord)))));
        let count = |test: fn(bool, &EdgeCurveMeta) -> bool| edge_metas.iter().enumerate()
            .filter(|(i, m)| alive[*i] && test(spline(*i), m)).count();
        let reason = match height.and_then(|z| polygonize::faces(scene, z, precision, &nodes,
            &edge_pairs, &alive, alive_count, &comp_id, &edge_metas, &edge_origins, &layer_table,
            &coincident_edge_layers, v_layer_id, eps_area, |_, cycle| cycle).map(|faces| (z, faces))) {
            Ok((z, faces)) => {
                crate::cad_trace!("topo.polygonizer", "used"=>"geo-polygonize-core",
                    "edges"=>alive_count, "faces"=>faces.len(), "z"=>z,
                    "input_edges"=>segments.len(), "merged_edges"=>edge_pairs.len(),
                    "moved"=>edge_metas.iter().zip(&alive).filter(|(m, keep)| **keep && m.endpoint_moved).count(),
                    "spline_chords"=>count(|s, _| s),
                    "modified_arcs"=>count(|s, m| !s && m.is_approx && m.has_curve),
                    "arcs"=>count(|s, m| !s && m.has_curve));
                return (faces, false, None);
            }
            Err("cancelled") => return (Vec::new(), false, Some("cancelled".into())),
            Err(reason) => reason,
        };
        let original = alive_count;
        let selected = match polygonize::retry(scene, height, reason, &nodes, &edge_pairs, &comp_id,
            &alive, &edge_origins, &mut accepted, |z, mask, n| {
                polygonize::faces(scene, z, precision, &nodes, &edge_pairs, mask, n, &comp_id,
                    &edge_metas, &edge_origins, &layer_table, &coincident_edge_layers,
                    v_layer_id, eps_area, |root, cycle| (root, cycle))
            }) {
            Ok(ids) => ids,
            Err(reason) => return (Vec::new(), false, Some(reason.into())),
        };
        alive_count -= selected.len();
        crate::cad_trace!("topo.polygonizer", "used"=>if selected.is_empty() { "legacy" }
            else if alive_count == 0 { "geo-polygonize-core" } else { "mixed" },
            "spline_chords"=>count(|s, _| s),
            "modified_arcs"=>count(|s, m| !s && m.is_approx && m.has_curve),
            "moved"=>edge_metas.iter().zip(&alive).filter(|(m, keep)| **keep && m.endpoint_moved).count(),
            "edges"=>original, "input_edges"=>segments.len(), "library_edges"=>selected.len(),
            "legacy_edges"=>alive_count, "faces"=>accepted.len(),
            "merged_edges"=>edge_pairs.len(), "reason"=>reason);
        for id in selected { alive[id] = false; }
        accepted.sort_by_key(|(root, _)| *root);
        if alive_count == 0 {
            return (accepted.into_iter().map(|(_, face)| face).collect(), false, None);
        }
    }
    let num_he = alive_count * 2;
    let mut he_orig: Vec<usize> = Vec::with_capacity(num_he);
    // Each destination is the origin of its twin.
    // The two directed half-edges share the original edge, including its optional arc.
    let mut surviving_edges = Vec::with_capacity(alive_count);
    let mut out_hes: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];

    for (eid, &(u, v)) in edge_pairs.iter().enumerate() {
        if !alive[eid] {
            continue;
        }
        surviving_edges.push(eid);
        let he_uv = he_orig.len();
        let he_vu = he_uv + 1;
        he_orig.push(u);
        he_orig.push(v);
        out_hes[u].push(he_uv);
        out_hes[v].push(he_vu);
    }
    let step_for = |he: usize| {
        let eid = surviving_edges[he / 2];
        edge_metas[eid].step(eid, he & 1 != 0)
    };
    if m > 10000 {
        crate::cad_trace!("topo.half_edges", "alive" => alive_count,
            "metadata_bytes" => edge_metas.capacity() * std::mem::size_of::<EdgeCurveMeta>(),
            "edge_index_bytes" => surviving_edges.capacity() * std::mem::size_of::<usize>(),
            "endpoint_bytes" => he_orig.capacity() * std::mem::size_of::<usize>());
    }
    drop(alive);
    // Sort outgoing half-edges CCW at each branch
    // and precompute O(1) `next_he[in_he]` jump table (eliminating `iter().position()` inside face walk).
    let mut next_he: Vec<usize> = vec![usize::MAX; num_he];
    for (v, hes) in out_hes.iter_mut().enumerate() {
        if hes.len() < 2 {
            continue;
        }
        let pv = nodes[v];
        hes.sort_unstable_by(|&ha, &hb| {
            let pa = nodes[he_orig[ha ^ 1]];
            let pb = nodes[he_orig[hb ^ 1]];
            cmp_polar_dir(pv, pa, pb).then_with(|| ha.cmp(&hb))
        });
        let deg = hes.len();
        for pos in 0..deg {
            let twin_in = hes[pos] ^ 1;
            let next_out = hes[if pos == 0 { deg - 1 } else { pos - 1 }];
            next_he[twin_in] = next_out;
        }
    }

    let max_cycle_steps: usize = (edge_pairs.len() * 2 + 1).clamp(8192, 500_000);
    drop(edge_pairs);
    let mut cycles: Vec<StitchedCycleLocal> = Vec::new();
    let mut step_truncated = false;

    // The first member owns the dense ID. Isolated nodes have no half-edges.
    let mut comp_nodes: Vec<Vec<usize>> = Vec::new();
    let mut comp_eulerian: Vec<bool> = Vec::new();
    for (node, outgoing) in out_hes.iter().enumerate() {
        if outgoing.is_empty() {
            comp_id[node] = usize::MAX;
            continue;
        }
        let first = comp_id[node];
        if first == node {
            comp_id[node] = comp_nodes.len();
            comp_nodes.push(Vec::new());
            comp_eulerian.push(true);
        }
        let cid = comp_id[first];
        comp_id[node] = cid;
        comp_nodes[cid].push(node);
        comp_eulerian[cid] &= outgoing.len() % 2 == 0;
    }

    struct RawPlanarFace {
        comp: usize,
        hes: Vec<usize>,
        signed_area: f64,
    }
    let mut raw_faces: Vec<RawPlanarFace> = Vec::new();

    for start_he in 0..num_he {
        if start_he.is_multiple_of(512) && cad_kernel::request_ctx::request_cancelled() {
            return (Vec::new(), false, Some("cancelled".to_string()));
        }
        if next_he[start_he] == usize::MAX {
            continue;
        }
        let mut cur = start_he;
        let mut hes: Vec<usize> = Vec::new();
        let mut closed = false;
        let mut hit_cap = true;
        for _step in 0..max_cycle_steps {
            // Each directed edge belongs to one walk. Consume its successor.
            let nxt = std::mem::replace(&mut next_he[cur], usize::MAX);
            if nxt == usize::MAX {
                hit_cap = false;
                break;
            }
            hes.push(cur);
            cur = nxt;
            if cur == start_he {
                closed = true;
                hit_cap = false;
                break;
            }
        }
        if hit_cap && !closed {
            step_truncated = true;
        }
        if closed && hes.len() >= 3 {
            // Apply analytic corrections only to bounded, decomposed chord walks.
            let signed_area = signed_walk_area(hes.iter().map(|&he| nodes[he_orig[he]]));
            #[cfg(any(test, feature = "test-probes"))]
            if segments.len() <= 128 && signed_area > 0. && signed_area <= eps_area {
                crate::cad_trace!("review.small_face", "area" => signed_area, "threshold" => eps_area);
            }
            let cid = comp_id[he_orig[hes[0]]];
            if cid == usize::MAX {
                continue;
            }
            if signed_area > eps_area || signed_area < -eps_area {
                raw_faces.push(RawPlanarFace {
                    comp: cid,
                    hes,
                    signed_area,
                });
            }
        }
    }

    #[cfg(any(test, feature = "test-probes"))]
    if segments.len() <= 128 && m <= 8192 && crate::cad_trace::is_enabled() {
        crate::cad_trace!("review.faces", "walks" => raw_faces.iter().map(|face|
            (face.signed_area, face.hes.iter().map(|&he| he_orig[he]).collect::<Vec<_>>())
        ).collect::<Vec<_>>());
    }
    let minimal_faces_only = policy.minimal;
    let mut faces_by_comp: Vec<Vec<usize>> = vec![Vec::new(); comp_eulerian.len()];
    for (fid, rf) in raw_faces.iter().enumerate() {
        faces_by_comp[rf.comp].push(fid);
    }

    let mut seen_stamp: Vec<u32> = vec![0u32; nodes.len()];
    let mut cur_stamp: u32 = 0;
    let mut scratch_nodes: Vec<usize> = Vec::new();
    let mut scratch_steps: Vec<FaceEdgeStep> = Vec::new();
    let mut emit_walk = |walk: &[usize], reverse: bool, cycles: &mut Vec<StitchedCycleLocal>,
                         seen: &mut [u32], stamp: &mut u32| {
        scratch_nodes.clear();
        scratch_steps.clear();
        scratch_nodes.reserve(walk.len());
        scratch_steps.reserve(walk.len());
        let mut push = |he: usize| {
            scratch_nodes.push(he_orig[he]);
            scratch_steps.push(step_for(he));
        };
        if reverse {
            for &he in walk.iter().rev() { push(he ^ 1); }
        } else {
            for &he in walk { push(he); }
        }
        decompose_face_at_pinch_vertices(
            &scratch_nodes, &scratch_steps, &nodes, &layer_table, &coincident_edge_layers,
            &edge_origins, v_layer_id, eps_area, seen, stamp, cycles,
        );
    };
    // Component-local face IDs are shared by the dual graph and hole checks.
    // Reuse the walk table. Unvisited entries can survive a truncated walk.
    let mut he_to_face = next_he;
    if step_truncated {
        he_to_face.fill(usize::MAX);
    }
    let mut outer_edge: Vec<bool> = Vec::new();
    let mut partition_edge: Vec<bool> = Vec::new();
    let mut p_deg: Vec<usize> = Vec::new();
    let mut dfs_stack: Vec<usize> = Vec::new();

    let mut accepted = accepted.into_iter().peekable();
    for (cid, fids) in faces_by_comp.iter().enumerate() {
        while let Some((_, cyc)) = accepted.next_if(|(root, _)| *root < comp_nodes[cid][0]) {
            cycles.push(cyc);
        }
        if fids.is_empty() {
            continue;
        }
        let exterior = if minimal_faces_only {
            None
        } else {
            let mut negative = fids
                .iter()
                .copied()
                .filter(|&fid| raw_faces[fid].signed_area < -eps_area);
            negative.next().filter(|_| negative.next().is_none())
        };
        if let Some(f_inf) = exterior {
            let mut residual_eulerian = comp_eulerian[cid];
            let mut touched_outer: Vec<usize> = Vec::new();
            let mut touched_part: Vec<usize> = Vec::new();
            if !residual_eulerian {
                if outer_edge.is_empty() {
                    outer_edge.resize(alive_count, false);
                    partition_edge.resize(alive_count, false);
                    p_deg.resize(nodes.len(), 0);
                }
                for &he in &raw_faces[f_inf].hes {
                    let ke = he >> 1;
                    if !outer_edge[ke] {
                        outer_edge[ke] = true;
                        touched_outer.push(ke);
                    }
                }
                touched_part = polygonize::partitions(
                    &nodes, comp_nodes[cid].iter().copied(), &out_hes, |he| he_orig[he ^ 1],
                    |ke| outer_edge[ke], &mut partition_edge,
                );
                for &ke in &touched_part {
                    p_deg[he_orig[ke * 2]] += 1;
                    p_deg[he_orig[ke * 2 + 1]] += 1;
                }
                let all_even_res = comp_nodes[cid].iter().all(|&nid| {
                    let d = out_hes[nid].len();
                    let pd = p_deg[nid];
                    d >= pd && (d - pd) % 2 == 0
                });
                if all_even_res {
                    let mut active_nodes = comp_nodes[cid]
                        .iter()
                        .copied()
                        .filter(|&nid| out_hes[nid].len() > p_deg[nid]);
                    if let Some(root) = active_nodes.next() {
                        let active_count = 1 + active_nodes.count();
                        cur_stamp = cur_stamp.wrapping_add(1);
                        if cur_stamp == 0 {
                            seen_stamp.fill(0);
                            cur_stamp = 1;
                        }
                        let st_mark = cur_stamp;
                        dfs_stack.push(root);
                        seen_stamp[root] = st_mark;
                        let mut seen_cnt = 1usize;
                        while let Some(cur) = dfs_stack.pop() {
                            for &he in &out_hes[cur] {
                                let w = he_orig[he ^ 1];
                                if !partition_edge[he >> 1] && seen_stamp[w] != st_mark {
                                    seen_stamp[w] = st_mark;
                                    seen_cnt += 1;
                                    dfs_stack.push(w);
                                }
                            }
                        }
                        residual_eulerian = seen_cnt == active_count;
                    }
                }
                for &ke in &touched_part {
                    p_deg[he_orig[ke * 2]] = 0;
                    p_deg[he_orig[ke * 2 + 1]] = 0;
                }
            }

            if residual_eulerian {
                use petgraph::{algo::dijkstra, graph::{NodeIndex, UnGraph}};
                // A half-edge belongs to just one component. Local IDs avoid
                // allocating a separate index for every face in the drawing.
                let mut dual = UnGraph::<(), u8, usize>::with_capacity(fids.len(), fids.len());
                for &fid in fids {
                    let id = dual.add_node(()).index();
                    for &he in &raw_faces[fid].hes {
                        he_to_face[he] = id;
                    }
                }
                let face = |fid: usize| NodeIndex::<usize>::new(he_to_face[raw_faces[fid].hes[0]]);
                let exterior = face(f_inf);
                // A tessellated boundary can contribute thousands of parallel
                // arcs. Retain the cheapest crossing for each adjacent pair.
                let mut costs = vec![u8::MAX; fids.len()];
                let mut neighbors = Vec::new();
                for &fid in fids {
                    let a = face(fid);
                    for &he in &raw_faces[fid].hes {
                        let other = he_to_face[he ^ 1];
                        if other == usize::MAX || a.index() >= other {
                            continue;
                        }
                        let b = NodeIndex::new(other);
                        let free = !touched_part.is_empty() && a != exterior && b != exterior
                            && partition_edge[he >> 1];
                        if costs[other] == u8::MAX {
                            neighbors.push(other);
                        }
                        costs[other] = costs[other].min(u8::from(!free));
                    }
                    for other in neighbors.drain(..) {
                        dual.add_edge(a, NodeIndex::new(other), costs[other]);
                        costs[other] = u8::MAX;
                    }
                }
                drop((costs, neighbors));
                let distance = dijkstra(&dual, exterior, None, |edge| usize::from(*edge.weight()));
                crate::cad_trace!("topo.dual", "faces" => fids.len(), "edges" => dual.edge_count(),
                    "reached" => distance.len(), "partitions" => touched_part.len());
                drop(dual);
                let depth = |fid: usize| distance.get(&face(fid)).copied();
                // An intersection cell of crossing strokes can have the same
                // dual depth as a pinched hole. Check the directed source
                // intervals across the four surviving rays of each crossing.
                let crosses = |node: usize| {
                    let [a, b, c, d] = out_hes[node].as_slice() else { return false };
                    edge_origins.crosses([*a, *b, *c, *d].map(|he| 2 * surviving_edges[he / 2] + he % 2))
                };
                // A single pinch selects shell emission for the component.
                let has_even_hole = fids.iter().any(|&fid| {
                    raw_faces[fid].signed_area > eps_area
                        && depth(fid).is_some_and(|d| d >= 2 && d % 2 == 0)
                        && !raw_faces[fid].hes.iter().any(|&he| crosses(he_orig[he]))
                });
                if has_even_hole {
                    #[cfg(any(test, feature = "test-probes"))]
                    crate::cad_trace!("review.holes", "bounded" => fids.len() - 1,
                        "depths" => fids.iter().map(|&id| depth(id)).collect::<Vec<_>>());
                    // Component with pinched/kissing hole(s) at even dual depth (`V6-11`, `HV6-04`, `ADV61-13`):
                    // Emit the reversed outer shell, holes and inner islands.
                    emit_walk(&raw_faces[f_inf].hes, true, &mut cycles, &mut seen_stamp, &mut cur_stamp);
                    for &fid in fids {
                        let Some(dual_depth) = depth(fid).filter(|&d| d >= 2) else { continue };
                        if raw_faces[fid].signed_area > eps_area {
                            let rf_hes = &raw_faces[fid].hes;
                            // The shell already includes isolated overlaps. Keep
                            // cells with nested or partition neighbors unchanged.
                            if dual_depth == 2
                                && rf_hes.iter().all(|&he| distance.get(&NodeIndex::new(he_to_face[he ^ 1])) == Some(&1))
                            {
                                let mut hits = rf_hes.iter().map(|&he| he_orig[he]).filter(|&v| crosses(v));
                                if hits.next().is_some_and(|first| hits.any(|v| v != first)) {
                                    continue;
                                }
                            }
                            let first = cycles.len();
                            emit_walk(rf_hes, false, &mut cycles, &mut seen_stamp, &mut cur_stamp);
                            if dual_depth % 2 == 0 {
                                for cycle in &mut cycles[first..] {
                                    cycle.origins.touching_hole = Some(Box::new(TouchingHole {
                                        depth: dual_depth,
                                        sample: cycle.origins.edges.first().map(|&(_, edge)| edge),
                                        from_duplicate: false,
                                    }));
                                }
                            }
                        }
                    }
                    for &ke in &touched_outer {
                        outer_edge[ke] = false;
                    }
                    for &ke in &touched_part {
                        partition_edge[ke] = false;
                    }
                    continue;
                }
            }
            for &ke in &touched_outer {
                outer_edge[ke] = false;
            }
            for &ke in &touched_part {
                partition_edge[ke] = false;
            }
        }
        // Standard bounded faces (non-Eulerian floorplans/road maps, room grids without pinched holes, or simple components)
        for &fid in fids {
            let rf = &raw_faces[fid];
            if rf.signed_area > eps_area {
                emit_walk(&rf.hes, false, &mut cycles, &mut seen_stamp, &mut cur_stamp);
            }
        }
    }
    cycles.extend(accepted.map(|(_, face)| face));
    crate::cad_trace!(
        "topo.planar_stitch",
        "input_segments" => segments.len(),
        "noded_segments" => m,
        "cycles" => cycles.len(),
        "truncated" => step_truncated,
        "eulerian_components" => comp_eulerian.iter().filter(|&&e| e).count()
    );
    (cycles, step_truncated, budget_reason)
}

#[inline]
pub fn closest_point_on_segment(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    crate::nearest_segment_point(p.into(), a.into(), b.into(), f64::MIN_POSITIVE).into()
}

pub fn snap_open_segments_with_tol_local(
    segments: &[OpenSeg],
    gap_tol: f64,
    eps_len: f64,
) -> (Vec<OpenSeg>, usize, Option<String>) {
    if !gap_tol.is_finite() || gap_tol <= eps_len || segments.len() < 2 {
        return (segments.to_vec(), 0, None);
    }
    let n = segments.len();
    let budget_ms = noding_budget_ms();
    if budget_ms == 0 {
        return (
            segments.to_vec(),
            0,
            Some(format!(
                "loop_noding_budget_exceeded(n_segments={n}, processed=0)"
            )),
        );
    }
    let step_budget: u64 = budget_ms.saturating_mul(200).min(6_000_000).max(1);
    let mut snap_steps: u64 = 0;
    let mut eps: Vec<(f64, f64)> = Vec::with_capacity(n * 2);
    for s in segments {
        eps.push(s.a);
        eps.push(s.b);
    }

    let ep_tree = RTree::bulk_load(eps.iter().enumerate()
        .map(|(idx, &p)| GeomWithData::new([p.0, p.1], idx))
        .collect());
    let seg_items = segments.iter().enumerate()
        .map(|(i, s)| GeomWithData::new(
            rstar::primitives::Line::<[f64; 2]>::new(s.a.into(), s.b.into()), i,
        ))
        .collect();
    let seg_tree = RTree::bulk_load(seg_items);

    let conn_tol = (gap_tol * 0.05).max(eps_len);
    let mut connected = vec![false; n * 2];
    for (ei, &p) in eps.iter().enumerate() {
        if ei.is_multiple_of(256) && cad_kernel::request_ctx::request_cancelled() {
            return (segments.to_vec(), 0, Some("cancelled".to_string()));
        }
        snap_steps += 1;
        if snap_steps > step_budget {
            return (
                segments.to_vec(),
                0,
                Some(format!(
                    "loop_noding_budget_exceeded(n_segments={n}, processed={})",
                    ei / 2
                )),
            );
        }
        let si = ei / 2;
        let env = AABB::from_corners([p.0 - conn_tol, p.1 - conn_tol], [p.0 + conn_tol, p.1 + conn_tol]);
        let mut is_conn = false;
        for cand in ep_tree.locate_in_envelope_intersecting(env) {
            let oj = cand.data;
            if oj / 2 == si {
                continue;
            }
            let q = eps[oj];
            if (p.0 - q.0).hypot(p.1 - q.1) <= conn_tol {
                is_conn = true;
                break;
            }
        }
        if !is_conn {
            for cand in seg_tree.locate_in_envelope_intersecting(env) {
                let sj = cand.data;
                if sj == si {
                    continue;
                }
                let proj = closest_point_on_segment(p, segments[sj].a, segments[sj].b);
                if (p.0 - proj.0).hypot(p.1 - proj.1) <= conn_tol {
                    is_conn = true;
                    break;
                }
            }
        }
        connected[ei] = is_conn;
    }

    // Helper: reject 180-degree parallel foldback endcap welds between two parallel open segments
    // (e.g., double-line wall tracks separated by wall thickness <= gap_tol).
    // Applied uniformly across Pass 2 (connected-endpoint snap), Pass 3 (dangling-to-dangling),
    // and Pass 4 (T-junction projection) so nearby unrelated branch walls cannot distort gaps (#6.21).
    let is_parallel_foldback = |si: usize, sj: usize, p: (f64, f64), q: (f64, f64)| -> bool {
        let sa = &segments[si];
        let sb = &segments[sj];
        let ux = sa.b.0 - sa.a.0;
        let uy = sa.b.1 - sa.a.1;
        let vx = sb.b.0 - sb.a.0;
        let vy = sb.b.1 - sb.a.1;
        let lu = ux.hypot(uy);
        let lv = vx.hypot(vy);
        let bx = q.0 - p.0;
        let by = q.1 - p.1;
        let lb = bx.hypot(by);
        if lu <= eps_len || lv <= eps_len || lb <= conn_tol {
            return false;
        }
        let cross_uv = (ux * vy - uy * vx).abs() / (lu * lv);
        if cross_uv >= 0.15 {
            return false;
        }
        let dot_bridge = (ux * bx + uy * by).abs() / (lu * lb);
        // Parallel segments separated laterally (perpendicular bridge) -> do NOT weld across wall width.
        dot_bridge < 0.35
    };

    let mut new_eps = eps.clone();
    let mut snapped_to_conn = vec![false; n * 2];
    for (ei, &p) in eps.iter().enumerate() {
        if connected[ei] {
            continue;
        }
        let si = ei / 2;
        let env = AABB::from_corners([p.0 - gap_tol, p.1 - gap_tol], [p.0 + gap_tol, p.1 + gap_tol]);
        let mut best_conn_d = gap_tol;
        let mut best_conn_pt: Option<(f64, f64)> = None;
        let mut best_dangling_d = f64::INFINITY;
        let sa = &segments[si];
        for cand in ep_tree.locate_in_envelope_intersecting(env) {
            let oj = cand.data;
            if oj / 2 == si {
                continue;
            }
            let q = eps[oj];
            let d = (p.0 - q.0).hypot(p.1 - q.1);
            if d > gap_tol || is_parallel_foldback(si, oj / 2, p, q) {
                continue;
            }
            if connected[oj] {
                // Never snap an endpoint of segment `si` back onto its own interior (e.g. a
                // T-junction branch sitting on `si`): that truncates `si` instead of closing a gap.
                let proj = closest_point_on_segment(q, sa.a, sa.b);
                if (q.0 - proj.0).hypot(q.1 - proj.1) <= conn_tol {
                    continue;
                }
                if d <= best_conn_d {
                    best_conn_d = d;
                    best_conn_pt = Some(q);
                }
            } else if d < best_dangling_d {
                best_dangling_d = d;
            }
        }
        // Only snap to an already-connected endpoint if it is strictly closer than any valid
        // dangling partner; otherwise defer to Pass 3 so dangling gap pairs weld cleanly (#6.21).
        if let Some(q) = best_conn_pt {
            if best_conn_d + conn_tol < best_dangling_d {
                new_eps[ei] = q;
                snapped_to_conn[ei] = true;
            }
        }
    }

    let mut ray_ctx = TangentRayCtx { segments, eps: &eps, connected: &connected, snapped_to_conn: &snapped_to_conn, ep_tree: &ep_tree, seg_tree: &seg_tree, gap_tol, eps_len, conn_tol, step_budget };
    let mut matched_open = vec![false; n * 2];
    if let Some(r) = extend_dangling_tangent_rays(&mut ray_ctx, &mut new_eps, &mut matched_open, &mut snap_steps) { return (segments.to_vec(), 0, Some(r)); }

    let mut uf = UnionFind::new(n * 2);
    for (ei, &p) in eps.iter().enumerate() {
        if connected[ei] || snapped_to_conn[ei] || matched_open[ei] {
            continue;
        }
        let si = ei / 2;
        let env = AABB::from_corners([p.0 - gap_tol, p.1 - gap_tol], [p.0 + gap_tol, p.1 + gap_tol]);
        for cand in ep_tree.locate_in_envelope_intersecting(env) {
            let oj = cand.data;
            if oj <= ei || oj / 2 == si || connected[oj] || snapped_to_conn[oj] || matched_open[oj] {
                continue;
            }
            let q = eps[oj];
            if (p.0 - q.0).hypot(p.1 - q.1) <= gap_tol
                && !is_parallel_foldback(si, oj / 2, p, q)
            {
                uf.union(ei, oj);
            }
        }
    }
    let mut clusters: HashMap<usize, Vec<usize>> = HashMap::new();
    for ei in 0..(n * 2) {
        if connected[ei] || snapped_to_conn[ei] || matched_open[ei] {
            continue;
        }
        let r = uf.find(ei);
        clusters.entry(r).or_default().push(ei);
    }
    for (_root, members) in clusters {
        if members.len() < 2 {
            continue;
        }
        let (mut sx, mut sy) = (0.0, 0.0);
        for &ei in &members {
            sx += eps[ei].0;
            sy += eps[ei].1;
        }
        let cnt = members.len() as f64;
        let centroid = (sx / cnt, sy / cnt);
        for &ei in &members {
            new_eps[ei] = centroid;
            matched_open[ei] = true;
        }
    }

    for (ei, &p) in eps.iter().enumerate() {
        if connected[ei] || snapped_to_conn[ei] || matched_open[ei] {
            continue;
        }
        let si = ei / 2;
        let env = AABB::from_corners([p.0 - gap_tol, p.1 - gap_tol], [p.0 + gap_tol, p.1 + gap_tol]);
        let mut best_d = gap_tol;
        let mut best_pt: Option<(f64, f64)> = None;
        for cand in seg_tree.locate_in_envelope_intersecting(env) {
            let sj = cand.data;
            if sj == si {
                continue;
            }
            let proj = closest_point_on_segment(p, new_eps[2 * sj], new_eps[2 * sj + 1]);
            let d = (p.0 - proj.0).hypot(p.1 - proj.1);
            if d <= best_d && !is_parallel_foldback(si, sj, p, proj) {
                best_d = d;
                best_pt = Some(proj);
            }
        }
        if let Some(proj) = best_pt {
            new_eps[ei] = proj;
        }
    }

    let min_seg = (eps_len * 0.01).max(f64::MIN_POSITIVE);
    let mut snapped_count = 0usize;
    for (ei, &orig) in eps.iter().enumerate() {
        let moved = (new_eps[ei].0 - orig.0).hypot(new_eps[ei].1 - orig.1);
        if moved > eps_len * 0.1 {
            snapped_count += 1;
        }
    }
    let mut out = Vec::with_capacity(n);
    for (i, seg) in segments.iter().enumerate() {
        let a = new_eps[2 * i];
        let b = new_eps[2 * i + 1];
        let moved = (a.0 - seg.a.0).hypot(a.1 - seg.a.1) > eps_len * 0.1
            || (b.0 - seg.b.0).hypot(b.1 - seg.b.1) > eps_len * 0.1;
        if (b.0 - a.0).hypot(b.1 - a.1) > min_seg {
            out.push(OpenSeg {
                origin: seg.origin,
                a,
                b,
                layer: seg.layer.clone(),
                delta_area: seg.delta_area,
                exact_len: seg.exact_len,
                is_approx: seg.is_approx || moved,
                src_arc: if moved { None } else { seg.src_arc },
            });
        }
    }
    (out, snapped_count, None)
}

pub fn extract_cycles_from_point_segments(
    segments: &[((f64, f64), (f64, f64))],
    snap_tol: f64,
) -> Vec<Vec<[f64; 2]>> {
    extract_cycles_from_point_segments_deterministic(segments, snap_tol, 150_000, 1_000_000).0
}

/// Purely deterministic step-budgeted PSLG cycle extraction (`P1-G`): zero wall-clock `Instant::now()`
/// reads; returns `(cycles, budget_capped)`.
pub fn extract_cycles_from_point_segments_deterministic(
    segments: &[((f64, f64), (f64, f64))],
    snap_tol: f64,
    max_total_splits: usize,
    max_pair_checks: u64,
) -> (Vec<Vec<[f64; 2]>>, bool) {
    if segments.len() < 3 {
        return (Vec::new(), false);
    }
    let mut ox = f64::INFINITY;
    let mut oy = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &(a, b) in segments {
        for p in [a, b] {
            if p.0.is_finite() && p.1.is_finite() {
                ox = ox.min(p.0);
                oy = oy.min(p.1);
                max_x = max_x.max(p.0);
                max_y = max_y.max(p.1);
            }
        }
    }
    if !ox.is_finite() || !oy.is_finite() {
        return (Vec::new(), false);
    }
    let diag = (max_x - ox).hypot(max_y - oy);
    if !diag.is_finite() || diag <= 0.0 {
        return (Vec::new(), false);
    }
    let eps_len = local_length_tolerance(diag);
    let eps_area = eps_len * eps_len;
    let eff_snap = if snap_tol.is_finite() && snap_tol > 0.0 {
        snap_tol
    } else {
        eps_len
    };
    let wrapped: Vec<OpenSeg> = segments
        .iter()
        .map(|&(a, b)| OpenSeg::straight((a.0 - ox, a.1 - oy), (b.0 - ox, b.1 - oy), String::new()))
        .collect();
    let (cycles, _trunc, budget_reason) = extract_cycles_from_open_segments_local_with_limits(
        &wrapped,
        eff_snap,
        eps_len,
        eps_area,
        None,
        max_total_splits,
        Some(max_pair_checks),
        FacePolicy::default(),
        None,
    );
    if budget_reason.is_some() {
        return (Vec::new(), true);
    }
    let out = cycles
        .into_iter()
        .map(|c| c.pts.into_iter().map(|[x, y]| [x + ox, y + oy]).collect())
        .collect();
    (out, false)
}

/// Shared kernel minimal bounded CCW face extractor for tagged planar segment graphs
/// (used by `domains::aec_rooms` to eliminate duplicate planar noding & half-edge DCEL code).
/// Each segment is `(a_world, b_world, is_tagged)`; returns `((ccw_world_ring, tagged_edge_count), abort_or_truncation_reason)`.
pub fn extract_minimal_faces_with_tag_checked(
    segs_world: &[([f64; 2], [f64; 2], bool)],
    snap_tol: f64,
    min_seg_len: f64,
) -> (Vec<(Vec<[f64; 2]>, usize)>, Option<String>) {
    let (faces, reason) = extract_tagged_faces_with_sources(segs_world, snap_tol, min_seg_len);
    let rings = faces.into_iter().map(|f| (f.points, f.tagged_edge_count)).collect();
    (rings, reason)
}

pub struct TaggedFace {
    pub points: Vec<[f64; 2]>,
    pub tagged_edge_count: usize,
    /// (outgoing edge, original input segment, directed fraction of that input).
    /// Coincident contributors share the same outgoing edge index.
    pub contributors: Vec<(usize, usize, [f64; 2])>,
}

/// Keep the input index before short-edge filtering and through every noding split.
pub fn extract_tagged_faces_with_sources(
    segs_world: &[([f64; 2], [f64; 2], bool)],
    snap_tol: f64,
    min_seg_len: f64,
) -> (Vec<TaggedFace>, Option<String>) {
    if segs_world.len() < 3 {
        return (Vec::new(), None);
    }
    let (mut ox, mut oy) = (0.0_f64, 0.0_f64);
    let mut cnt = 0usize;
    for &(a, b, _) in segs_world {
        if a[0].is_finite() && a[1].is_finite() && b[0].is_finite() && b[1].is_finite() {
            ox += a[0] + b[0];
            oy += a[1] + b[1];
            cnt += 2;
        }
    }
    if cnt == 0 {
        return (Vec::new(), None);
    }
    ox /= cnt as f64;
    oy /= cnt as f64;
    let eps_len = min_seg_len.max(1e-9);
    let eps_area = eps_len * eps_len;
    let wrapped: Vec<OpenSeg> = segs_world
        .iter()
        .enumerate()
        .filter_map(|(index, &(a, b, is_tagged))| {
            let la = (a[0] - ox, a[1] - oy);
            let lb = (b[0] - ox, b[1] - oy);
            if (lb.0 - la.0).hypot(lb.1 - la.1) > eps_len {
                let mut segment = OpenSeg::straight(
                    la,
                    lb,
                    if is_tagged { "V".to_string() } else { "R".to_string() },
                );
                segment.origin = Some(EdgeSource::whole(index, 0));
                Some(segment)
            } else {
                None
            }
        })
        .collect();
    if wrapped.len() < 3 {
        return (Vec::new(), None);
    }
    let (cycles, trunc, budget) = extract_cycles_from_open_segments_local_with_limits(
        &wrapped,
        snap_tol.max(eps_len),
        eps_len,
        eps_area,
        Some(noding_budget_ms()),
        2_000_000,
        None,
        FacePolicy { minimal: true, ..Default::default() },
        None,
    );
    let reason = budget.or_else(|| trunc.then(|| "loop_cycle_step_limit_reached".to_string()));
    let faces = cycles
        .into_iter()
        .map(|c| {
            let world_pts = c.pts.into_iter().map(|[x, y]| [x + ox, y + oy]).collect();
            TaggedFace {
                points: world_pts,
                tagged_edge_count: c.tagged_edge_count,
                contributors: c.origins.edges.into_iter().map(|(edge, source)| {
                    (edge, source.chord[0], source.interval)
                }).collect(),
            }
        })
        .collect();
    (faces, reason)
}

#[allow(dead_code)]
pub fn extract_minimal_faces_with_tag(
    segs_world: &[([f64; 2], [f64; 2], bool)],
    snap_tol: f64,
    min_seg_len: f64,
) -> Vec<(Vec<[f64; 2]>, usize)> {
    extract_minimal_faces_with_tag_checked(segs_world, snap_tol, min_seg_len).0
}

/// Candidate contour signature (cyclic shift + orientation CW/CCW invariant,
/// translation- and scale-invariant in local shifted coordinates).
/// Distinguishes non-congruent-in-place shapes that share centroid/area/perimeter (e.g. A05
/// orthogonal `10×20` vs `20×10` cross rectangles), while collapsing identical duplicate drafts.
pub fn canonical_contour_signature(local_pts: &[[f64; 2]], dedup_eps: f64) -> (u128, usize) {
    let inv_eps = if dedup_eps.is_finite() && dedup_eps > 0.0 {
        1.0 / dedup_eps
    } else {
        1e6
    };
    let mut cleaned: Vec<[f64; 2]> = Vec::with_capacity(local_pts.len());
    for &p in local_pts {
        if !p[0].is_finite() || !p[1].is_finite() {
            continue;
        }
        if cleaned
            .last()
            .is_none_or(|prev| (p[0] - prev[0]).hypot(p[1] - prev[1]) > dedup_eps)
        {
            cleaned.push(p);
        }
    }
    while cleaned.len() >= 2
        && (cleaned[0][0] - cleaned[cleaned.len() - 1][0])
            .hypot(cleaned[0][1] - cleaned[cleaned.len() - 1][1])
            <= dedup_eps
    {
        cleaned.pop();
    }
    // Strip collinear intermediate vertices on polygonal edges (preserving corners & curves).
    if cleaned.len() >= 4 {
        let m = cleaned.len();
        let mut corners: Vec<[f64; 2]> = Vec::with_capacity(m);
        for i in 0..m {
            let prev = cleaned[(i + m - 1) % m];
            let cur = cleaned[i];
            let next = cleaned[(i + 1) % m];
            let ux = cur[0] - prev[0];
            let uy = cur[1] - prev[1];
            let vx = next[0] - cur[0];
            let vy = next[1] - cur[1];
            let lu = ux.hypot(uy);
            let lv = vx.hypot(vy);
            let cross = (ux * vy - uy * vx).abs();
            let dot = ux * vx + uy * vy;
            if dot > 0.0 && cross <= dedup_eps * (lu + lv) {
                continue;
            }
            corners.push(cur);
        }
        if corners.len() >= 3 {
            cleaned = corners;
        }
    }
    let mut q: Vec<[i64; 2]> = Vec::with_capacity(cleaned.len());
    for p in &cleaned {
        let qp = [(p[0] * inv_eps).round() as i64, (p[1] * inv_eps).round() as i64];
        if q.last().is_none_or(|&prev| prev != qp) {
            q.push(qp);
        }
    }
    while q.len() >= 2 && q.first() == q.last() {
        q.pop();
    }
    let n = q.len();
    if n == 0 {
        return (0, 0);
    }
    let mut hasher = xxhash_rust::xxh3::Xxh3::new();
    for p in cad_kernel::sort_order::canonical_traversal(n, true, |i| q[i], |i| q[n - 1 - i]) {
        hasher.update(&p[0].to_le_bytes());
        hasher.update(&p[1].to_le_bytes());
    }
    (hasher.digest128(), n)
}

pub type LoopOverlaySummary = CachedAllLoops;

pub fn partition_disjoint_bbox_components(bboxes: &[[f64; 4]], pad_rel: f64) -> Vec<Vec<usize>> {
    partition_by_bounds(bboxes.len(), pad_rel, |i| bboxes[i])
}

/// Keep the compressed sweep for large chains and dense cliques. The
/// small case has bounded pair count and needs no event or index buffers.
pub fn partition_by_bounds(
    n: usize, pad_rel: f64, bbox: impl Fn(usize) -> [f64; 4],
) -> Vec<Vec<usize>> {
    crate::components::groups(bounds_components(n, pad_rel, bbox))
}

pub fn bounds_components(
    n: usize, pad_rel: f64, bbox: impl Fn(usize) -> [f64; 4],
) -> UnionFind {
    let mut sets = UnionFind::new(n);
    if n < 2 {
        return sets;
    }
    let expanded: Vec<[f64; 4]> = (0..n)
        .map(|i| {
            let b = bbox(i);
            let pad = cad_kernel::ScaleContext::bbox_pad_rel(b, pad_rel);
            [b[0] - pad, b[1] - pad, b[2] + pad, b[3] + pad]
        })
        .collect();

    if n >= 64 {
        // Exact worst-case O(N log N) 2D rectangle connected components via X-sweep + lazy-merge
        // coordinate-compressed Y-segment-tree (immune to O(N^2) R-Tree cliques when giant borders
        // or dense hatches overlap thousands of inner boxes).
        let mut ys: Vec<f64> = Vec::with_capacity(n * 2);
        for b in &expanded {
            ys.push(b[1]);
            ys.push(b[3]);
        }
        ys.sort_by(f64::total_cmp);
        ys.dedup();
        let m = ys.len();
        if m > 0 {
            let mut order: Vec<usize> = (0..n).collect();
            order.sort_by(|&a, &b| {
                expanded[a][0]
                    .total_cmp(&expanded[b][0])
                    .then_with(|| a.cmp(&b))
            });

            #[derive(Clone, Copy)]
            struct SegNode {
                cover_x1: f64,
                cover_id: usize,
                merged_x1: f64,
                merged_id: usize,
                dirty: bool,
            }
            impl SegNode {
                const EMPTY: Self = Self {
                    cover_x1: f64::NEG_INFINITY,
                    cover_id: 0,
                    merged_x1: f64::NEG_INFINITY,
                    merged_id: 0,
                    dirty: false,
                };
            }

            let mut seg = vec![SegNode::EMPTY; 4 * m + 4];

            fn collect_and_merge_dirty(
                u: usize,
                nl: usize,
                nr: usize,
                cur_id: usize,
                cur_x0: f64,
                seg: &mut [SegNode],
                sets: &mut UnionFind,
            ) -> (f64, usize) {
                let mut best = (f64::NEG_INFINITY, 0usize);
                let node = seg[u];
                if node.cover_x1 >= cur_x0 {
                    sets.union(cur_id, node.cover_id);
                    if node.cover_x1 > best.0 {
                        best = (node.cover_x1, node.cover_id);
                    }
                }
                if node.merged_x1 >= cur_x0 {
                    sets.union(cur_id, node.merged_id);
                    if node.merged_x1 > best.0 {
                        best = (node.merged_x1, node.merged_id);
                    }
                }
                if nl < nr {
                    let mid = (nl + nr) >> 1;
                    for (c, cl, cr) in [(u << 1, nl, mid), ((u << 1) | 1, mid + 1, nr)] {
                        if seg[c].dirty {
                            let cb = collect_and_merge_dirty(
                                c, cl, cr, cur_id, cur_x0, seg, sets,
                            );
                            if cb.0 > best.0 {
                                best = cb;
                            }
                        } else if seg[c].merged_x1 >= cur_x0 {
                            sets.union(cur_id, seg[c].merged_id);
                            if seg[c].merged_x1 > best.0 {
                                best = (seg[c].merged_x1, seg[c].merged_id);
                            }
                        }
                    }
                }
                seg[u].merged_x1 = best.0;
                seg[u].merged_id = best.1;
                seg[u].dirty = false;
                best
            }

            #[allow(clippy::too_many_arguments)]
            fn insert_and_union(
                u: usize,
                nl: usize,
                nr: usize,
                ql: usize,
                qr: usize,
                cur_id: usize,
                cur_x0: f64,
                cur_x1: f64,
                seg: &mut [SegNode],
                sets: &mut UnionFind,
            ) {
                if seg[u].cover_x1 >= cur_x0 {
                    sets.union(cur_id, seg[u].cover_id);
                }
                if ql <= nl && nr <= qr {
                    if seg[u].merged_x1 >= cur_x0 {
                        sets.union(cur_id, seg[u].merged_id);
                    }
                    if seg[u].dirty {
                        let _ = collect_and_merge_dirty(
                            u, nl, nr, cur_id, cur_x0, seg, sets,
                        );
                    }
                    if cur_x1 > seg[u].cover_x1 {
                        seg[u].cover_x1 = cur_x1;
                        seg[u].cover_id = cur_id;
                    }
                    if cur_x1 > seg[u].merged_x1 {
                        seg[u].merged_x1 = cur_x1;
                        seg[u].merged_id = cur_id;
                    }
                    return;
                }
                let mid = (nl + nr) >> 1;
                if ql <= mid {
                    insert_and_union(
                        u << 1, nl, mid, ql, qr, cur_id, cur_x0, cur_x1, seg, sets,
                    );
                }
                if qr > mid {
                    insert_and_union(
                        (u << 1) | 1,
                        mid + 1,
                        nr,
                        ql,
                        qr,
                        cur_id,
                        cur_x0,
                        cur_x1,
                        seg,
                        sets,
                    );
                }
                seg[u].dirty = true;
            }

            let y_max = m - 1;
            for idx in order {
                let cur = expanded[idx];
                let ql = ys.binary_search_by(|v| v.total_cmp(&cur[1])).unwrap_or(0);
                let qr = ys.binary_search_by(|v| v.total_cmp(&cur[3])).unwrap_or(y_max);
                insert_and_union(
                    1,
                    0,
                    y_max,
                    ql,
                    qr,
                    idx,
                    cur[0],
                    cur[2],
                    &mut seg,
                    &mut sets,
                );
            }
        }
    } else {
        use rstar::Envelope;
        let envelope = |[x, y, u, v]: [f64; 4]| AABB::from_corners([x, y], [u, v]);
        for (i, &b) in expanded.iter().enumerate() {
            let bounds = envelope(b);
            for (j, &other) in expanded[..i].iter().enumerate() {
                if bounds.intersects(&envelope(other)) {
                    sets.union(i, j);
                }
            }
        }
    }

    sets
}

struct TangentRayCtx<'a> {
    segments: &'a [OpenSeg],
    eps: &'a [(f64, f64)],
    connected: &'a [bool],
    snapped_to_conn: &'a [bool],
    ep_tree: &'a RTree<GeomWithData<[f64; 2], usize>>,
    seg_tree: &'a RTree<GeomWithData<rstar::primitives::Line<[f64; 2]>, usize>>,
    gap_tol: f64,
    eps_len: f64,
    conn_tol: f64,
    step_budget: u64,
}

fn outward_unit_tangent(seg: &OpenSeg, ei: usize, min_len: f64) -> Option<(f64, f64)> {
    let (dx, dy) = if ei.is_multiple_of(2) {
        (seg.a.0 - seg.b.0, seg.a.1 - seg.b.1)
    } else {
        (seg.b.0 - seg.a.0, seg.b.1 - seg.a.1)
    };
    let len = dx.hypot(dy);
    (len.is_finite() && len > min_len).then_some((dx / len, dy / len))
}

fn parallel_foldback_check(
    ctx: &TangentRayCtx<'_>,
    si: usize,
    sj: usize,
    p: (f64, f64),
    q: (f64, f64),
) -> bool {
    let (sa, sb) = (&ctx.segments[si], &ctx.segments[sj]);
    let (ux, uy) = (sa.b.0 - sa.a.0, sa.b.1 - sa.a.1);
    let (vx, vy) = (sb.b.0 - sb.a.0, sb.b.1 - sb.a.1);
    let (lu, lv) = (ux.hypot(uy), vx.hypot(vy));
    let (bx, by) = (q.0 - p.0, q.1 - p.1);
    let lb = bx.hypot(by);
    if lu <= ctx.eps_len || lv <= ctx.eps_len || lb <= ctx.conn_tol {
        return false;
    }
    (ux * vy - uy * vx).abs() / (lu * lv) < 0.15
        && (ux * bx + uy * by).abs() / (lu * lb) < 0.35
}

/// Extend dangling endpoints along their outward tangent rays to close L-corners
/// (ray-ray) and T-junction undershoots (ray-segment) without distorting small features.
fn extend_dangling_tangent_rays(
    ctx: &mut TangentRayCtx<'_>,
    new_eps: &mut [(f64, f64)],
    matched_open: &mut [bool],
    snap_steps: &mut u64,
) -> Option<String> {
    const SIN_15_DEG: f64 = 0.258819;
    let min_len = (ctx.gap_tol * 0.25).max(ctx.eps_len * 4.0);
    let n_eps = ctx.eps.len();
    // Pass 2a: L-corner ray-ray extend between dangling pairs.
    for ei in 0..n_eps {
        if ctx.connected[ei] || ctx.snapped_to_conn[ei] || matched_open[ei] {
            continue;
        }
        *snap_steps += 1;
        if *snap_steps > ctx.step_budget {
            return Some(format!(
                "loop_noding_budget_exceeded(n_segments={}, processed={})",
                ctx.segments.len(),
                ei / 2
            ));
        }
        let si = ei / 2;
        let Some(u) = outward_unit_tangent(&ctx.segments[si], ei, min_len) else {
            continue;
        };
        let p = ctx.eps[ei];
        let search = 2.0 * ctx.gap_tol;
        let env = AABB::from_corners([p.0 - search, p.1 - search], [p.0 + search, p.1 + search]);
        let mut best: Option<(f64, usize, (f64, f64))> = None;
        for cand in ctx.ep_tree.locate_in_envelope_intersecting(env) {
            let oj = cand.data;
            let sj = oj / 2;
            if oj <= ei || sj == si || ctx.connected[oj] || ctx.snapped_to_conn[oj] || matched_open[oj] {
                continue;
            }
            let Some(v) = outward_unit_tangent(&ctx.segments[sj], oj, min_len) else {
                continue;
            };
            let denom = u.0 * v.1 - u.1 * v.0;
            if denom.abs() < SIN_15_DEG {
                continue;
            }
            let q = ctx.eps[oj];
            if parallel_foldback_check(ctx, si, sj, p, q) {
                continue;
            }
            let (wx, wy) = (q.0 - p.0, q.1 - p.1);
            let t = (wx * v.1 - wy * v.0) / denom;
            let s = (wx * u.1 - wy * u.0) / denom;
            if t > 0.0 && t <= ctx.gap_tol && s > 0.0 && s <= ctx.gap_tol {
                let score = t + s;
                if best.is_none_or(|(b, _, _)| score < b) {
                    best = Some((score, oj, (p.0 + t * u.0, p.1 + t * u.1)));
                }
            }
        }
        if let Some((_, oj, hit)) = best {
            new_eps[ei] = hit;
            new_eps[oj] = hit;
            matched_open[ei] = true;
            matched_open[oj] = true;
        }
    }
    // Pass 2b: T-junction ray-segment extend onto existing segments.
    for ei in 0..n_eps {
        if ctx.connected[ei] || ctx.snapped_to_conn[ei] || matched_open[ei] {
            continue;
        }
        let si = ei / 2;
        let Some(u) = outward_unit_tangent(&ctx.segments[si], ei, min_len) else {
            continue;
        };
        let p = ctx.eps[ei];
        let env = AABB::from_corners(
            [p.0 - ctx.gap_tol, p.1 - ctx.gap_tol],
            [p.0 + ctx.gap_tol, p.1 + ctx.gap_tol],
        );
        let mut best: Option<(f64, (f64, f64))> = None;
        for cand in ctx.seg_tree.locate_in_envelope_intersecting(env) {
            let sj = cand.data;
            if sj == si {
                continue;
            }
            let (a, b) = (new_eps[2 * sj], new_eps[2 * sj + 1]);
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            let len_j = dx.hypot(dy);
            if len_j <= ctx.eps_len {
                continue;
            }
            let denom = u.0 * dy - u.1 * dx;
            if denom.abs() / len_j < SIN_15_DEG {
                continue;
            }
            let (wx, wy) = (a.0 - p.0, a.1 - p.1);
            let t = (wx * dy - wy * dx) / denom;
            let u_seg = (wx * u.1 - wy * u.0) / denom;
            if t > 0.0 && t <= ctx.gap_tol && (0.0..=1.0).contains(&u_seg) {
                let hit = (p.0 + t * u.0, p.1 + t * u.1);
                if !parallel_foldback_check(ctx, si, sj, p, hit)
                    && best.is_none_or(|(bt, _)| t < bt)
                {
                    best = Some((t, hit));
                }
            }
        }
        if let Some((_, hit)) = best {
            new_eps[ei] = hit;
            matched_open[ei] = true;
        }
    }
    None
}

#[cfg(test)]
mod tangent_ray_tests {
    use super::*;

    #[test]
    fn l_corner_two_leg_undershoot_closes_to_exact_corner() {
        let segs = vec![
            OpenSeg::straight((0.0, 0.0), (92.0, 0.0), "W"),
            OpenSeg::straight((100.0, 8.0), (100.0, 50.0), "W"),
            OpenSeg::straight((100.0, 50.0), (0.0, 50.0), "W"),
            OpenSeg::straight((0.0, 50.0), (0.0, 0.0), "W"),
        ];
        let (snapped, count, err) = snap_open_segments_with_tol_local(&segs, 10.0, 1e-6);
        assert!(err.is_none());
        assert_eq!(count, 2);
        assert!((snapped[0].b.0 - 100.0).hypot(snapped[0].b.1 - 0.0) < 1e-9);
        assert!((snapped[1].a.0 - 100.0).hypot(snapped[1].a.1 - 0.0) < 1e-9);
    }

    #[test]
    fn diagonal_t_junction_extends_along_exact_45_degree_ray() {
        let segs = vec![
            OpenSeg::straight((0.0, 0.0), (100.0, 0.0), "W"),
            OpenSeg::straight((50.0, 50.0), (10.0, 10.0), "W"),
        ];
        let (snapped, count, err) = snap_open_segments_with_tol_local(&segs, 20.0, 1e-6);
        assert!(err.is_none());
        assert_eq!(count, 1);
        assert!((snapped[1].b.0 - 0.0).hypot(snapped[1].b.1 - 0.0) < 1e-9);
    }
}

