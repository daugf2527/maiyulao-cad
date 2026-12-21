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
    let span = if is_horizontal { [bx0, bx1] } else { [by0, by1] };
    let centers = pack_1d_isotonic(&targets, &sizes, margin, span);

    let (ch_start, ch_end, label_edge) = match side {
        FrameSide::Top => (
            by1 + inner_pad,
            by1 + inner_pad + channel_depth,
            by1 + inner_pad + channel_depth + inner_pad,
        ),
        FrameSide::Bottom => (
            by0 - inner_pad,
            by0 - inner_pad - channel_depth,
            by0 - inner_pad - channel_depth - inner_pad,
        ),
        FrameSide::Right => (
            bx1 + inner_pad,
            bx1 + inner_pad + channel_depth,
            bx1 + inner_pad + channel_depth + inner_pad,
        ),
        FrameSide::Left => (
            bx0 - inner_pad,
            bx0 - inner_pad - channel_depth,
            bx0 - inner_pad - channel_depth - inner_pad,
        ),
    };
    let elbows = assign_staircase_elbows(&targets, &centers, ch_start, ch_end);

    for (pos_idx, &orig_idx) in group.iter().enumerate() {
        let lbl = &labels[orig_idx];
        let c = centers[pos_idx];
        let elbow = elbows[pos_idx];
        let (x0, y0, leader) = match side {
            FrameSide::Top => {
                let x0 = c - 0.5 * lbl.width;
                let y0 = label_edge;
                let pts = build_ortho_leader(lbl.anchor, [lbl.anchor[0], elbow], [c, elbow], [c, y0]);
                (x0, y0, pts)
            }
            FrameSide::Bottom => {
                let x0 = c - 0.5 * lbl.width;
                let y0 = label_edge - lbl.height;
                let pts = build_ortho_leader(
                    lbl.anchor,
                    [lbl.anchor[0], elbow],
                    [c, elbow],
                    [c, label_edge],
                );
                (x0, y0, pts)
            }
            FrameSide::Right => {
                let x0 = label_edge;
                let y0 = c - 0.5 * lbl.height;
                let pts = build_ortho_leader(lbl.anchor, [elbow, lbl.anchor[1]], [elbow, c], [x0, c]);
                (x0, y0, pts)
            }
            FrameSide::Left => {
                let x0 = label_edge - lbl.width;
                let y0 = c - 0.5 * lbl.height;
                let pts = build_ortho_leader(
                    lbl.anchor,
                    [elbow, lbl.anchor[1]],
                    [elbow, c],
                    [label_edge, c],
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

