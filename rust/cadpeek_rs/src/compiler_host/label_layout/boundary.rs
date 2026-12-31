//! Mode 1: Boundary Labeling (Bekos 1D monotonic sort + PAVA + zero-crossing staircase routing).

use super::{
    evaluate_final_overlaps, median_positive, FrameSide, LabelInput, LabelPlacement,
    LayoutMode, LayoutOptions, LayoutResult, PreferredSide,
};
use crate::CadError;

// ============================================================================
// Mode 1: Boundary Labeling (Bekos 1D Monotonic Sort + PAVA + Staircase Routing)
// ============================================================================

fn derive_frame_bounds(
    labels: &[LabelInput],
    obstacles: &[[f64; 4]],
    explicit: Option<[f64; 4]>,
) -> [f64; 4] {
    if let Some(b) = explicit {
        return b;
    }
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for l in labels {
        min_x = min_x.min(l.anchor[0]);
        min_y = min_y.min(l.anchor[1]);
        max_x = max_x.max(l.anchor[0]);
        max_y = max_y.max(l.anchor[1]);
    }
    for o in obstacles {
        min_x = min_x.min(o[0]);
        min_y = min_y.min(o[1]);
        max_x = max_x.max(o[2]);
        max_y = max_y.max(o[3]);
    }
    let med_w = median_positive(labels.iter().map(|l| l.width));
    let med_h = median_positive(labels.iter().map(|l| l.height));
    let pad_x = med_w.max((max_x - min_x) * 0.08).max(1.0);
    let pad_y = med_h.max((max_y - min_y) * 0.08).max(1.0);
    [min_x - pad_x, min_y - pad_y, max_x + pad_x, max_y + pad_y]
}

fn choose_boundary_side(label: &LabelInput, bounds: [f64; 4]) -> FrameSide {
    match label.preferred_side {
        PreferredSide::Top => return FrameSide::Top,
        PreferredSide::Right => return FrameSide::Right,
        PreferredSide::Bottom => return FrameSide::Bottom,
        PreferredSide::Left => return FrameSide::Left,
        PreferredSide::Auto => {}
    }
    let [bx0, by0, bx1, by1] = bounds;
    let [ax, ay] = label.anchor;
    let candidates = [
        (FrameSide::Top, (by1 - ay).abs()),
        (FrameSide::Right, (bx1 - ax).abs()),
        (FrameSide::Bottom, (ay - by0).abs()),
        (FrameSide::Left, (ax - bx0).abs()),
    ];
    let mut best = candidates[0];
    for c in &candidates[1..] {
        if c.1.total_cmp(&best.1).is_lt() {
            best = *c;
        }
    }
    best.0
}

/// Globally optimal 1D minimum-squared-displacement packing with non-overlapping gap
/// solved in O(k) via Pool-Adjacent-Violators (isotonic regression).
fn pack_1d_isotonic(targets: &[f64], sizes: &[f64], gap: f64, span: [f64; 2]) -> Vec<f64> {
    let k = targets.len();
    if k == 0 {
        return Vec::new();
    }
    let mut offsets = vec![0.0_f64; k];
    for i in 1..k {
        offsets[i] = offsets[i - 1] + 0.5 * (sizes[i - 1] + sizes[i]) + gap;
    }
    // Transform `u_i = c_i - offsets[i]`, constraint becomes `u_0 <= u_1 <= ... <= u_{k-1}`.
    let mut blocks: Vec<(f64, usize)> = Vec::with_capacity(k);
    for i in 0..k {
        let z = targets[i] - offsets[i];
        blocks.push((z, 1));
        while blocks.len() >= 2 {
            let n = blocks.len();
            let prev = blocks[n - 2];
            let curr = blocks[n - 1];
            if prev.0 > curr.0 {
                let total_cnt = prev.1 + curr.1;
                let avg = (prev.0 * (prev.1 as f64) + curr.0 * (curr.1 as f64)) / (total_cnt as f64);
                blocks.pop();
                if let Some(last) = blocks.last_mut() {
                    *last = (avg, total_cnt);
                }
            } else {
                break;
            }
        }
    }
    let lo_u = span[0] + 0.5 * sizes[0];
    let hi_u = span[1] - 0.5 * sizes[k - 1] - offsets[k - 1];
    let clamp_to_span = lo_u <= hi_u;

    let mut centers = Vec::with_capacity(k);
    let mut idx = 0usize;
    for (val, cnt) in blocks {
        let u = if clamp_to_span {
            val.clamp(lo_u, hi_u)
        } else {
            val
        };
        for _ in 0..cnt {
            centers.push(u + offsets[idx]);
            idx += 1;
        }
    }
    centers
}

/// Assign non-crossing channel depths in `[ch_start, ch_end]` for sorted items on one side.
/// For items bending right (`center > anchor`), elbows decrease monotonically left-to-right;
/// for items bending left (`center < anchor`), elbows increase monotonically left-to-right.
fn assign_staircase_elbows(
    anchors: &[f64],
    centers: &[f64],
    ch_start: f64,
    ch_end: f64,
) -> Vec<f64> {
    let k = anchors.len();
    let mut elbows = vec![0.5 * (ch_start + ch_end); k];
    let mut i = 0usize;
    while i < k {
        let dir = (centers[i] - anchors[i]).signum();
        if dir == 0.0 || (centers[i] - anchors[i]).abs() <= 1e-9 {
            elbows[i] = 0.5 * (ch_start + ch_end);
            i += 1;
            continue;
        }
        let start = i;
        while i < k
            && (centers[i] - anchors[i]).abs() > 1e-9
            && (centers[i] - anchors[i]).signum() == dir
        {
            i += 1;
        }
        let run = i - start;
        for (rank, slot) in elbows[start..i].iter_mut().enumerate() {
            let frac = if dir > 0.0 {
                // Bending toward +axis: leftmost bends farthest out (closest to label line).
                (run - rank) as f64 / ((run + 1) as f64)
            } else {
                // Bending toward -axis: rightmost bends farthest out (closest to label line).
                (rank + 1) as f64 / ((run + 1) as f64)
            };
            *slot = ch_start + (ch_end - ch_start) * frac;
        }
    }
    elbows
}

struct BoundarySideCtx<'a> {
    labels: &'a [LabelInput],
    bounds: [f64; 4],
    obstacles: &'a [[f64; 4]],
    margin: f64,
    inner_pad: f64,
    channel_depth: f64,
}

pub(super) fn solve_boundary_layout(
    labels: &[LabelInput],
    obstacles: &[[f64; 4]],
    opts: &LayoutOptions,
    margin: f64,
) -> Result<LayoutResult, CadError> {
    let bounds = derive_frame_bounds(labels, obstacles, opts.bounds);
    let mut side_groups: [Vec<usize>; 4] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    for (idx, lbl) in labels.iter().enumerate() {
        let side = choose_boundary_side(lbl, bounds);
        side_groups[side as usize].push(idx);
    }

    let mut placements: Vec<Option<LabelPlacement>> = vec![None; labels.len()];
    let sides = [
        FrameSide::Top,
        FrameSide::Right,
        FrameSide::Bottom,
        FrameSide::Left,
    ];
    let med_h = median_positive(labels.iter().map(|l| l.height));
    let ctx = BoundarySideCtx {
        labels,
        bounds,
        obstacles,
        margin,
        inner_pad: margin.max(med_h * 0.25),
        channel_depth: (margin * 3.0).max(med_h * 1.2),
    };

    for side in sides {
        let group = &mut side_groups[side as usize];
        if group.is_empty() {
            continue;
        }
        sort_boundary_group(group, labels, side);
        place_boundary_side(side, group, &ctx, &mut placements);
    }

    let final_placements: Vec<LabelPlacement> = placements.into_iter().flatten().collect();
    let finalized = evaluate_final_overlaps(
        final_placements,
        obstacles,
        LayoutMode::Boundary,
        opts.seed,
        1,
    );
    Ok(finalized)
}

fn sort_boundary_group(group: &mut [usize], labels: &[LabelInput], side: FrameSide) {
    group.sort_by(|&a, &b| {
        let la = &labels[a];
        let lb = &labels[b];
        let primary = match side {
            FrameSide::Top | FrameSide::Bottom => la.anchor[0].total_cmp(&lb.anchor[0]),
            FrameSide::Left | FrameSide::Right => la.anchor[1].total_cmp(&lb.anchor[1]),
        };
        if primary.is_ne() {
            return primary;
        }
        let secondary = match side {
            FrameSide::Top => lb.anchor[1].total_cmp(&la.anchor[1]),
            FrameSide::Bottom => la.anchor[1].total_cmp(&lb.anchor[1]),
            FrameSide::Right => lb.anchor[0].total_cmp(&la.anchor[0]),
            FrameSide::Left => la.anchor[0].total_cmp(&lb.anchor[0]),
        };
        secondary.then_with(|| a.cmp(&b))
    });
}

fn place_boundary_side(
    side: FrameSide,
    group: &[usize],
    ctx: &BoundarySideCtx<'_>,
    out: &mut [Option<LabelPlacement>],
) {
    let labels = ctx.labels;
    let margin = ctx.margin;
    let inner_pad = ctx.inner_pad;
    let channel_depth = ctx.channel_depth;
    let [bx0, by0, bx1, by1] = ctx.bounds;
    let is_horizontal = matches!(side, FrameSide::Top | FrameSide::Bottom);

    let targets: Vec<f64> = group
        .iter()
        .map(|&i| if is_horizontal { labels[i].anchor[0] } else { labels[i].anchor[1] })
        .collect();
    let sizes: Vec<f64> = group
        .iter()
        .map(|&i| if is_horizontal { labels[i].width } else { labels[i].height })
        .collect();
    let depths: Vec<f64> = group
        .iter()
        .map(|&i| if is_horizontal { labels[i].height } else { labels[i].width })
        .collect();
    let span = if is_horizontal { [bx0, bx1] } else { [by0, by1] };
    let avail = (span[1] - span[0]).max(1.0);
    let req = sizes.iter().sum::<f64>() + margin * (group.len().saturating_sub(1) as f64);
    let num_tiers = if group.len() >= 4 && req > avail {
        ((req / avail).ceil() as usize).clamp(1, 3)
    } else {
        1
    };

    let tier_depth = depths.iter().copied().fold(0.0_f64, f64::max).max(margin);
    let mut tier_centers = vec![0.0_f64; group.len()];
    let mut tier_of = vec![0usize; group.len()];
    for t in 0..num_tiers {
        let idxs: Vec<usize> = (0..group.len()).filter(|p| p % num_tiers == t).collect();
        let sub_targets: Vec<f64> = idxs.iter().map(|&p| targets[p]).collect();
        let sub_sizes: Vec<f64> = idxs.iter().map(|&p| sizes[p]).collect();
        let sub_gap = margin * (num_tiers as f64);
        let sub_centers = pack_1d_isotonic(&sub_targets, &sub_sizes, sub_gap, span);
        for (slot, &p) in idxs.iter().enumerate() {
            tier_centers[p] = sub_centers[slot];
            tier_of[p] = t;
        }
    }

    let (ch_start, ch_end, base_label_edge, out_sign) = match side {
        FrameSide::Top => (
            by1 + inner_pad,
            by1 + inner_pad + channel_depth,
            by1 + inner_pad + channel_depth + inner_pad,
            1.0,
        ),
        FrameSide::Bottom => (
            by0 - inner_pad,
            by0 - inner_pad - channel_depth,
            by0 - inner_pad - channel_depth - inner_pad,
            -1.0,
        ),
        FrameSide::Right => (
            bx1 + inner_pad,
            bx1 + inner_pad + channel_depth,
            bx1 + inner_pad + channel_depth + inner_pad,
            1.0,
        ),
        FrameSide::Left => (
            bx0 - inner_pad,
            bx0 - inner_pad - channel_depth,
            bx0 - inner_pad - channel_depth - inner_pad,
            -1.0,
        ),
    };
    let elbows = assign_staircase_elbows(&targets, &tier_centers, ch_start, ch_end);

    for (pos_idx, &orig_idx) in group.iter().enumerate() {
        let lbl = &labels[orig_idx];
        let c = tier_centers[pos_idx];
        let elbow = elbows[pos_idx];
        let tier_offset = (tier_of[pos_idx] as f64) * (tier_depth + inner_pad) * out_sign;
        let label_edge = base_label_edge + tier_offset;
        let prev_x = pos_idx.checked_sub(1).map(|p| targets[p]);
        let next_x = (pos_idx + 1 < group.len()).then(|| targets[pos_idx + 1]);
        let corridor = (prev_x, next_x);
        let (x0, y0, leader) = match side {
            FrameSide::Top => {
                let x0 = c - 0.5 * lbl.width;
                let y0 = label_edge;
                let pts = build_boundary_leader(
                    lbl.anchor,
                    [lbl.anchor[0], elbow],
                    [c, elbow],
                    [c, y0],
                    (ctx.obstacles, corridor, true),
                );
                (x0, y0, pts)
            }
            FrameSide::Bottom => {
                let x0 = c - 0.5 * lbl.width;
                let y0 = label_edge - lbl.height;
                let pts = build_boundary_leader(
                    lbl.anchor,
                    [lbl.anchor[0], elbow],
                    [c, elbow],
                    [c, label_edge],
                    (ctx.obstacles, corridor, true),
                );
                (x0, y0, pts)
            }
            FrameSide::Right => {
                let x0 = label_edge;
                let y0 = c - 0.5 * lbl.height;
                let pts = build_boundary_leader(
                    lbl.anchor,
                    [elbow, lbl.anchor[1]],
                    [elbow, c],
                    [x0, c],
                    (ctx.obstacles, corridor, false),
                );
                (x0, y0, pts)
            }
            FrameSide::Left => {
                let x0 = label_edge - lbl.width;
                let y0 = c - 0.5 * lbl.height;
                let pts = build_boundary_leader(
                    lbl.anchor,
                    [elbow, lbl.anchor[1]],
                    [elbow, c],
                    [label_edge, c],
                    (ctx.obstacles, corridor, false),
                );
                (x0, y0, pts)
            }
        };
        let bbox = [x0, y0, x0 + lbl.width, y0 + lbl.height];
        out[orig_idx] = Some(LabelPlacement {
            id: lbl.id.clone(),
            anchor: lbl.anchor,
            pos: [x0, y0],
            center: [x0 + 0.5 * lbl.width, y0 + 0.5 * lbl.height],
            bbox,
            side: side.as_str().to_owned(),
            overlaps_label: false,
            overlaps_obstacle: false,
            leader: Some(leader),
        });
    }
}

fn seg_intersects_aabb(a: [f64; 2], b: [f64; 2], box4: [f64; 4]) -> bool {
    let [x0, y0, x1, y1] = box4;
    let (mut tmin, mut tmax) = (0.0_f64, 1.0_f64);
    for (p, q, lo, hi) in [(a[0], b[0], x0, x1), (a[1], b[1], y0, y1)] {
        let d = q - p;
        if d.abs() <= 1e-12 {
            if p < lo || p > hi {
                return false;
            }
        } else {
            let mut t1 = (lo - p) / d;
            let mut t2 = (hi - p) / d;
            if t1 > t2 {
                std::mem::swap(&mut t1, &mut t2);
            }
            tmin = tmin.max(t1);
            tmax = tmax.min(t2);
            if tmin > tmax {
                return false;
            }
        }
    }
    tmax > tmin + 1e-9
}

fn path_hits_any_obstacle(pts: &[[f64; 2]], anchor: [f64; 2], obstacles: &[[f64; 4]]) -> bool {
    for w in pts.windows(2) {
        for &obs in obstacles {
            let contains_anchor = anchor[0] >= obs[0] - 1e-9
                && anchor[0] <= obs[2] + 1e-9
                && anchor[1] >= obs[1] - 1e-9
                && anchor[1] <= obs[3] + 1e-9;
            if !contains_anchor && seg_intersects_aabb(w[0], w[1], obs) {
                return true;
            }
        }
    }
    false
}

fn build_boundary_leader(
    p0: [f64; 2],
    p1: [f64; 2],
    p2: [f64; 2],
    p3: [f64; 2],
    avoid: (&[[f64; 4]], (Option<f64>, Option<f64>), bool),
) -> Vec<[f64; 2]> {
    let (obstacles, (prev_s, next_s), is_horiz) = avoid;
    let ortho = build_ortho_leader(p0, p1, p2, p3);
    // Try a clean 45-degree octilinear chamfer at the channel bend when obstacle-free.
    let dx = p2[0] - p1[0];
    let dy = p2[1] - p1[1];
    let diag_len = if is_horiz {
        dx.abs().min((p1[1] - p0[1]).abs() * 0.5)
    } else {
        dy.abs().min((p1[0] - p0[0]).abs() * 0.5)
    };
    if diag_len > 1e-3 && !obstacles.is_empty() {
        let chamfer = if is_horiz {
            let y_dir = (p1[1] - p0[1]).signum();
            let x_dir = dx.signum();
            build_ortho_leader(p0, [p1[0], p1[1] - y_dir * diag_len], [p1[0] + x_dir * diag_len, p1[1]], p3)
        } else {
            let x_dir = (p1[0] - p0[0]).signum();
            let y_dir = dy.signum();
            build_ortho_leader(p0, [p1[0] - x_dir * diag_len, p1[1]], [p1[0], p1[1] + y_dir * diag_len], p3)
        };
        if !path_hits_any_obstacle(&chamfer, p0, obstacles) {
            return chamfer;
        }
    }
    if !path_hits_any_obstacle(&ortho, p0, obstacles) {
        return ortho;
    }
    // Stem intersects an interior obstacle: try skirting within adjacent sibling corridor.
    let blockers: Vec<[f64; 4]> = obstacles
        .iter()
        .copied()
        .filter(|&o| {
            let contains = p0[0] >= o[0] - 1e-9 && p0[0] <= o[2] + 1e-9 && p0[1] >= o[1] - 1e-9 && p0[1] <= o[3] + 1e-9;
            !contains && seg_intersects_aabb(p0, p1, o)
        })
        .collect();
    if let Some(first) = blockers.first() {
        let pad = 0.5;
        let candidates = if is_horiz {
            [first[0] - pad, first[2] + pad]
        } else {
            [first[1] - pad, first[3] + pad]
        };
        for cand in candidates {
            let in_lo = prev_s.is_none_or(|lo| cand > lo + 1e-6);
            let in_hi = next_s.is_none_or(|hi| cand < hi - 1e-6);
            if !in_lo || !in_hi {
                continue;
            }
            let detour = if is_horiz {
                vec![p0, [cand, p0[1]], [cand, p1[1]], p2, p3]
            } else {
                vec![p0, [p0[0], cand], [p1[0], cand], p2, p3]
            };
            if !path_hits_any_obstacle(&detour, p0, obstacles) {
                return detour;
            }
        }
    }
    ortho
}

fn build_ortho_leader(p0: [f64; 2], p1: [f64; 2], p2: [f64; 2], p3: [f64; 2]) -> Vec<[f64; 2]> {
    let raw = [p0, p1, p2, p3];
    let mut pts: Vec<[f64; 2]> = Vec::with_capacity(4);
    for p in raw {
        if let Some(last) = pts.last() {
            if (p[0] - last[0]).hypot(p[1] - last[1]) <= 1e-9 {
                continue;
            }
        }
        pts.push(p);
    }
    // Collapse collinear middle vertex on straight leaders.
    if pts.len() == 3 {
        let [a, b, c] = [pts[0], pts[1], pts[2]];
        let cross = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        if cross.abs() <= 1e-9 {
            return vec![a, c];
        }
    }
    pts
}

#[cfg(test)]
mod boundary_upgrade_tests {
    use super::*;

    #[test]
    fn dense_boundary_side_stacks_into_multiple_conflict_free_tiers() {
        let labels: Vec<LabelInput> = (0..24)
            .map(|i| LabelInput {
                id: format!("L{i}"),
                anchor: [10.0 + (i as f64) * 3.0, 45.0],
                width: 14.0,
                height: 4.0,
                priority: 1.0,
                preferred_side: PreferredSide::Top,
            })
            .collect();
        let opts = LayoutOptions {
            mode: LayoutMode::Boundary,
            bounds: Some([0.0, 0.0, 100.0, 50.0]),
            margin: Some(1.0),
            ..LayoutOptions::default()
        };
        let res = solve_boundary_layout(&labels, &[], &opts, 1.0).expect("multi-tier layout");
        assert_eq!(res.remaining_label_overlaps, 0, "overlaps: {:?}", res.remaining_label_overlaps);
        let mut distinct_ys: Vec<f64> = res.placements.iter().map(|p| p.pos[1]).collect();
        distinct_ys.sort_by(f64::total_cmp);
        distinct_ys.dedup_by(|a, b| (*a - *b).abs() < 1e-3);
        assert!(distinct_ys.len() >= 2, "expected multi-tier stacking, ys={distinct_ys:?}");
    }

    #[test]
    fn obstacle_between_anchor_and_channel_triggers_detour_leader() {
        let labels = vec![LabelInput {
            id: "A".into(),
            anchor: [50.0, 10.0],
            width: 10.0,
            height: 4.0,
            priority: 1.0,
            preferred_side: PreferredSide::Top,
        }];
        let obstacles = [[46.0, 20.0, 54.0, 30.0]];
        let opts = LayoutOptions {
            mode: LayoutMode::Boundary,
            bounds: Some([0.0, 0.0, 100.0, 50.0]),
            margin: Some(1.0),
            ..LayoutOptions::default()
        };
        let res = solve_boundary_layout(&labels, &obstacles, &opts, 1.0).expect("detour layout");
        let leader = res.placements[0].leader.as_ref().expect("leader");
        assert!(!path_hits_any_obstacle(leader, [50.0, 10.0], &obstacles), "leader={leader:?}");
    }
}

