//! Partition independently for each requested scope. Only identical sets of
//! original segment indices may share a noding result and its local tolerance.
use super::{
    partition_by_bounds,
    snap_open_segments_with_tol_local, OpenSeg, PolyCurveSeg, StitchedCycleLocal,
};
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use std::collections::{BTreeMap, HashSet};

mod sparse;
pub(super) use sparse::LinePlan;

#[derive(Default)]
pub struct SpaceOpenStitchSummary {
    pub stitched: Vec<StitchedCycleLocal>,
    pub processed: usize,
    pub gap_snapped: usize,
    pub reasons: Vec<String>,
    pub any_step_trunc: bool,
    pub(super) used_approx: bool,
    pub(super) approximate_layers: HashSet<String>,
    pub(super) isolated: BTreeMap<String, Vec<StitchedCycleLocal>>,
    pub(super) restitch_segs: usize,
    pub(super) deferred: Option<Deferred>,
    pub(super) failures: BTreeMap<String, &'static str>,
}

pub(super) enum LayerJob {
    Whole,
    Reuse(String),
    Isolated(String),
}

// A collection of already closed walks has no dangling endpoint
// to repair. Count ends before snapping; nearby distinct rings are common.
fn closed_walks(segs: &[&OpenSeg], comp: &[usize]) -> bool {
    if comp.len() < 3 || comp.iter().any(|&i| segs[i].is_approx) {
        return false;
    }
    let bits = |x: f64| if x == 0. { 0 } else { x.to_bits() };
    let mut degree = FxHashMap::default();
    for &i in comp {
        for (x, y) in [segs[i].a, segs[i].b] {
            let count = degree.entry((bits(x), bits(y))).or_insert(0u8);
            *count += 1;
            if *count > 2 {
                return false;
            }
        }
    }
    degree.len() == comp.len()
}

type Ends = [(f64, f64); 2];
type Jobs = Vec<(Vec<usize>, LayerJob)>;

enum Prepared {
    Lines(Jobs),
    Layers(Deferred),
}

/// Keep the original indices and exact curve splits. Repartitioning the layer
/// after the whole pass could change local tolerances and spline ownership.
pub(super) struct Deferred {
    jobs: Jobs,
    replacements: BTreeMap<usize, Vec<OpenSeg>>,
    previous_precision: bool,
}

impl Deferred {
    pub(super) fn run(
        self,
        scene: &super::NormalizedScene,
        segments: &[OpenSeg],
        settings: (f64, f64, Option<f64>),
        budget: &super::overlay_budget::LoopWorkBudget,
    ) -> SpaceOpenStitchSummary {
        let (scale, height, gap) = settings;
        stitch_with_budget(
            scene, segments, scale, height, gap, false, false, None,
            Some(Prepared::Layers(self)), Some(budget),
        )
    }
}

fn components(
    ends: &impl Fn(usize) -> Ends, indices: &[usize], min_margin: f64, singles: bool,
) -> Vec<Vec<usize>> {
    let mut lengths: Vec<_> = indices
        .iter()
        .map(|&i| {
            let [a, b] = ends(i);
            (b.0 - a.0).hypot(b.1 - a.1)
        })
        .collect();
    let mid = lengths.len() / 2;
    let median = *lengths.select_nth_unstable_by(mid, f64::total_cmp).1;
    let local_margin = min_margin.max(median * 1e-3);
    drop(lengths);
    let sets = super::bounds_components(indices.len(), 1e-4, |i| {
        let [a, b] = ends(indices[i]);
        [
            a.0.min(b.0) - local_margin,
            a.1.min(b.1) - local_margin,
            a.0.max(b.0) + local_margin,
            a.1.max(b.1) + local_margin,
        ]
    });
    let mut groups = crate::components::groups_with_singles(sets, singles);
    for id in groups.iter_mut().flatten() {
        *id = indices[*id];
    }
    groups
}

fn plan<'a>(
    count: usize, ends: impl Fn(usize) -> Ends, layer: impl Fn(usize) -> &'a str,
    margin: f64, per_layer: bool, omit_singles: bool,
) -> Jobs {
    let all: Vec<_> = (0..count).collect();
    let mut jobs: Vec<_> = components(&ends, &all, margin, !omit_singles)
        .into_iter()
        .map(|group| (group, LayerJob::Whole))
        .collect();
    if !per_layer {
        return jobs;
    }
    if (1..count).all(|i| layer(i).eq_ignore_ascii_case(layer(0))) {
        for (_, job) in &mut jobs {
            *job = LayerJob::Reuse(layer(0).to_ascii_lowercase());
        }
        return jobs;
    }
    let mut by_layer = BTreeMap::<String, Vec<usize>>::new();
    for i in all {
        by_layer
            .entry(layer(i).to_ascii_lowercase())
            .or_default()
            .push(i);
    }
    let mut owner = vec![usize::MAX; count];
    for (j, (ids, _)) in jobs.iter().enumerate() {
        for &i in ids {
            owner[i] = j;
        }
    }
    for (key, indices) in by_layer {
        if indices.len() < 3 {
            continue;
        }
        for group in components(&ends, &indices, margin, false) {
            if group.len() < 3 {
                continue;
            }
            let j = owner[group[0]];
            if j != usize::MAX && jobs[j].0 == group {
                jobs[j].1 = LayerJob::Reuse(key.clone());
            } else {
                jobs.push((group, LayerJob::Isolated(key.clone())));
            }
        }
    }
    jobs
}

fn partition_margin(scale: f64, text_height: f64, gap: Option<f64>) -> f64 {
    gap.filter(|gt| gt.is_finite() && *gt > 0.0)
        .map(|gt| gt * scale)
        .unwrap_or(0.0)
        .max(text_height * scale * 1e-2)
        .max(1e-12)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn stitch_open_segments_for_space(
    scene: &super::NormalizedScene,
    open_segments: &[OpenSeg],
    scale: f64,
    med_text_h_world: f64,
    gap_tol_opt: Option<f64>,
    per_layer: bool,
    jobs: Option<Jobs>,
    loop_budget: Option<&super::overlay_budget::LoopWorkBudget>,
) -> SpaceOpenStitchSummary {
    stitch_with_budget(
        scene,
        open_segments,
        scale,
        med_text_h_world,
        gap_tol_opt,
        per_layer,
        false,
        None,
        jobs.map(Prepared::Lines),
        loop_budget,
    )
}

pub(super) fn line_faces(
    scene: &super::NormalizedScene,
    lines: &[OpenSeg],
    scale: f64,
    med_text_h_world: f64,
) -> SpaceOpenStitchSummary {
    stitch(scene, lines, scale, med_text_h_world, None, false, true, None, None)
}

#[derive(Default)]
pub(super) struct Skips {
    pub log: std::sync::Mutex<Vec<(super::EdgeSource, f64, f64)>>,
    pub retain: bool,
}

// Select source rows before chord connectivity can lose a narrow face.
// Only participating splines count, never a frame or text in the same box.
fn spline_groups(scene: &super::NormalizedScene, segs: &[&OpenSeg]) -> Vec<Vec<usize>> {
    let mut rows = segs.iter().filter(|s| s.is_approx)
        .filter_map(|s| s.origin.map(|src| src.chord[0])).collect::<Vec<_>>();
    rows.dedup();
    rows.retain(|&i| scene.entities.get(i).is_some_and(|e| e.spline_map.is_some()));
    rows.sort_unstable();
    rows.dedup();
    let mut groups = partition_by_bounds(rows.len(), 0., |i| scene.entities[rows[i]].bbox);
    groups.retain(|g| g.len() > 1 || scene.entities[rows[g[0]]].spline_map.as_ref()
        .is_some_and(|map| matches!(map.spans.as_slice(), [s] if s.cubic_loop().is_some())));
    for group in &mut groups {
        for i in group.iter_mut() {
            *i = rows[*i];
        }
        group.sort_unstable();
    }
    groups
}

#[cfg(any(test, feature = "test-probes"))]
pub fn stitch_for_probe(
    scene: &super::NormalizedScene,
    open_segments: &[OpenSeg],
    scale: f64,
    med_text_h_world: f64,
    gap_tol_opt: Option<f64>,
) -> SpaceOpenStitchSummary {
    stitch(
        scene,
        open_segments,
        scale,
        med_text_h_world,
        gap_tol_opt,
        false,
        false,
        None,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn stitch(
    scene: &super::NormalizedScene,
    open_segments: &[OpenSeg],
    scale: f64,
    med_text_h_world: f64,
    gap_tol_opt: Option<f64>,
    per_layer: bool,
    line_faces: bool,
    skips: Option<&Skips>,
    prepared: Option<Jobs>,
) -> SpaceOpenStitchSummary {
    let env_budget = super::overlay_budget::has_custom_loop_budget()
        .then(super::overlay_budget::LoopWorkBudget::from_env);
    stitch_with_budget(
        scene,
        open_segments,
        scale,
        med_text_h_world,
        gap_tol_opt,
        per_layer,
        line_faces,
        skips,
        prepared.map(Prepared::Lines),
        env_budget.as_ref(),
    )
}

#[allow(clippy::too_many_arguments)]
fn stitch_with_budget(
    scene: &super::NormalizedScene,
    open_segments: &[OpenSeg],
    scale: f64,
    med_text_h_world: f64,
    gap_tol_opt: Option<f64>,
    per_layer: bool,
    line_faces: bool,
    skips: Option<&Skips>,
    prepared: Option<Prepared>,
    loop_budget: Option<&super::overlay_budget::LoopWorkBudget>,
) -> SpaceOpenStitchSummary {
    if let Some(lb) = loop_budget.filter(|lb| lb.is_exceeded() && !open_segments.is_empty()) {
        let mut summary = SpaceOpenStitchSummary::default();
        if let Some(Prepared::Layers(plan)) = prepared {
            for (_, job) in plan.jobs {
                if let LayerJob::Isolated(key) = job {
                    summary.failures.insert(key, "layer_loop_budget_exceeded");
                }
            }
        } else {
            summary.reasons.extend(lb.format_exceeded_reason());
        }
        return summary;
    }
    let finite_segs: Vec<&OpenSeg> = open_segments
        .iter()
        .filter(|s| {
            s.a.0.is_finite()
                && s.a.1.is_finite()
                && s.b.0.is_finite()
                && s.b.1.is_finite()
                && (s.b.0 - s.a.0).hypot(s.b.1 - s.a.1) > 0.0
        })
        .collect();
    let mut summary = SpaceOpenStitchSummary::default();
    let (prepared, replacements, previous_precision) = match prepared {
        Some(Prepared::Layers(d)) => (Some(d.jobs), d.replacements, d.previous_precision),
        other => {
            let jobs = if let Some(Prepared::Lines(jobs)) = other { Some(jobs) } else { None };
            let allow_splits = !line_faces && skips.is_none() && !gap_tol_opt.is_some_and(|g| g > 0.);
            let (parts, precision) = prepare_splits(scene, &finite_segs, &mut summary, per_layer, allow_splits);
            if finite_segs.len() < 3 && !summary.used_approx && jobs.is_none() {
                summary.processed = finite_segs.len();
                return summary;
            }
            (jobs, parts, precision)
        }
    };
    let margin = partition_margin(scale, med_text_h_world, gap_tol_opt);
    let radial_keys: std::collections::BTreeSet<_> = replacements.keys()
        .filter_map(|&i| finite_segs[i].origin.map(|o| o.chord)).collect();
    let finite_segs = if replacements.is_empty() {
        finite_segs
    } else {
        let mut expanded = Vec::with_capacity(finite_segs.len());
        for (i, seg) in finite_segs.into_iter().enumerate() {
            match replacements.get(&i) {
                Some(parts) => expanded.extend(parts),
                None => expanded.push(seg),
            }
        }
        expanded
    };
    let mut cluster_jobs = prepared.unwrap_or_else(|| plan(
        finite_segs.len(), |i| [finite_segs[i].a, finite_segs[i].b],
        |i| &finite_segs[i].layer, margin, per_layer, false,
    ));
    // The planner appends isolated jobs after all whole/reusable jobs.
    let deferred = per_layer.then(|| {
        let pivot = cluster_jobs.partition_point(|(_, job)| !matches!(job, LayerJob::Isolated(_)));
        cluster_jobs.split_off(pivot)
    }).filter(|jobs| !jobs.is_empty());
    let run_cluster = |(comp, layer_job): (Vec<usize>, LayerJob)| -> ClusterStitchResult {
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for &si in &comp {
            let s = finite_segs[si];
            for p in [s.a, s.b] {
                min_x = min_x.min(p.0);
                min_y = min_y.min(p.1);
                max_x = max_x.max(p.0);
                max_y = max_y.max(p.1);
            }
        }
        let cluster_ox = 0.5 * (min_x + max_x);
        let cluster_oy = 0.5 * (min_y + max_y);
        let cluster_diag = (max_x - min_x).hypot(max_y - min_y);
        if !cluster_ox.is_finite()
            || !cluster_oy.is_finite()
            || !cluster_diag.is_finite()
            || cluster_diag <= 0.0
        {
            return ClusterStitchResult {
                processed: 0,
                gap_snapped: 0,
                stitched: Vec::new(),
                reasons: Vec::new(),
                step_trunc: false,
                work_exceeded: false,
                used_approx: false,
                layer_job,
            };
        }
        let drafting = super::local_length_tolerance(cluster_diag);
        // A user-specified ceiling also applies to implicit endpoint clustering,
        // not just the subsequent repair pass. Keep a local roundoff floor.
        let open_eps_len = gap_tol_opt.map_or_else(|| {
            if !line_faces && closed_walks(&finite_segs, &comp) {
                super::local_roundoff(drafting)
            } else {
                drafting
            }
        }, |gap| {
            drafting.min(gap * scale).max(super::local_roundoff(drafting))
        });
        let open_eps_area = open_eps_len * open_eps_len;
        let snap_tol_space = open_eps_len;
        let min_length = if line_faces {
            super::local_roundoff(open_eps_len)
        } else {
            open_eps_len * 0.01
        };

        let local_open: Vec<OpenSeg> = comp
            .iter()
            .map(|&si| finite_segs[si])
            .filter(|s| {
                let len = (s.b.0 - s.a.0).hypot(s.b.1 - s.a.1);
                // A returning cubic can have nearly coincident X and Y
                // extrema. Dropping that integrated chord opens the loop
                // before the protected-node policy has a chance to run.
                if len <= min_length && s.is_approx && s.exact_len > 0.
                    && s.origin.is_some_and(|o| radial_keys.contains(&o.chord)
                        && scene.entities[o.chord[0]].spline_map.is_some())
                {
                    return len > super::local_roundoff(drafting);
                }
                if len <= min_length {
                    if let (Some(log), Some(src)) = (skips, s.origin) {
                        log.log.lock().unwrap_or_else(|e| e.into_inner()).push((src, len, min_length));
                        return log.retain;
                    }
                }
                len > min_length
            })
            .map(|s| OpenSeg {
                origin: s.origin,
                a: (s.a.0 - cluster_ox, s.a.1 - cluster_oy),
                b: (s.b.0 - cluster_ox, s.b.1 - cluster_oy),
                layer: s.layer.clone(),
                delta_area: s.delta_area,
                exact_len: s.exact_len,
                is_approx: s.is_approx,
                src_arc: s.src_arc.map(|mut arc| {
                    arc.center.0 -= cluster_ox;
                    arc.center.1 -= cluster_oy;
                    arc
                }),
            })
            .collect();

        let processed = local_open.len();
        if processed < 3 {
            return ClusterStitchResult {
                processed,
                gap_snapped: 0,
                stitched: Vec::new(),
                reasons: Vec::new(),
                step_trunc: false,
                work_exceeded: false,
                used_approx: false,
                layer_job,
            };
        }
        if let Some(lb) = loop_budget {
            if !lb.charge_work(processed as u64, "open_segment_stitching") {
                return ClusterStitchResult {
                    processed: 0,
                    gap_snapped: 0,
                    stitched: Vec::new(),
                    reasons: lb.format_exceeded_reason().into_iter().collect(),
                    step_trunc: false,
                    work_exceeded: lb.is_exceeded(),
                    used_approx: false,
                    layer_job,
                };
            }
        }

        let mut reasons = Vec::new();
        let mut gap_snapped = 0usize;
        let snapped_open: Vec<OpenSeg>;
        let seg_slice: &[OpenSeg] = match gap_tol_opt {
            Some(gt) if gt.is_finite() && gt * scale > snap_tol_space => {
                let (snapped, sn_cnt, snap_budget_err) =
                    snap_open_segments_with_tol_local(&local_open, gt * scale, open_eps_len);
                gap_snapped += sn_cnt;
                if let Some(reason) = snap_budget_err {
                    reasons.push(reason);
                }
                snapped_open = snapped;
                &snapped_open
            }
            _ => &local_open,
        };

        let mut policy = if line_faces {
            super::FacePolicy::LINE
        } else {
            super::FacePolicy::measurement()
        };
        // A chain on one analytic support failed the full-turn test above.
        // Do not let the fallback chord graph bridge that same gap implicitly.
        if gap_tol_opt.is_none() && seg_slice.first().and_then(|s| s.src_arc).is_some_and(|a| {
            a.crossing_frame().is_some_and(|(_, scale)| seg_slice.iter().all(|s| {
                s.src_arc.is_some_and(|b| super::arc_overlap::same_conic(a, b, scale))
            }))
        }) {
            policy.strict_cluster = true;
            policy.strict_split = true;
        }
        if skips.is_none() && !gap_tol_opt.is_some_and(|gap| gap > 0.) {
            match super::polygonize::source_plane(scene, seg_slice) {
                height @ (Ok(_) | Err("different_planes" | "non_horizontal")) => {
                    policy.polygon_plane = Some((scene, height));
                }
                Err(reason) => crate::cad_trace!("topo.polygonizer", "used"=>"legacy",
                    "edges"=>seg_slice.len(), "reason"=>reason),
            }
        }
        let spline_only = !replacements.is_empty() && seg_slice.iter().all(|s|
            s.origin.is_some_and(|o| scene.entities[o.chord[0]].spline_map.is_some()));
        let precision = if replacements.is_empty() { None } else {
            let keys: std::collections::BTreeSet<_> = seg_slice.iter()
                .filter(|s| s.is_approx && s.exact_len > 0. && s.src_arc.is_none())
                .filter_map(|s| s.origin.map(|o| o.chord))
                .filter(|key| previous_precision || radial_keys.contains(key)).collect();
            // The two sides of a recovered lens already share one node.
            // A fraction of the drawing gap can still collapse its interior.
            let local_tol = if spline_only {
                super::local_roundoff(drafting).min(open_eps_len)
            } else {
                open_eps_len * 1e-5
            };
            (!keys.is_empty()).then(|| super::spline_nodes::Precision {
                keys, already_noded: false, tol: local_tol.max(
                    64. * f64::EPSILON * cluster_ox.abs().max(cluster_oy.abs())),
            })
        };
        // In a radially aligned strip the separation can be smaller than
        // the snap tolerance of the entire connected component.
        let open_eps_area = if let Some(ref p) = precision {
            let radial = seg_slice.iter().all(|s| p.contains(s) || s.src_arc.is_some()) && seg_slice.iter().any(|s| p.contains(s) && s.origin.is_some_and(|o|
                scene.entities[o.chord[0]].projected_arc.is_some()));
            // Verified spline crossings can delimit a lens smaller than
            // the square of the component's drafting gap.
            if radial || spline_only {
                p.tol.powi(2).min(open_eps_area)
            } else { open_eps_area }
        } else { open_eps_area };
        let (eff_max_splits, eff_max_pairs) = match loop_budget.and_then(|lb| lb.remaining_work()) {
            Some(0) => (0usize, Some(0u64)),
            Some(rem) => (
                (rem as usize).min(1_500_000).max(1),
                Some(rem.min(6_000_000)),
            ),
            None => (1_500_000usize, None),
        };
        let (mut stitched_local, step_trunc, noding_budget_err) =
            super::extract_cycles_from_open_segments_local_with_limits(
                seg_slice, snap_tol_space, open_eps_len, open_eps_area,
                Some(super::noding_budget_ms()), eff_max_splits, eff_max_pairs, policy, precision.as_ref(),
            );
        if let Some(lb) = loop_budget {
            let cycle_work: u64 = stitched_local
                .iter()
                .map(|c| (c.pts.len() as u64).saturating_mul(2))
                .sum::<u64>()
                .saturating_add(
                    if noding_budget_err
                        .as_deref()
                        .is_some_and(|r| r.starts_with("loop_noding_budget_exceeded"))
                        && eff_max_pairs.is_some()
                    {
                        eff_max_pairs.unwrap_or(0).saturating_add(1)
                    } else {
                        (seg_slice.len() as u64).saturating_mul(2)
                    },
                );
            if !lb.charge_work(cycle_work, "open_segment_noding") {
                if let Some(r) = lb.format_exceeded_reason() {
                    return ClusterStitchResult {
                        processed,
                        gap_snapped,
                        stitched: Vec::new(),
                        reasons: vec![r],
                        step_trunc: false,
                        work_exceeded: true,
                        used_approx: false,
                        layer_job,
                    };
                }
            }
        }
        if let Some(reason) = noding_budget_err {
            reasons.push(reason);
        } else if !line_faces && !step_trunc && !gap_tol_opt.is_some_and(|gt| gt > 0.) {
            let mut refined = false;
            if let Some(rebuilt) = super::spline_nodes::refine(
                scene, seg_slice, &stitched_local, [cluster_ox, cluster_oy], open_eps_len,
            ) {
                stitched_local = rebuilt;
                refined = true;
            } else if let Some(rebuilt) = super::curve_nodes::refine(
                scene, seg_slice, &stitched_local, [cluster_ox, cluster_oy], open_eps_len,
            ) {
                stitched_local = rebuilt;
                refined = true;
            }
            if (refined || precision.is_some()) && gap_snapped == 0 && reasons.is_empty() {
                super::spline_nodes::integrate_partition(
                    scene, &mut stitched_local, [cluster_ox, cluster_oy], comp[0],
                );
            }
        }
        let used_approx = !stitched_local.is_empty()
            && (seg_slice.iter().any(|s| s.is_approx)
                || stitched_local.iter().any(|c| c.used_approx));
        let is_pure_cluster = matches!(layer_job, LayerJob::Reuse(_));
        // A shared subdivision ID is local to this space and layer job.
        // A transverse LINE can divide an integrated spline into adjacent
        // faces. Require all curved pieces to have been integrated before
        // noding; never group independent contours by bbox alone.
        let partition = precision.as_ref().filter(|_| spline_only || (
            reasons.is_empty() && !step_trunc && seg_slice.iter().all(|s| {
                s.origin.is_some_and(|o| {
                    let e = &scene.entities[o.chord[0]];
                    e.etype == "LINE" || (e.spline_map.is_some() && s.exact_len > 0.)
                })
            })
        ));
        for cyc in &mut stitched_local {
            if !line_faces && !step_trunc && reasons.is_empty() && !gap_tol_opt.is_some_and(|g| g > 0.) {
                super::spline_nodes::integrate_walk(scene, cyc, [cluster_ox, cluster_oy]);
            }
            if cyc.exact_area.is_some() && cyc.origins.cluster.is_none()
                && cyc.origins.edges.len() == cyc.pts.len()
                && partition.is_some_and(|p| cyc.origins.edges.iter().all(|(_, s)|
                    p.keys.contains(&s.chord) || scene.entities[s.chord[0]].etype == "LINE"))
            {
                cyc.origins.spline_partition = Some(comp[0]);
            }
            cyc.reuse_for_layer = is_pure_cluster;
            if line_faces {
                cyc.line_resolution = min_length;
            }
            for pt in &mut cyc.pts {
                pt[0] += cluster_ox;
                pt[1] += cluster_oy;
            }
            if let Some(ref mut segs) = cyc.curve_segments {
                for seg in segs {
                    match seg {
                        PolyCurveSeg::Line(p0, p1) => {
                            p0[0] += cluster_ox;
                            p0[1] += cluster_oy;
                            p1[0] += cluster_ox;
                            p1[1] += cluster_oy;
                        }
                        PolyCurveSeg::Shallow(arc, ends) => {
                            arc.center.0 += cluster_ox;
                            arc.center.1 += cluster_oy;
                            for p in ends {
                                p[0] += cluster_ox;
                                p[1] += cluster_oy;
                            }
                        }
                        PolyCurveSeg::Arc(arc) => {
                            arc.center.0 += cluster_ox;
                            arc.center.1 += cluster_oy;
                        }
                    }
                }
            }
        }
        ClusterStitchResult {
            processed,
            gap_snapped,
            stitched: stitched_local,
            reasons,
            step_trunc,
            work_exceeded: false,
            used_approx,
            layer_job,
        }
    };

    let cluster_results: Vec<ClusterStitchResult> =
        // Both admission and the post-noding charge consume the same budget.
        // Only independent clusters without a budget can race each other.
        if loop_budget.is_none()
            && cluster_jobs.len() >= 2
            && finite_segs.len() >= 256
        {
            let request = cad_kernel::request_ctx::RequestContext::capture();
            cad_runtime::compute_pool::run_in_compute_pool(|| {
                cluster_jobs.into_par_iter().map(|job| request.run(|| run_cluster(job))).collect()
            })
        } else {
            cluster_jobs.into_iter().map(run_cluster).collect()
        };

    summary.deferred = deferred.map(|jobs| Deferred { jobs, replacements, previous_precision });
    collect_results(&mut summary, cluster_results);
    summary
}

fn collect_results(
    summary: &mut SpaceOpenStitchSummary,
    results: Vec<ClusterStitchResult>,
) {
    let mut seen_reasons = HashSet::new();
    for res in results {
        if let LayerJob::Isolated(key) = &res.layer_job {
            let why = if res.work_exceeded {
                Some("layer_loop_budget_exceeded")
            } else if res.step_trunc || !res.reasons.is_empty() {
                Some("layer_stitch_incomplete")
            } else {
                None
            };
            if let Some(reason) = why {
                summary.failures.entry(key.clone()).or_insert(reason);
                continue;
            }
        }
        for reason in res.reasons {
            if seen_reasons.insert(reason.clone()) {
                summary.reasons.push(reason);
            }
        }
        summary.any_step_trunc |= res.step_trunc;
        if let LayerJob::Reuse(key) | LayerJob::Isolated(key) = &res.layer_job {
            if res.used_approx || res.gap_snapped > 0 {
                summary.approximate_layers.insert(key.clone());
            }
        }
        if let LayerJob::Isolated(key) = res.layer_job {
            summary.restitch_segs += res.processed;
            summary
                .isolated
                .entry(key)
                .or_default()
                .extend(res.stitched);
        } else {
            summary.processed += res.processed;
            summary.gap_snapped += res.gap_snapped;
            summary.used_approx |= res.used_approx;
            summary.stitched.extend(res.stitched);
        }
    }
}

struct ClusterStitchResult {
    processed: usize,
    gap_snapped: usize,
    stitched: Vec<StitchedCycleLocal>,
    reasons: Vec<String>,
    step_trunc: bool,
    work_exceeded: bool,
    used_approx: bool,
    layer_job: LayerJob,
}

fn prepare_splits(
    scene: &super::NormalizedScene,
    finite_segs: &[&OpenSeg],
    summary: &mut SpaceOpenStitchSummary,
    per_layer: bool,
    allow_splits: bool,
) -> (BTreeMap<usize, Vec<OpenSeg>>, bool) {
    let groups = spline_groups(scene, finite_segs);
    // An empty sampled graph does not prove disjointness or tangency.
    // Preserve this evidence even if the solver declines the whole group.
    summary.used_approx = !groups.is_empty();
    if per_layer {
        for group in &groups {
            let mut seen = HashSet::new();
            for &row in group {
                let key = scene.entities[row].layer.to_ascii_lowercase();
                if group.len() == 1 || !seen.insert(key.clone()) {
                    summary.approximate_layers.insert(key);
                }
            }
        }
    }

    // A pair of crossings can fall between adjacent samples, even in
    // different chord components. Resolve them before partitioning.
    let mut radial = std::collections::BTreeSet::new();
    let mut replacements = if allow_splits {
        let mut parts = super::spline_nodes::line_contacts(scene, finite_segs, &groups);
        super::curve_nodes::recover_lenses(scene, finite_segs, &mut parts, &mut radial);
        parts
    } else {
        BTreeMap::new()
    };
    let previous_precision = !replacements.is_empty();
    super::radial::align(scene, finite_segs, radial, &mut replacements);
    (replacements, previous_precision)
}
