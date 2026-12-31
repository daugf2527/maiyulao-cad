//! Mode 2: Interior 2D Layout (Imhof concentric candidates + rstar + deterministic simulated annealing).

use super::{
    evaluate_final_overlaps_with_segments, median_positive, LabelInput, LabelPlacement,
    LayoutMode, LayoutOptions, LayoutResult, PreferredSide, SplitMix64, LABEL_OVERLAP_WEIGHT,
    OBSTACLE_OVERLAP_WEIGHT, OUT_OF_BOUNDS_WEIGHT,
};
use crate::CadError;
use rstar::primitives::{GeomWithData, Line, Rectangle};
use rstar::{RTree, AABB};

// ============================================================================
// Mode 2: Interior 2D Layout (Imhof Candidates + rstar + Simulated Annealing)
// ============================================================================

#[derive(Debug, Clone)]
struct CandidateSlot {
    bbox: [f64; 4],
    padded: [f64; 4],
    tag: &'static str,
    base_cost: f64,
    hits_obstacle: bool,
}

pub(super) type ObsItem = GeomWithData<Rectangle<[f64; 2]>, usize>;
pub(super) type SegItem = GeomWithData<Line<[f64; 2]>, usize>;

pub(super) fn build_obstacle_rtree(obstacles: &[[f64; 4]]) -> RTree<ObsItem> {
    let items: Vec<ObsItem> = obstacles
        .iter()
        .enumerate()
        .map(|(i, b)| GeomWithData::new(Rectangle::from_corners([b[0], b[1]], [b[2], b[3]]), i))
        .collect();
    RTree::bulk_load(items)
}

pub(super) fn build_segment_rtree(segments: &[[f64; 4]]) -> RTree<SegItem> {
    let items: Vec<SegItem> = segments
        .iter()
        .enumerate()
        .map(|(i, s)| GeomWithData::new(Line::new([s[0], s[1]], [s[2], s[3]]), i))
        .collect();
    RTree::bulk_load(items)
}

/// Exact Liang-Barsky slab test for segment vs closed axis-aligned box.
pub(super) fn segment_intersects_box(seg: [f64; 4], b: [f64; 4]) -> bool {
    let [x0, y0, x1, y1] = seg;
    let [bx0, by0, bx1, by1] = b;
    let dx = x1 - x0;
    let dy = y1 - y0;
    let mut t0 = 0.0_f64;
    let mut t1 = 1.0_f64;
    for (p, q) in [(-dx, x0 - bx0), (dx, bx1 - x0), (-dy, y0 - by0), (dy, by1 - y0)] {
        if p == 0.0 {
            if q < 0.0 {
                return false;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                if r > t1 {
                    return false;
                }
                t0 = t0.max(r);
            } else {
                if r < t0 {
                    return false;
                }
                t1 = t1.min(r);
            }
        }
    }
    true
}

fn compute_local_anchor_densities(labels: &[LabelInput], radius: f64) -> Vec<usize> {
    let pts: Vec<GeomWithData<[f64; 2], usize>> = labels
        .iter()
        .enumerate()
        .map(|(i, l)| GeomWithData::new(l.anchor, i))
        .collect();
    let tree = RTree::bulk_load(pts);
    labels
        .iter()
        .map(|l| {
            let env = AABB::from_corners(
                [l.anchor[0] - radius, l.anchor[1] - radius],
                [l.anchor[0] + radius, l.anchor[1] + radius],
            );
            tree.locate_in_envelope(env).count()
        })
        .collect()
}

struct InteriorEvalCtx<'a> {
    margin: f64,
    obs_tree: &'a RTree<ObsItem>,
    seg_tree: &'a RTree<SegItem>,
    bounds: Option<[f64; 4]>,
}

fn generate_candidates_for_label(
    lbl: &LabelInput,
    local_density: usize,
    ctx: &InteriorEvalCtx<'_>,
) -> Vec<CandidateSlot> {
    let [ax, ay] = lbl.anchor;
    let w = lbl.width;
    let h = lbl.height;
    let d0 = ctx.margin.max(h * 0.15);
    let area = (w * h).max(1e-9);

    // Ring 0: 8 canonical Imhof positions ordered by cartographic preference.
    let ring0: [([f64; 2], &'static str, f64); 8] = [
        ([ax + d0, ay + d0], "ne", 0.00),
        ([ax - d0 - w, ay + d0], "nw", 0.08),
        ([ax + d0, ay - d0 - h], "se", 0.14),
        ([ax - d0 - w, ay - d0 - h], "sw", 0.22),
        ([ax - 0.5 * w, ay + d0], "n", 0.30),
        ([ax - 0.5 * w, ay - d0 - h], "s", 0.36),
        ([ax + d0, ay - 0.5 * h], "e", 0.42),
        ([ax - d0 - w, ay - 0.5 * h], "w", 0.48),
    ];

    let max_rings = if local_density >= 24 {
        5
    } else if local_density >= 12 {
        4
    } else if local_density >= 5 {
        3
    } else {
        2
    };

    let mut out = Vec::with_capacity(8 + (max_rings - 1) * 8);
    for (pos, tag, pref_cost) in ring0 {
        let bbox = [pos[0], pos[1], pos[0] + w, pos[1] + h];
        out.push(eval_candidate_slot(bbox, area, (tag, pref_cost), ctx));
    }

    // Concentric leader rings (staggered azimuths to prevent radial stacking).
    // Expand beyond `max_rings` whenever every candidate so far still hits an obstacle.
    let radial_multipliers = [1.15_f64, 2.25, 3.45, 4.75, 6.10];
    let ring_dirs = 8usize;
    let initial_rings = (max_rings - 1).min(radial_multipliers.len());
    for (ring_idx, &mult) in radial_multipliers.iter().enumerate() {
        if ring_idx >= initial_rings && out.iter().any(|c| !c.hits_obstacle) {
            break;
        }
        let rad_x = d0 + w * mult;
        let rad_y = d0 + h * (mult * 1.45);
        let phase = if ring_idx % 2 == 1 {
            std::f64::consts::PI / (ring_dirs as f64)
        } else {
            0.0
        };
        let ring_cost = 1.2 + (ring_idx as f64) * 1.1;
        for k in 0..ring_dirs {
            let theta = phase + (k as f64) * (2.0 * std::f64::consts::PI / (ring_dirs as f64));
            let cx = ax + rad_x * theta.cos();
            let cy = ay + rad_y * theta.sin();
            let bbox = [cx - 0.5 * w, cy - 0.5 * h, cx + 0.5 * w, cy + 0.5 * h];
            let pref = ring_cost + (k as f64) * 0.02;
            out.push(eval_candidate_slot(bbox, area, ("leader", pref), ctx));
        }
    }

    // Bias preferred_side if caller explicitly specified one.
    apply_preferred_side_bias(&mut out, lbl.preferred_side);
    out
}

fn apply_preferred_side_bias(cands: &mut [CandidateSlot], side: PreferredSide) {
    if side == PreferredSide::Auto {
        return;
    }
    for c in cands {
        let matches = match side {
            PreferredSide::Top => matches!(c.tag, "n" | "ne" | "nw"),
            PreferredSide::Bottom => matches!(c.tag, "s" | "se" | "sw"),
            PreferredSide::Right => matches!(c.tag, "e" | "ne" | "se"),
            PreferredSide::Left => matches!(c.tag, "w" | "nw" | "sw"),
            PreferredSide::Auto => true,
        };
        if !matches {
            c.base_cost += 0.35;
        }
    }
}

fn eval_candidate_slot(
    bbox: [f64; 4],
    area: f64,
    meta: (&'static str, f64),
    ctx: &InteriorEvalCtx<'_>,
) -> CandidateSlot {
    let half_m = 0.5 * ctx.margin;
    let padded = [
        bbox[0] - half_m,
        bbox[1] - half_m,
        bbox[2] + half_m,
        bbox[3] + half_m,
    ];
    let env = AABB::from_corners([bbox[0], bbox[1]], [bbox[2], bbox[3]]);
    let mut obs_penalty = 0.0_f64;
    let mut hits_obstacle = false;
    for item in ctx.obs_tree.locate_in_envelope_intersecting(env) {
        let ob = item.geom();
        let ob_box = [ob.lower()[0], ob.lower()[1], ob.upper()[0], ob.upper()[1]];
        if boxes_intersect_inclusive(bbox, ob_box) {
            hits_obstacle = true;
            let ov = box_overlap_area(bbox, ob_box);
            obs_penalty += OBSTACLE_OVERLAP_WEIGHT * (1.0 + ov / area);
        }
    }
    for item in ctx.seg_tree.locate_in_envelope_intersecting(env) {
        let g = item.geom();
        if segment_intersects_box([g.from[0], g.from[1], g.to[0], g.to[1]], bbox) {
            hits_obstacle = true;
            obs_penalty += OBSTACLE_OVERLAP_WEIGHT;
        }
    }

    let mut bounds_penalty = 0.0_f64;
    if let Some([bx0, by0, bx1, by1]) = ctx.bounds {
        let dx_l = (bx0 - bbox[0]).max(0.0);
        let dx_r = (bbox[2] - bx1).max(0.0);
        let dy_b = (by0 - bbox[1]).max(0.0);
        let dy_t = (bbox[3] - by1).max(0.0);
        let overflow = dx_l + dx_r + dy_b + dy_t;
        if overflow > 0.0 {
            let scale = (bbox[2] - bbox[0]).max(bbox[3] - bbox[1]).max(1e-9);
            bounds_penalty = OUT_OF_BOUNDS_WEIGHT * (1.0 + overflow / scale);
        }
    }

    CandidateSlot {
        bbox,
        padded,
        tag: meta.0,
        base_cost: meta.1 + obs_penalty + bounds_penalty,
        hits_obstacle,
    }
}

fn build_potential_neighbors(cands: &[Vec<CandidateSlot>]) -> Vec<Vec<usize>> {
    let reach_items: Vec<ObsItem> = cands
        .iter()
        .enumerate()
        .map(|(i, list)| {
            let mut x0 = f64::INFINITY;
            let mut y0 = f64::INFINITY;
            let mut x1 = f64::NEG_INFINITY;
            let mut y1 = f64::NEG_INFINITY;
            for c in list {
                x0 = x0.min(c.padded[0]);
                y0 = y0.min(c.padded[1]);
                x1 = x1.max(c.padded[2]);
                y1 = y1.max(c.padded[3]);
            }
            GeomWithData::new(Rectangle::from_corners([x0, y0], [x1, y1]), i)
        })
        .collect();
    let tree = RTree::bulk_load(reach_items);
    let mut neighbors = vec![Vec::new(); cands.len()];
    for (i, list) in cands.iter().enumerate() {
        let mut x0 = f64::INFINITY;
        let mut y0 = f64::INFINITY;
        let mut x1 = f64::NEG_INFINITY;
        let mut y1 = f64::NEG_INFINITY;
        for c in list {
            x0 = x0.min(c.padded[0]);
            y0 = y0.min(c.padded[1]);
            x1 = x1.max(c.padded[2]);
            y1 = y1.max(c.padded[3]);
        }
        let env = AABB::from_corners([x0, y0], [x1, y1]);
        for hit in tree.locate_in_envelope_intersecting(env) {
            if hit.data != i {
                neighbors[i].push(hit.data);
            }
        }
        neighbors[i].sort_unstable();
    }
    neighbors
}

#[inline]
pub(super) fn boxes_intersect_inclusive(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] <= b[2] && a[2] >= b[0] && a[1] <= b[3] && a[3] >= b[1]
}

#[inline]
pub(super) fn boxes_overlap_strict(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] < b[2] && a[2] > b[0] && a[1] < b[3] && a[3] > b[1]
}

#[inline]
fn box_overlap_area(a: [f64; 4], b: [f64; 4]) -> f64 {
    let ox = (a[2].min(b[2]) - a[0].max(b[0])).max(0.0);
    let oy = (a[3].min(b[3]) - a[1].max(b[1])).max(0.0);
    ox * oy
}

#[inline]
fn pair_overlap_penalty(a: &CandidateSlot, b: &CandidateSlot) -> f64 {
    if !boxes_overlap_strict(a.padded, b.padded) {
        return 0.0;
    }
    let ov = box_overlap_area(a.padded, b.padded);
    let area_a = ((a.padded[2] - a.padded[0]) * (a.padded[3] - a.padded[1])).max(1e-9);
    let area_b = ((b.padded[2] - b.padded[0]) * (b.padded[3] - b.padded[1])).max(1e-9);
    LABEL_OVERLAP_WEIGHT * (1.0 + ov / area_a.min(area_b))
}

fn greedy_initialize(
    labels: &[LabelInput],
    cands: &[Vec<CandidateSlot>],
    neighbors: &[Vec<usize>],
) -> Vec<usize> {
    let n = labels.len();
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| {
        labels[b]
            .priority
            .total_cmp(&labels[a].priority)
            .then_with(|| labels[a].id.cmp(&labels[b].id))
            .then_with(|| a.cmp(&b))
    });
    let mut placed = vec![false; n];
    let mut choice = vec![0usize; n];
    for i in order {
        let mut best_k = 0usize;
        let mut best_cost = f64::INFINITY;
        for (k, cand) in cands[i].iter().enumerate() {
            let mut cost = cand.base_cost;
            for &j in &neighbors[i] {
                if placed[j] {
                    cost += pair_overlap_penalty(cand, &cands[j][choice[j]]);
                }
            }
            if cost.total_cmp(&best_cost).is_lt() {
                best_cost = cost;
                best_k = k;
            }
        }
        choice[i] = best_k;
        placed[i] = true;
    }
    choice
}

fn label_local_energy(
    i: usize,
    cand_idx: usize,
    choice: &[usize],
    cands: &[Vec<CandidateSlot>],
    neighbors: &[Vec<usize>],
) -> f64 {
    let cand = &cands[i][cand_idx];
    let mut energy = cand.base_cost;
    for &j in &neighbors[i] {
        energy += pair_overlap_penalty(cand, &cands[j][choice[j]]);
    }
    energy
}

fn label_has_conflict(
    i: usize,
    choice: &[usize],
    cands: &[Vec<CandidateSlot>],
    neighbors: &[Vec<usize>],
) -> bool {
    let cur = &cands[i][choice[i]];
    if cur.hits_obstacle {
        return true;
    }
    neighbors[i]
        .iter()
        .any(|&j| boxes_overlap_strict(cur.padded, cands[j][choice[j]].padded))
}

fn run_simulated_annealing(
    cands: &[Vec<CandidateSlot>],
    neighbors: &[Vec<usize>],
    choice: &mut [usize],
    seed: u64,
    max_iterations: usize,
) -> usize {
    let n = choice.len();
    if n <= 1 || max_iterations == 0 {
        return 0;
    }
    let mut rng = SplitMix64::new(seed);
    let t_start = 80.0_f64;
    let t_end = 0.05_f64;
    let mut conflicts: Vec<usize> = (0..n)
        .filter(|&i| label_has_conflict(i, choice, cands, neighbors))
        .collect();
    if conflicts.is_empty() {
        return 0;
    }

    let mut iterations = 0usize;
    let mut idle_steps = 0usize;
    let max_idle = (n * 8).clamp(64, 600);

    for step in 0..max_iterations {
        iterations = step + 1;
        let progress = (step as f64) / (max_iterations.max(1) as f64);
        let temp = t_start * (t_end / t_start).powf(progress);

        // Conflict-biased sampling (75% focus on currently colliding labels).
        let idx = if !conflicts.is_empty() && rng.next_u64() % 4 != 0 {
            conflicts[rng.next_usize(conflicts.len())]
        } else {
            rng.next_usize(n)
        };
        let k_count = cands[idx].len();
        if k_count <= 1 {
            continue;
        }
        let old_k = choice[idx];
        let mut new_k = rng.next_usize(k_count - 1);
        if new_k >= old_k {
            new_k += 1;
        }
        let old_e = label_local_energy(idx, old_k, choice, cands, neighbors);
        let new_e = label_local_energy(idx, new_k, choice, cands, neighbors);
        let delta_e = new_e - old_e;

        let accept = delta_e <= 0.0 || rng.next_f64() < (-delta_e / temp).exp();
        if accept {
            choice[idx] = new_k;
            idle_steps = 0;
            if step % 16 == 15 {
                conflicts = (0..n)
                    .filter(|&i| label_has_conflict(i, choice, cands, neighbors))
                    .collect();
                if conflicts.is_empty() {
                    break;
                }
            }
        } else {
            idle_steps += 1;
            if idle_steps >= max_idle {
                conflicts = (0..n)
                    .filter(|&i| label_has_conflict(i, choice, cands, neighbors))
                    .collect();
                if conflicts.is_empty() {
                    break;
                }
                idle_steps = 0;
            }
        }
    }

    // Deterministic zero-temperature polish pass (<= 2 sweeps) to remove late uphill noise.
    for _ in 0..2 {
        let mut improved = false;
        for i in 0..n {
            let mut best_k = choice[i];
            let mut best_e = label_local_energy(i, best_k, choice, cands, neighbors);
            for k in 0..cands[i].len() {
                if k == best_k {
                    continue;
                }
                let e = label_local_energy(i, k, choice, cands, neighbors);
                if e + 1e-9 < best_e {
                    best_e = e;
                    best_k = k;
                }
            }
            if best_k != choice[i] {
                choice[i] = best_k;
                improved = true;
            }
        }
        if !improved {
            break;
        }
    }
    iterations
}

fn nearest_point_on_box(anchor: [f64; 2], bbox: [f64; 4]) -> [f64; 2] {
    [
        anchor[0].clamp(bbox[0], bbox[2]),
        anchor[1].clamp(bbox[1], bbox[3]),
    ]
}

pub(super) fn solve_interior_layout(
    labels: &[LabelInput],
    obstacles: &[[f64; 4]],
    opts: &LayoutOptions,
    margin: f64,
) -> Result<LayoutResult, CadError> {
    let obs_tree = build_obstacle_rtree(obstacles);
    let seg_tree = build_segment_rtree(&opts.obstacle_segments);
    let med_span = median_positive(labels.iter().map(|l| l.width.max(l.height)));
    let densities = compute_local_anchor_densities(labels, med_span * 2.5);

    let eval_ctx = InteriorEvalCtx {
        margin,
        obs_tree: &obs_tree,
        seg_tree: &seg_tree,
        bounds: opts.bounds,
    };
    let cands: Vec<Vec<CandidateSlot>> = labels
        .iter()
        .enumerate()
        .map(|(i, lbl)| generate_candidates_for_label(lbl, densities[i], &eval_ctx))
        .collect();
    let neighbors = build_potential_neighbors(&cands);
    let mut choice = greedy_initialize(labels, &cands, &neighbors);
    let iterations = run_simulated_annealing(
        &cands,
        &neighbors,
        &mut choice,
        opts.seed,
        opts.max_iterations,
    );

    let mut placements = Vec::with_capacity(labels.len());
    for (i, lbl) in labels.iter().enumerate() {
        let slot = &cands[i][choice[i]];
        let bbox = slot.bbox;
        let attach = nearest_point_on_box(lbl.anchor, bbox);
        let dist = (attach[0] - lbl.anchor[0]).hypot(attach[1] - lbl.anchor[1]);
        let thresh = opts
            .leader_threshold
            .unwrap_or_else(|| (margin * 2.0).max(lbl.width.min(lbl.height) * 0.5));
        let leader = if dist > thresh {
            Some(vec![lbl.anchor, attach])
        } else {
            None
        };
        placements.push(LabelPlacement {
            id: lbl.id.clone(),
            anchor: lbl.anchor,
            pos: [bbox[0], bbox[1]],
            center: [0.5 * (bbox[0] + bbox[2]), 0.5 * (bbox[1] + bbox[3])],
            bbox,
            side: slot.tag.to_owned(),
            overlaps_label: false,
            overlaps_obstacle: false,
            leader,
        });
    }

    Ok(evaluate_final_overlaps_with_segments(
        placements,
        obstacles,
        &seg_tree,
        LayoutMode::Interior,
        opts.seed,
        iterations,
    ))
}

