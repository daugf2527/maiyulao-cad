//! Two-stage pure-Rust 2D non-overlapping label layout engine for `compiler_host`.
//!
//! - **Boundary mode** (Bekos Boundary Labeling / 1D staircase leader routing):
//!   assigns anchors to nearest (or preferred) frame border, sorts monotonically along
//!   each side, solves globally optimal minimum-displacement 1D non-overlapping intervals
//!   via Pool-Adjacent-Violators (PAVA), and routes orthogonal staircase leaders in an
//!   exterior routing channel with mathematically zero leader crossings.
//! - **Interior mode** (QGIS PAL / Christensen-Marks-Shieber):
//!   generates Imhof-ordered concentric candidate boxes, indexes obstacles & potential
//!   label neighbors via `rstar::RTree`, initializes greedily by descending priority, and
//!   escapes dense clusters via deterministic fixed-seed (`SplitMix64`) simulated annealing.

mod boundary;
mod interior;

use boundary::solve_boundary_layout;
use interior::{
    boxes_intersect_inclusive, boxes_overlap_strict, build_obstacle_rtree, solve_interior_layout,
    ObsItem,
};
use crate::CadError;
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use serde_json::{json, Value};

const DEFAULT_SEED: u64 = 0x0000_0000_0CAD_2026;
const DEFAULT_MAX_ITERATIONS: usize = 2_000;
const HARD_MAX_ITERATIONS: usize = 10_000;
const MAX_LABELS: usize = 5_000;
const MAX_OBSTACLES: usize = 50_000;

pub(super) const LABEL_OVERLAP_WEIGHT: f64 = 120.0;
pub(super) const OBSTACLE_OVERLAP_WEIGHT: f64 = 90.0;
pub(super) const OUT_OF_BOUNDS_WEIGHT: f64 = 80.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutMode {
    Interior,
    Boundary,
}

impl LayoutMode {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Interior => "interior",
            Self::Boundary => "boundary",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreferredSide {
    Auto,
    Top,
    Bottom,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FrameSide {
    Top,
    Right,
    Bottom,
    Left,
}

impl FrameSide {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Top => "top",
            Self::Right => "right",
            Self::Bottom => "bottom",
            Self::Left => "left",
        }
    }
}

#[derive(Debug, Clone)]
pub struct LabelInput {
    pub id: String,
    pub anchor: [f64; 2],
    pub width: f64,
    pub height: f64,
    pub priority: f64,
    pub preferred_side: PreferredSide,
}

#[derive(Debug, Clone)]
pub struct LayoutOptions {
    pub mode: LayoutMode,
    pub bounds: Option<[f64; 4]>,
    pub margin: Option<f64>,
    pub seed: u64,
    pub max_iterations: usize,
    pub leader_threshold: Option<f64>,
    pub obstacle_segments: Vec<[f64; 4]>,
}

impl Default for LayoutOptions {
    fn default() -> Self {
        Self {
            mode: LayoutMode::Interior,
            bounds: None,
            margin: None,
            seed: DEFAULT_SEED,
            max_iterations: DEFAULT_MAX_ITERATIONS,
            leader_threshold: None,
            obstacle_segments: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct LabelPlacement {
    pub id: String,
    pub anchor: [f64; 2],
    pub pos: [f64; 2],
    pub center: [f64; 2],
    pub bbox: [f64; 4],
    pub side: String,
    pub overlaps_label: bool,
    pub overlaps_obstacle: bool,
    pub leader: Option<Vec<[f64; 2]>>,
}

#[derive(Debug, Clone)]
pub struct LayoutResult {
    pub mode: LayoutMode,
    pub seed: u64,
    pub placements: Vec<LabelPlacement>,
    pub total: usize,
    pub placed_conflict_free: usize,
    pub remaining_overlaps: usize,
    pub remaining_label_overlaps: usize,
    pub remaining_obstacle_overlaps: usize,
    pub iterations: usize,
}

/// Deterministic 64-bit PRNG (SplitMix64) guaranteeing bit-identical runs across platforms.
#[derive(Debug, Clone)]
pub(super) struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    pub(super) fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    pub(super) fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub(super) fn next_usize(&mut self, upper: usize) -> usize {
        if upper <= 1 {
            return 0;
        }
        (self.next_u64() as usize) % upper
    }

    pub(super) fn next_f64(&mut self) -> f64 {
        // 53-bit uniform double in [0, 1).
        ((self.next_u64() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
    }
}

/// Entry point for `__cad_native.layoutLabels(labels, obstacles?, opts?)`.
pub(super) fn eval_layout_labels(args: &[Value]) -> Result<Value, CadError> {
    let labels_val = args.first().ok_or_else(|| {
        CadError::invalid_args("layoutLabels(labels, obstacles?, opts?) requires a labels array")
    })?;
    let labels = parse_labels(labels_val)?;
    let obstacles = match args.get(1) {
        Some(v) if !v.is_null() => parse_obstacles(v)?,
        _ => Vec::new(),
    };
    let opts = parse_options(args.get(2).and_then(Value::as_object))?;
    let res = solve_label_layout(&labels, &obstacles, &opts)?;
    Ok(layout_result_to_json(&res))
}

/// Pure-Rust deterministic 2D label layout solver.
pub fn solve_label_layout(
    labels: &[LabelInput],
    obstacles: &[[f64; 4]],
    opts: &LayoutOptions,
) -> Result<LayoutResult, CadError> {
    if labels.len() > MAX_LABELS {
        return Err(CadError::resource_limit(format!(
            "layoutLabels exceeds maximum label count ({MAX_LABELS})"
        )));
    }
    if obstacles.len() > MAX_OBSTACLES {
        return Err(CadError::resource_limit(format!(
            "layoutLabels exceeds maximum obstacle count ({MAX_OBSTACLES})"
        )));
    }
    if labels.is_empty() {
        return Ok(LayoutResult {
            mode: opts.mode,
            seed: opts.seed,
            placements: Vec::new(),
            total: 0,
            placed_conflict_free: 0,
            remaining_overlaps: 0,
            remaining_label_overlaps: 0,
            remaining_obstacle_overlaps: 0,
            iterations: 0,
        });
    }

    if opts.obstacle_segments.len() > MAX_OBSTACLES {
        return Err(CadError::resource_limit(format!(
            "layoutLabels exceeds maximum obstacle segment count ({MAX_OBSTACLES})"
        )));
    }
    let norm_obs = normalize_obstacles(obstacles)?;
    let median_h = median_positive(labels.iter().map(|l| l.height));
    let margin = opts.margin.unwrap_or_else(|| (median_h * 0.15).max(1e-3));
    if !margin.is_finite() || margin < 0.0 {
        return Err(CadError::invalid_args(
            "layoutLabels margin must be a non-negative finite number",
        ));
    }
    match opts.mode {
        LayoutMode::Boundary => solve_boundary_layout(labels, &norm_obs, opts, margin),
        LayoutMode::Interior => solve_interior_layout(labels, &norm_obs, opts, margin),
    }
}

fn layout_result_to_json(res: &LayoutResult) -> Value {
    let placements: Vec<Value> = res
        .placements
        .iter()
        .map(|p| {
            json!({
                "id": p.id,
                "anchor": p.anchor,
                "pos": p.pos,
                "center": p.center,
                "box": p.bbox,
                "side": p.side,
                "overlaps_label": p.overlaps_label,
                "overlaps_obstacle": p.overlaps_obstacle,
                "leader": p.leader,
            })
        })
        .collect();
    json!({
        "mode": res.mode.as_str(),
        "seed": res.seed,
        "placements": placements,
        "total": res.total,
        "placed_conflict_free": res.placed_conflict_free,
        "remaining_overlaps": res.remaining_overlaps,
        "remaining_label_overlaps": res.remaining_label_overlaps,
        "remaining_obstacle_overlaps": res.remaining_obstacle_overlaps,
        "iterations": res.iterations,
    })
}

fn parse_labels(val: &Value) -> Result<Vec<LabelInput>, CadError> {
    let Some(arr) = val.as_array() else {
        return Err(CadError::invalid_args("layoutLabels labels must be an array"));
    };
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let Some(obj) = item.as_object() else {
            return Err(CadError::invalid_args(format!(
                "labels[{idx}] must be an object"
            )));
        };
        let id = obj
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("L{idx}"));
        let anchor = parse_pair(obj.get("anchor"), &format!("labels[{idx}].anchor"))?;
        let width = parse_pos_f64(obj.get("width"), &format!("labels[{idx}].width"))?;
        let height = parse_pos_f64(obj.get("height"), &format!("labels[{idx}].height"))?;
        let priority = obj
            .get("priority")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
            .unwrap_or(1.0);
        let preferred_side = match obj
            .get("preferred_side")
            .or_else(|| obj.get("preferredSide"))
            .and_then(Value::as_str)
            .unwrap_or("auto")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "auto" | "" => PreferredSide::Auto,
            "top" => PreferredSide::Top,
            "bottom" => PreferredSide::Bottom,
            "left" => PreferredSide::Left,
            "right" => PreferredSide::Right,
            other => {
                return Err(CadError::invalid_args(format!(
                    "labels[{idx}].preferred_side '{other}' must be auto|top|bottom|left|right"
                )));
            }
        };
        out.push(LabelInput {
            id,
            anchor,
            width,
            height,
            priority,
            preferred_side,
        });
    }
    Ok(out)
}

fn parse_obstacles(val: &Value) -> Result<Vec<[f64; 4]>, CadError> {
    let Some(arr) = val.as_array() else {
        return Err(CadError::invalid_args(
            "layoutLabels obstacles must be an array of [min_x, min_y, max_x, max_y] boxes",
        ));
    };
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        out.push(parse_box4(item, &format!("obstacles[{idx}]"))?);
    }
    Ok(out)
}

fn parse_options(opts: Option<&serde_json::Map<String, Value>>) -> Result<LayoutOptions, CadError> {
    let mut out = LayoutOptions::default();
    let Some(o) = opts else {
        return Ok(out);
    };
    if let Some(m) = o.get("mode").and_then(Value::as_str) {
        out.mode = match m.trim().to_ascii_lowercase().as_str() {
            "interior" => LayoutMode::Interior,
            "boundary" => LayoutMode::Boundary,
            other => {
                return Err(CadError::invalid_args(format!(
                    "layoutLabels mode '{other}' must be 'interior' or 'boundary'"
                )));
            }
        };
    }
    if let Some(b_val) = o.get("bounds").filter(|v| !v.is_null()) {
        let b = parse_box4(b_val, "opts.bounds")?;
        if b[0] >= b[2] || b[1] >= b[3] {
            return Err(CadError::invalid_bbox(
                "layoutLabels bounds must satisfy min_x < max_x and min_y < max_y",
            ));
        }
        out.bounds = Some(b);
    }
    if let Some(mg) = o.get("margin").and_then(Value::as_f64) {
        if !mg.is_finite() || mg < 0.0 {
            return Err(CadError::invalid_args(
                "layoutLabels margin must be a non-negative finite number",
            ));
        }
        out.margin = Some(mg);
    }
    if let Some(sd) = o.get("seed").and_then(Value::as_u64) {
        out.seed = sd;
    }
    if let Some(iters) = o
        .get("max_iterations")
        .or_else(|| o.get("maxIterations"))
        .and_then(Value::as_u64)
    {
        out.max_iterations = (iters as usize).min(HARD_MAX_ITERATIONS);
    }
    if let Some(lt) = o
        .get("leader_threshold")
        .or_else(|| o.get("leaderThreshold"))
        .and_then(Value::as_f64)
    {
        if !lt.is_finite() || lt < 0.0 {
            return Err(CadError::invalid_args(
                "layoutLabels leader_threshold must be non-negative finite",
            ));
        }
        out.leader_threshold = Some(lt);
    }
    if let Some(segs) = o.get("obstacle_segments") {
        if !segs.is_null() {
            let Some(arr) = segs.as_array() else {
                return Err(CadError::invalid_args(
                    "layoutLabels obstacle_segments must be an array of [x0, y0, x1, y1] segments",
                ));
            };
            for (idx, item) in arr.iter().enumerate() {
                let s = item.as_array().ok_or_else(|| {
                    CadError::invalid_args(format!("obstacle_segments[{idx}] must be [x0,y0,x1,y1]"))
                })?;
                if s.len() != 4 {
                    return Err(CadError::invalid_args(format!(
                        "obstacle_segments[{idx}] must have 4 finite numbers"
                    )));
                }
                let mut seg = [0.0; 4];
                for (k, val) in s.iter().enumerate() {
                    seg[k] = val.as_f64().filter(|x| x.is_finite()).ok_or_else(|| {
                        CadError::invalid_args(format!("obstacle_segments[{idx}][{k}] must be finite"))
                    })?;
                }
                out.obstacle_segments.push(seg);
            }
        }
    }
    Ok(out)
}

fn parse_pair(val: Option<&Value>, label: &str) -> Result<[f64; 2], CadError> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Err(CadError::invalid_point(format!(
            "{label} must be a finite [x, y] pair"
        )));
    };
    if arr.len() < 2 {
        return Err(CadError::invalid_point(format!("{label} needs 2 coordinates")));
    }
    let Some(x) = arr[0].as_f64().filter(|v| v.is_finite()) else {
        return Err(CadError::invalid_point(format!("{label}[0] must be finite")));
    };
    let Some(y) = arr[1].as_f64().filter(|v| v.is_finite()) else {
        return Err(CadError::invalid_point(format!("{label}[1] must be finite")));
    };
    Ok([x, y])
}

fn parse_pos_f64(val: Option<&Value>, label: &str) -> Result<f64, CadError> {
    val.and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
        .ok_or_else(|| CadError::invalid_args(format!("{label} must be a positive finite number")))
}

fn parse_box4(val: &Value, label: &str) -> Result<[f64; 4], CadError> {
    let Some(arr) = val.as_array() else {
        return Err(CadError::invalid_bbox(format!(
            "{label} must be [min_x, min_y, max_x, max_y]"
        )));
    };
    if arr.len() < 4 {
        return Err(CadError::invalid_bbox(format!("{label} requires 4 numbers")));
    }
    let mut nums = [0.0_f64; 4];
    for i in 0..4 {
        let Some(v) = arr[i].as_f64().filter(|n| n.is_finite()) else {
            return Err(CadError::invalid_bbox(format!("{label}[{i}] must be finite")));
        };
        nums[i] = v;
    }
    Ok([
        nums[0].min(nums[2]),
        nums[1].min(nums[3]),
        nums[0].max(nums[2]),
        nums[1].max(nums[3]),
    ])
}

fn normalize_obstacles(obstacles: &[[f64; 4]]) -> Result<Vec<[f64; 4]>, CadError> {
    let mut out = Vec::with_capacity(obstacles.len());
    for (i, b) in obstacles.iter().enumerate() {
        if !b.iter().all(|v| v.is_finite()) {
            return Err(CadError::invalid_bbox(format!(
                "obstacles[{i}] contains non-finite coordinate"
            )));
        }
        out.push([
            b[0].min(b[2]),
            b[1].min(b[3]),
            b[0].max(b[2]),
            b[1].max(b[3]),
        ]);
    }
    Ok(out)
}

pub(super) fn median_positive(iter: impl Iterator<Item = f64>) -> f64 {
    let mut vals: Vec<f64> = iter.filter(|v| v.is_finite() && *v > 0.0).collect();
    if vals.is_empty() {
        return 1.0;
    }
    vals.sort_by(f64::total_cmp);
    vals[vals.len() / 2]
}


pub(super) fn evaluate_final_overlaps(
    placements: Vec<LabelPlacement>,
    obstacles: &[[f64; 4]],
    mode: LayoutMode,
    seed: u64,
    iterations: usize,
) -> LayoutResult {
    let seg_tree = interior::build_segment_rtree(&[]);
    evaluate_final_overlaps_with_segments(placements, obstacles, &seg_tree, mode, seed, iterations)
}

pub(super) fn evaluate_final_overlaps_with_segments(
    mut placements: Vec<LabelPlacement>,
    obstacles: &[[f64; 4]],
    seg_tree: &RTree<interior::SegItem>,
    mode: LayoutMode,
    seed: u64,
    iterations: usize,
) -> LayoutResult {
    let obs_tree = build_obstacle_rtree(obstacles);
    let lbl_items: Vec<ObsItem> = placements
        .iter()
        .enumerate()
        .map(|(i, p)| {
            GeomWithData::new(
                Rectangle::from_corners([p.bbox[0], p.bbox[1]], [p.bbox[2], p.bbox[3]]),
                i,
            )
        })
        .collect();
    let lbl_tree = RTree::bulk_load(lbl_items);

    let mut rem_label = 0usize;
    let mut rem_obs = 0usize;
    let mut conflict_free = 0usize;

    for i in 0..placements.len() {
        let b = placements[i].bbox;
        let env = AABB::from_corners([b[0], b[1]], [b[2], b[3]]);
        let ov_lbl = lbl_tree.locate_in_envelope_intersecting(env).any(|hit| {
            hit.data != i && boxes_overlap_strict(b, placements[hit.data].bbox)
        });
        let ov_obs = obs_tree.locate_in_envelope_intersecting(env).any(|hit| {
            let g = hit.geom();
            boxes_intersect_inclusive(b, [g.lower()[0], g.lower()[1], g.upper()[0], g.upper()[1]])
        }) || seg_tree.locate_in_envelope_intersecting(env).any(|hit| {
            let g = hit.geom();
            interior::segment_intersects_box(
                [g.from[0], g.from[1], g.to[0], g.to[1]],
                b,
            )
        });
        placements[i].overlaps_label = ov_lbl;
        placements[i].overlaps_obstacle = ov_obs;
        if ov_lbl {
            rem_label += 1;
        }
        if ov_obs {
            rem_obs += 1;
        }
        if !ov_lbl && !ov_obs {
            conflict_free += 1;
        }
    }

    let total = placements.len();
    LayoutResult {
        mode,
        seed,
        placements,
        total,
        placed_conflict_free: conflict_free,
        remaining_overlaps: total.saturating_sub(conflict_free),
        remaining_label_overlaps: rem_label,
        remaining_obstacle_overlaps: rem_obs,
        iterations,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segs_strictly_cross(a0: [f64; 2], a1: [f64; 2], b0: [f64; 2], b1: [f64; 2]) -> bool {
        let orient = |p: [f64; 2], q: [f64; 2], r: [f64; 2]| -> f64 {
            (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0])
        };
        let o1 = orient(a0, a1, b0);
        let o2 = orient(a0, a1, b1);
        let o3 = orient(b0, b1, a0);
        let o4 = orient(b0, b1, a1);
        const EPS: f64 = 1e-7;
        ((o1 > EPS && o2 < -EPS) || (o1 < -EPS && o2 > EPS))
            && ((o3 > EPS && o4 < -EPS) || (o3 < -EPS && o4 > EPS))
    }

    fn leaders_cross(la: &[[f64; 2]], lb: &[[f64; 2]]) -> bool {
        for seg_a in la.windows(2) {
            for seg_b in lb.windows(2) {
                if segs_strictly_cross(seg_a[0], seg_a[1], seg_b[0], seg_b[1]) {
                    return true;
                }
            }
        }
        false
    }

    #[test]
    fn interior_hollow_rect_and_diagonal_segment_keep_room_open_conflict_free() {
        let labels = vec![
            LabelInput { id: "L1".into(), anchor: [150.0, 200.0], width: 60.0, height: 24.0, priority: 1.0, preferred_side: PreferredSide::Auto },
            LabelInput { id: "L2".into(), anchor: [450.0, 200.0], width: 80.0, height: 24.0, priority: 1.0, preferred_side: PreferredSide::Auto },
            LabelInput { id: "L3".into(), anchor: [300.0, 200.0], width: 80.0, height: 24.0, priority: 1.0, preferred_side: PreferredSide::Auto },
        ];
        let boxes = vec![
            [100.0, 150.0, 200.0, 250.0],
            [390.0, 140.0, 510.0, 260.0],
            [282.0, 182.0, 318.0, 218.0],
        ];
        let segs = vec![
            [0.0, 0.0, 600.0, 0.0],
            [600.0, 0.0, 600.0, 400.0],
            [600.0, 400.0, 0.0, 400.0],
            [0.0, 400.0, 0.0, 0.0],
            [0.0, 0.0, 600.0, 400.0],
            [300.0, -80.0, 300.0, 480.0],
        ];
        let opts = LayoutOptions { obstacle_segments: segs, ..LayoutOptions::default() };
        let res = solve_label_layout(&labels, &boxes, &opts).unwrap();
        assert_eq!(res.placed_conflict_free, 3, "res={res:?}");
        assert_eq!(res.remaining_overlaps, 0);
    }

    #[test]
    fn interior_50_clustered_labels_with_obstacles_reduces_conflicts_and_is_deterministic() {
        let mut rng = SplitMix64::new(0x1234_5678);
        let mut labels = Vec::with_capacity(50);
        for i in 0..50 {
            let ax = 120.0 + rng.next_f64() * 240.0;
            let ay = 120.0 + rng.next_f64() * 180.0;
            labels.push(LabelInput {
                id: format!("T{i:02}"),
                anchor: [ax, ay],
                width: 32.0,
                height: 12.0,
                priority: 1.0 + ((i % 5) as f64) * 0.2,
                preferred_side: PreferredSide::Auto,
            });
        }
        let obstacles = vec![
            [180.0, 140.0, 200.0, 270.0],
            [240.0, 180.0, 340.0, 195.0],
        ];
        // Naive baseline: placing every label at its default NE position has heavy overlaps.
        let mut naive_conflicts = 0usize;
        let naive_boxes: Vec<[f64; 4]> = labels
            .iter()
            .map(|l| [l.anchor[0] + 2.0, l.anchor[1] + 2.0, l.anchor[0] + 34.0, l.anchor[1] + 14.0])
            .collect();
        for i in 0..naive_boxes.len() {
            let hit_lbl = (0..naive_boxes.len())
                .any(|j| i != j && boxes_overlap_strict(naive_boxes[i], naive_boxes[j]));
            let hit_obs = obstacles
                .iter()
                .any(|&ob| boxes_intersect_inclusive(naive_boxes[i], ob));
            if hit_lbl || hit_obs {
                naive_conflicts += 1;
            }
        }
        assert!(naive_conflicts >= 30, "expected heavily overlapping cluster, got {naive_conflicts}");

        let opts = LayoutOptions {
            mode: LayoutMode::Interior,
            bounds: Some([0.0, 0.0, 520.0, 440.0]),
            margin: Some(2.0),
            seed: DEFAULT_SEED,
            max_iterations: 4_000,
            leader_threshold: None,
            obstacle_segments: Vec::new(),
        };
        let res1 = solve_label_layout(&labels, &obstacles, &opts).expect("layout run 1");
        let res2 = solve_label_layout(&labels, &obstacles, &opts).expect("layout run 2");

        // Bit-identical determinism across repeated calls with the same seed.
        assert_eq!(
            serde_json::to_string(&layout_result_to_json(&res1)).expect("ser 1"),
            serde_json::to_string(&layout_result_to_json(&res2)).expect("ser 2"),
        );
        eprintln!("[label_layout interior 50] naive_conflicts={naive_conflicts} -> remaining={} (label={}, obstacle={}) free={}/{} iters={}", res1.remaining_overlaps, res1.remaining_label_overlaps, res1.remaining_obstacle_overlaps, res1.placed_conflict_free, res1.total, res1.iterations);
        assert_eq!(res1.total, 50);
        assert!(
            res1.remaining_overlaps <= 2,
            "expected near-zero remaining overlaps (baseline={naive_conflicts}), got {} (lbl={}, obs={})",
            res1.remaining_overlaps,
            res1.remaining_label_overlaps,
            res1.remaining_obstacle_overlaps
        );
    }

    #[test]
    fn boundary_20_anchors_zero_overlap_and_zero_leader_crossings() {
        let mut rng = SplitMix64::new(0xBEEF_CAFE);
        let mut labels = Vec::with_capacity(20);
        for i in 0..20 {
            let ax = 60.0 + rng.next_f64() * 380.0;
            let ay = 50.0 + rng.next_f64() * 260.0;
            labels.push(LabelInput {
                id: format!("B{i:02}"),
                anchor: [ax, ay],
                width: 48.0,
                height: 16.0,
                priority: 1.0,
                preferred_side: PreferredSide::Auto,
            });
        }
        let opts = LayoutOptions {
            mode: LayoutMode::Boundary,
            bounds: Some([0.0, 0.0, 500.0, 360.0]),
            margin: Some(6.0),
            seed: DEFAULT_SEED,
            max_iterations: 100,
            leader_threshold: None,
            obstacle_segments: Vec::new(),
        };
        let res = solve_label_layout(&labels, &[], &opts).expect("boundary layout");
        assert_eq!(res.total, 20);
        assert_eq!(res.remaining_label_overlaps, 0, "boundary labels must never overlap");
        assert_eq!(res.placed_conflict_free, 20);

        for i in 0..res.placements.len() {
            let la = res.placements[i].leader.as_ref().expect("boundary leader");
            for j in (i + 1)..res.placements.len() {
                let lb = res.placements[j].leader.as_ref().expect("boundary leader");
                assert!(
                    !leaders_cross(la, lb),
                    "leaders {i} ({}) and {j} ({}) crossed: {la:?} vs {lb:?}",
                    res.placements[i].side,
                    res.placements[j].side
                );
            }
        }
    }
}
