//! Plan-level wall evidence for drawings without wall layers (#1316).
//!
//! On a plan whose linework sits on layer `0` (or on any layer that is not a wall layer),
//! Step 1 pairs every two parallel lines of one layer whose offset falls in the
//! wall-thickness band. A plan drafted with single-line walls still yields such pairs: a
//! symbol stroke or a furniture outline beside a wall, or the two long sides of a counter
//! or radiator outline. One such pair used to switch the whole drawing to double-line
//! closure, which cannot close single-line rooms, so every room vanished without a
//! degradation reason. This module decides from the pairs themselves whether they show a
//! double-line plan, and keeps free-floating symbol strokes out of single-line walls.
//!
//! Strictly domain-lexicon-free: only lengths, offsets and endpoint contacts are read, and
//! every length comes from `RoomClosureRules` through the caller.

use super::{room_label_score, LabelUse, RoomText, VirtualRoom};
use crate::domains::aec_rooms_bridges::{dist_pt_seg, RawSeg};
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use std::collections::HashMap;

/// One accepted Step 1 pair: its two faces, the pair axis, and the overlap on that axis.
pub(super) type PairSpan = (usize, usize, [f64; 2], f64, f64);

type SegTree = RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>;

/// A face is a wall face when parallel partners run along most of it: a double-line wall
/// face faces its other face over its whole run apart from junctions and openings, while a
/// single-line outline faces a furniture edge or a symbol stroke over a small part of it.
const MIN_WALL_FACE_SHARE: f64 = 0.5;

/// The fewest straight wall strips that can close a region. Fewer connected strips are an
/// isolated outline (a counter, a radiator, a cabinet), never an enclosure.
const MIN_ENCLOSING_STRIPS: usize = 3;

/// Whether the accepted pairs show a double-line wall plan.
///
/// Pairs on explicit wall layers always do. Otherwise a pair counts only when both faces
/// are wall faces (`MIN_WALL_FACE_SHARE`), and those pairs must join, through shared
/// faces or faces meeting end to face within `snap`, into a network of at least
/// `MIN_ENCLOSING_STRIPS` strips.
pub(super) fn double_line_plan_evidence(segs: &[RawSeg], pairs: &[PairSpan], snap: f64) -> bool {
    if pairs.iter().any(|&(i, j, ..)| segs[i].is_wall_layer && segs[j].is_wall_layer) {
        return true;
    }
    let share = face_share(segs, pairs);
    let walls: Vec<(usize, usize)> = pairs
        .iter()
        .filter(|&&(i, j, ..)| share[i] >= MIN_WALL_FACE_SHARE && share[j] >= MIN_WALL_FACE_SHARE)
        .map(|&(i, j, ..)| (i, j))
        .collect();
    largest_strip_network(segs, &walls, snap) >= MIN_ENCLOSING_STRIPS
}

/// Share of each segment's length covered by the overlaps of the pairs it is a face of.
fn face_share(segs: &[RawSeg], pairs: &[PairSpan]) -> Vec<f64> {
    let mut spans: Vec<Vec<(f64, f64)>> = vec![Vec::new(); segs.len()];
    for &(i, j, u, lo, hi) in pairs {
        for k in [i, j] {
            let s = &segs[k];
            let ta = s.a[0] * u[0] + s.a[1] * u[1];
            let run = s.b[0] * u[0] + s.b[1] * u[1] - ta;
            if run.abs() <= f64::EPSILON * (1.0 + ta.abs()) {
                continue;
            }
            let (f0, f1) = ((lo - ta) / run, (hi - ta) / run);
            spans[k].push((f0.min(f1).clamp(0.0, 1.0), f0.max(f1).clamp(0.0, 1.0)));
        }
    }
    spans.into_iter().map(union_length).collect()
}

fn union_length(mut spans: Vec<(f64, f64)>) -> f64 {
    spans.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let mut total = 0.0;
    let mut open: Option<(f64, f64)> = None;
    for (lo, hi) in spans {
        open = match open {
            Some((a, b)) if lo <= b => Some((a, b.max(hi))),
            Some((a, b)) => {
                total += b - a;
                Some((lo, hi))
            }
            None => Some((lo, hi)),
        };
    }
    total + open.map_or(0.0, |(a, b)| b - a)
}

fn root(parent: &mut [usize], mut x: usize) -> usize {
    while parent[x] != x {
        parent[x] = parent[parent[x]];
        x = parent[x];
    }
    x
}

fn join(parent: &mut [usize], a: usize, b: usize) {
    let (ra, rb) = (root(parent, a), root(parent, b));
    if ra != rb {
        parent[ra.max(rb)] = ra.min(rb);
    }
}

/// Size, in strips, of the largest connected group of wall pairs.
fn largest_strip_network(segs: &[RawSeg], walls: &[(usize, usize)], snap: f64) -> usize {
    let mut parent: Vec<usize> = (0..walls.len()).collect();
    let mut owner: HashMap<usize, usize> = HashMap::new();
    for (w, &(i, j)) in walls.iter().enumerate() {
        for k in [i, j] {
            let o = *owner.entry(k).or_insert(w);
            if o != w {
                join(&mut parent, o, w);
            }
        }
    }
    let mut faces: Vec<usize> = owner.keys().copied().collect();
    faces.sort_unstable();
    let tree = seg_tree(segs, &faces, snap);
    for &k in &faces {
        for pt in [segs[k].a, segs[k].b] {
            for nb in tree.locate_in_envelope_intersecting(AABB::from_point(pt)) {
                let o = nb.data;
                if o != k && dist_pt_seg(pt, segs[o].a, segs[o].b) <= snap {
                    join(&mut parent, owner[&k], owner[&o]);
                }
            }
        }
    }
    let mut sizes: HashMap<usize, usize> = HashMap::new();
    for w in 0..walls.len() {
        *sizes.entry(root(&mut parent, w)).or_insert(0) += 1;
    }
    sizes.into_values().max().unwrap_or(0)
}

fn seg_tree(segs: &[RawSeg], idx: &[usize], pad: f64) -> SegTree {
    RTree::bulk_load(
        idx.iter()
            .map(|&k| {
                let s = &segs[k];
                GeomWithData::new(
                    Rectangle::from_corners(
                        [s.a[0].min(s.b[0]) - pad, s.a[1].min(s.b[1]) - pad],
                        [s.a[0].max(s.b[0]) + pad, s.a[1].max(s.b[1]) + pad],
                    ),
                    k,
                )
            })
            .collect(),
    )
}

/// Drops free-floating strokes from single-line wall candidates.
///
/// A stroke that touches no other candidate at either end and is shorter than the
/// narrowest doorway (`g_min`) cannot be a wall: it encloses nothing by itself, and the
/// doorway bridges it would need to reach a wall are each longer than the stroke. This is
/// the signature of an exploded symbol's strokes (the arms of a smoke detector cross).
pub(super) fn drop_floating_strokes(segs: &[RawSeg], sl: &[usize], snap: f64, g_min: f64) -> Vec<usize> {
    let tree = seg_tree(segs, sl, snap);
    let touches = |k: usize, pt: [f64; 2]| {
        tree.locate_in_envelope_intersecting(AABB::from_point(pt))
            .any(|nb| nb.data != k && dist_pt_seg(pt, segs[nb.data].a, segs[nb.data].b) <= snap)
    };
    sl.iter()
        .copied()
        .filter(|&k| {
            let s = &segs[k];
            (s.b[0] - s.a[0]).hypot(s.b[1] - s.a[1]) >= g_min || touches(k, s.a) || touches(k, s.b)
        })
        .collect()
}

/// Records when a plan that names rooms closes none, so an empty result is never silent.
pub(super) fn note_unclosed_named_plan(
    degradation: &mut cad_kernel::DegradationMeta,
    rooms: &[VirtualRoom],
    texts: &[RoomText],
    wall_pairs: usize,
) {
    let labels = texts.iter().filter(|t| room_label_score(&t.text, LabelUse::PlanEvidence) > 0).count();
    if rooms.is_empty() && labels > 0 {
        degradation.push(format!("virtual_rooms_named_plan_closed_no_room(labels={labels},wall_pairs={wall_pairs})"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(a: [f64; 2], b: [f64; 2]) -> RawSeg {
        RawSeg {
            scene_row: None,
            a,
            b,
            layer: "0".into(),
            handle_hex: String::new(),
            lineweight_mm: None,
            in_small_repeated_block: false,
            is_wall_layer: false,
            from_line: true,
            curved_wall: false,
        }
    }

    fn span(segs: &[RawSeg], i: usize, j: usize) -> PairSpan {
        let (si, sj) = (&segs[i], &segs[j]);
        let horizontal = (si.b[1] - si.a[1]).abs() < (si.b[0] - si.a[0]).abs();
        let (u, t) = if horizontal { ([1.0, 0.0], 0) } else { ([0.0, 1.0], 1) };
        let lo = si.a[t].min(si.b[t]).max(sj.a[t].min(sj.b[t]));
        let hi = si.a[t].max(si.b[t]).min(sj.a[t].max(sj.b[t]));
        (i, j, u, lo, hi)
    }

    /// Outer and inner faces of a closed double-line room, `w` thick, exploded on layer 0.
    fn double_line_room(w: f64) -> (Vec<RawSeg>, Vec<PairSpan>) {
        let (x1, y1) = (4000.0, 3000.0);
        let segs = vec![
            seg([-w, -w], [x1 + w, -w]),
            seg([0.0, 0.0], [x1, 0.0]),
            seg([x1 + w, -w], [x1 + w, y1 + w]),
            seg([x1, 0.0], [x1, y1]),
            seg([x1 + w, y1 + w], [-w, y1 + w]),
            seg([x1, y1], [0.0, y1]),
            seg([-w, y1 + w], [-w, -w]),
            seg([0.0, y1], [0.0, 0.0]),
        ];
        let pairs: Vec<PairSpan> = (0..4).map(|k| span(&segs, 2 * k, 2 * k + 1)).collect();
        (segs, pairs)
    }

    #[test]
    fn closed_double_line_room_is_plan_evidence_at_every_wall_thickness() {
        for w in [60.0, 120.0, 240.0, 500.0] {
            let (segs, pairs) = double_line_room(w);
            assert!(double_line_plan_evidence(&segs, &pairs, 10.0), "w={w}");
        }
    }

    #[test]
    fn wall_layer_pair_is_plan_evidence_on_its_own() {
        let mut segs = vec![seg([0.0, 0.0], [3000.0, 0.0]), seg([0.0, 200.0], [3000.0, 200.0])];
        for s in &mut segs {
            s.is_wall_layer = true;
        }
        let pairs = vec![span(&segs, 0, 1)];
        assert!(double_line_plan_evidence(&segs, &pairs, 10.0));
    }

    #[test]
    fn symbol_strokes_beside_a_single_line_outline_are_not_plan_evidence() {
        // 10 m x 8 m single-line outline; a 300 mm stroke 150 mm inside each wall.
        let mut segs = vec![
            seg([0.0, 0.0], [10000.0, 0.0]),
            seg([10000.0, 0.0], [10000.0, 8000.0]),
            seg([10000.0, 8000.0], [0.0, 8000.0]),
            seg([0.0, 8000.0], [0.0, 0.0]),
        ];
        segs.push(seg([4850.0, 150.0], [5150.0, 150.0]));
        segs.push(seg([9850.0, 3850.0], [9850.0, 4150.0]));
        segs.push(seg([4850.0, 7850.0], [5150.0, 7850.0]));
        segs.push(seg([150.0, 3850.0], [150.0, 4150.0]));
        let pairs: Vec<PairSpan> = (0..4).map(|k| span(&segs, k, 4 + k)).collect();
        assert!(!double_line_plan_evidence(&segs, &pairs, 10.0));
    }

    #[test]
    fn isolated_furniture_outlines_are_not_plan_evidence() {
        // Counter 2400 x 450 and radiator 1000 x 80: both long sides pair over their whole
        // length, but each outline is one strip touching no other strip.
        let segs = vec![
            seg([0.0, 0.0], [2400.0, 0.0]),
            seg([0.0, 450.0], [2400.0, 450.0]),
            seg([5000.0, 100.0], [6000.0, 100.0]),
            seg([5000.0, 180.0], [6000.0, 180.0]),
        ];
        let pairs = vec![span(&segs, 0, 1), span(&segs, 2, 3)];
        assert!(!double_line_plan_evidence(&segs, &pairs, 10.0));
    }

    #[test]
    fn two_joined_strips_are_not_yet_an_enclosure_but_three_are() {
        let (segs, pairs) = double_line_room(240.0);
        assert!(!double_line_plan_evidence(&segs, &pairs[..2], 10.0));
        assert!(double_line_plan_evidence(&segs, &pairs[..3], 10.0));
    }

    #[test]
    fn floating_symbol_strokes_leave_single_line_walls_but_attached_ones_stay() {
        let segs = vec![
            seg([0.0, 0.0], [10000.0, 0.0]),
            seg([10000.0, 0.0], [10000.0, 8000.0]),
            seg([10000.0, 8000.0], [0.0, 8000.0]),
            seg([0.0, 8000.0], [0.0, 0.0]),
            // Crossed arms of a 300 mm symbol in the room: both floating.
            seg([1850.0, 2000.0], [2150.0, 2000.0]),
            seg([2000.0, 1850.0], [2000.0, 2150.0]),
            // An arm touching the wall at one end stays a candidate.
            seg([0.0, 4000.0], [300.0, 4000.0]),
            // A floating partition as long as a doorway stays a candidate.
            seg([3000.0, 5000.0], [3500.0, 5000.0]),
        ];
        let sl: Vec<usize> = (0..segs.len()).collect();
        assert_eq!(drop_floating_strokes(&segs, &sl, 10.0, 500.0), vec![0, 1, 2, 3, 6, 7]);
    }
}
