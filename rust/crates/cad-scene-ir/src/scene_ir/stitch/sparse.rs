//! Plan large straight networks from borrowed endpoints, before allocating
//! rich edges. Curves need contact recovery *before* component formation.
use super::{Jobs, LayerJob, partition_margin, plan};
use crate::memory_budget;
use crate::scene_ir::{NormalizedScene, median_text_height_world};
use std::mem::size_of;

pub(in crate::scene_ir) struct LinePlan {
    pub(in crate::scene_ir) rows: Vec<usize>,
    pub(in crate::scene_ir) singles: usize,
    pub(in crate::scene_ir) jobs: Jobs,
}

impl LinePlan {
    pub(in crate::scene_ir) fn retained_bytes(&self) -> usize {
        self.rows.capacity() * size_of::<usize>()
            + self.jobs.capacity() * size_of::<(Vec<usize>, LayerJob)>()
            + self
                .jobs
                .iter()
                .map(|(ids, job)| {
                    ids.capacity() * size_of::<usize>()
                        + match job {
                            LayerJob::Whole => 0,
                            LayerJob::Reuse(name) | LayerJob::Isolated(name) => name.capacity(),
                        }
                })
                .sum::<usize>()
    }

    pub(in crate::scene_ir) fn prepare(scene: &NormalizedScene, layers: bool) -> Option<Self> {
        let entities = &scene.entities;
        let n = entities.len();
        if n < 8192 {
            return None;
        }
        // Peak sweep: <= 8 segment-tree nodes (40 B each) per row, boxes,
        // sorted endpoints, union-find, layer/owner lists and prior jobs.
        let _scratch = memory_budget::try_scratch(n.checked_mul(512)?)?;
        let space = &entities[0].space;
        let mut lines = Vec::with_capacity(n);
        for (i, e) in entities.iter().enumerate() {
            if i % 4096 == 0 && cad_kernel::request_ctx::request_cancelled() {
                return None;
            }
            if &e.space != space {
                return None;
            }
            if e.closed || e.occluded_by_wipeout || e.etype == "HATCH" || e.points.len() < 2 {
                continue;
            }
            let [a, b] = e.points.as_slice() else {
                return None;
            };
            if e.etype != "LINE"
                || !e.seg_curvatures.is_empty()
                || e.curve_segments.is_some()
                || e.projected_arc.is_some()
                || e.spline_map.is_some()
            {
                return None;
            }
            let length = (b[0] - a[0]).hypot(b[1] - a[1]);
            if !length.is_finite() || length <= 0. {
                return None;
            }
            if e.area_candidate() && scene.layers.measure_entity(e, false, false) {
                lines.push(i);
            }
        }
        if lines.len() < n / 2 {
            return None;
        }
        let margin = partition_margin(
            scene.space_scale(space),
            median_text_height_world(scene),
            None,
        );
        let mut jobs = plan(
            lines.len(),
            |i| {
                let xy = &entities[lines[i]].points;
                [(xy[0][0], xy[0][1]), (xy[1][0], xy[1][1])]
            },
            |i| &entities[lines[i]].layer,
            margin,
            layers,
            true,
        );
        // A layer median can connect edges that are singletons globally.
        // Retain the union of jobs; never repartition after removing rows.
        if jobs.is_empty() && lines.len() == n {
            crate::cad_trace!("area.sparse_plan", "lines" => n, "singles" => n,
                "materialized" => 0, "jobs" => 0);
            return Some(Self {
                rows: Vec::new(),
                singles: n,
                jobs,
            });
        }
        let mut remap = vec![usize::MAX; lines.len()];
        let mut singles = lines.len();
        for (ids, job) in &jobs {
            if !matches!(job, LayerJob::Isolated(_)) {
                singles -= ids.len();
            }
            for &i in ids {
                remap[i] = 0;
            }
        }
        let removed = remap.iter().filter(|&&k| k == usize::MAX).count();
        if removed < n / 2 {
            return None;
        }
        let mut rows = Vec::with_capacity(n - removed);
        let mut next = 0;
        let mut start = 0;
        for (&row, slot) in lines.iter().zip(&mut remap) {
            rows.extend(start..row);
            start = row + 1;
            if *slot != usize::MAX {
                *slot = next;
                next += 1;
                rows.push(row);
            }
        }
        rows.extend(start..n);
        for (ids, _) in &mut jobs {
            for id in ids {
                *id = remap[*id];
            }
        }
        crate::cad_trace!("area.sparse_plan", "lines" => lines.len(), "singles" => singles,
            "materialized" => next, "jobs" => jobs.len());
        Some(Self {
            rows,
            singles,
            jobs,
        })
    }
}
