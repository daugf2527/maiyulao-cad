//! Plan-level wall evidence for drawings without wall layers (#1316).
//!
//! On a plan whose linework sits on layer `0` (or on any layer that is not a wall layer),
//! Step 1 pairs every two parallel lines of one layer whose offset falls in the
//! wall-thickness band. A plan drafted with single-line walls still yields such pairs: a
//! symbol stroke or a furniture outline beside a wall, or the two long sides of a counter
//! or radiator outline. One such pair used to switch the whole drawing to double-line
//! closure, which cannot close single-line rooms, so every room vanished without a
//! degradation reason. This module decides from the pairs themselves whether they show a
//! double-line plan, and keeps free-floating symbol strokes out of single-line walls
//! while keeping the doorway piers between two openings in them.
//!
//! Strictly domain-lexicon-free: only lengths, offsets and endpoint contacts are read, and
//! every length comes from `RoomClosureRules` through the caller. Wall strips join with the
//! tolerances Step 2 closes walls with, and doorway piers are found with the very tests
//! `single_line_door_bridges` bridges doorways with, so neither decision brings a second,
//! tighter set of tolerances.

use super::{names_room_for_plan_evidence, ObstacleSegment, RoomText, VirtualRoom, PARALLEL_POCKET_FACTOR};
use crate::domains::aec_rooms_bridges::{
    dist_pt_seg, single_line_free_ends, single_line_seg_tree, sl_bridge_crosses_wall, sl_ends_face,
    sl_ray_hit, RawSeg, SL_DOOR_GAP_MIN_FACTOR,
};
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use std::collections::{HashMap, HashSet};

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

/// How wall strips join into one network, in drawing units. Every field is a tolerance
/// Step 2 already closes double-line walls with.
#[derive(Debug, Clone, Copy)]
pub(super) struct StripJoin {
    /// Planar noding tolerance (`snap_tol`).
    pub snap: f64,
    /// A free wall end this close to another wall is joined unconditionally by Step 2's
    /// T-junction pass (`drafting_gap_max`).
    pub drafting_gap: f64,
    /// A collinear gap this wide between two double-line wall runs is a drafting or column
    /// pocket: both faces break at the same place, which is Step 2's parallel-matched pocket
    /// (`drafting_gap_max * PARALLEL_POCKET_FACTOR`).
    pub collinear_pocket: f64,
    /// A wall end this close to a column abuts it (Step 2's `col_near` reach).
    pub col_reach: f64,
    /// Obstacle island area band (`min_island_area`..=`max_island_area`): a closed outline
    /// with a footprint in it is a column body walls may stop against.
    pub island_area: (f64, f64),
    /// Doorway widths (`g_min * SL_DOOR_GAP_MIN_FACTOR`..=`g_max`), the range single-line
    /// closure bridges doorways over: a wall run that stops this far short of another wall's
    /// face is a corner doorway, not the end of the wall.
    pub doorway: (f64, f64),
}

impl StripJoin {
    /// The joins Step 2 closes walls with: `snap_tol`, `drafting_gap_max` (and its parallel-
    /// matched collinear pocket), the `col_near` reach, the obstacle island area band, and the
    /// doorway range (`g_min`, `g_max`) its doorway bridges span.
    pub(super) fn step2(snap: f64, drafting_gap: f64, col_reach: f64, island_area: (f64, f64), door: (f64, f64)) -> Self {
        let collinear_pocket = drafting_gap * PARALLEL_POCKET_FACTOR;
        let doorway = (door.0 * SL_DOOR_GAP_MIN_FACTOR, door.1);
        Self { snap, drafting_gap, collinear_pocket, col_reach, island_area, doorway }
    }
}

/// Columns and other obstacle bodies wall strips stop against, as Step 2 and Step 3 see them.
#[derive(Clone, Copy)]
pub(super) struct ColumnMedia<'a> {
    /// Segments on column layers (`col_segs`).
    pub col_segs: &'a [ObstacleSegment],
    /// Closed obstacle rings already collected (solid column fills, column-layer outlines).
    pub islands: &'a [&'a [[f64; 2]]],
}

/// Whether the accepted pairs show a double-line wall plan.
///
/// Pairs on explicit wall layers always do. Otherwise a pair counts only when both faces
/// are wall faces (`MIN_WALL_FACE_SHARE`), and those pairs must join into a network of at
/// least `MIN_ENCLOSING_STRIPS` strips. Strips join through a shared face, a face end
/// meeting another face within Step 2's T-junction gap or across a collinear pocket, or
/// both stopping against the same column body: infill walls broken at every column of a
/// frame are one network, not a row of isolated outlines. A wall run turning a corner also
/// joins the wall its two faces stop a doorway short of ([`corner_doorways`]), so a room
/// whose doorways open at opposite corners is one network, not two L-shaped halves.
pub(super) fn double_line_plan_evidence(
    segs: &[RawSeg],
    pairs: &[PairSpan],
    join: StripJoin,
    columns: ColumnMedia<'_>,
) -> bool {
    if pairs.iter().any(|&(i, j, ..)| segs[i].is_wall_layer && segs[j].is_wall_layer) {
        return true;
    }
    let share = face_share(segs, pairs);
    let walls: Vec<(usize, usize)> = pairs
        .iter()
        .filter(|&&(i, j, ..)| share[i] >= MIN_WALL_FACE_SHARE && share[j] >= MIN_WALL_FACE_SHARE)
        .map(|&(i, j, ..)| (i, j))
        .collect();
    if walls.len() < MIN_ENCLOSING_STRIPS {
        return false;
    }
    if largest_strip_network(segs, &walls, join, &[]) >= MIN_ENCLOSING_STRIPS {
        return true;
    }
    let faces: HashSet<usize> = walls.iter().flat_map(|&(i, j)| [i, j]).collect();
    let bodies = column_bodies(segs, &faces, join, columns);
    !bodies.is_empty() && largest_strip_network(segs, &walls, join, &bodies) >= MIN_ENCLOSING_STRIPS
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

/// Distance from `p` to the infinite line through `a` and `b` (`None` for a degenerate line).
fn dist_pt_line(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> Option<f64> {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len = dx.hypot(dy);
    (len > f64::EPSILON).then(|| ((p[0] - a[0]) * dy - (p[1] - a[1]) * dx).abs() / len)
}

/// Whether the face end `pt` of face `k` joins face `o`: within Step 2's T-junction gap of
/// it, or across a collinear pocket when `o` continues `k`'s line.
fn ends_join(segs: &[RawSeg], k: usize, pt: [f64; 2], o: usize, join: StripJoin) -> bool {
    let (sk, so) = (&segs[k], &segs[o]);
    let d = dist_pt_seg(pt, so.a, so.b);
    if d <= join.snap.max(join.drafting_gap) {
        return true;
    }
    d <= join.collinear_pocket
        && [so.a, so.b]
            .iter()
            .all(|&q| dist_pt_line(q, sk.a, sk.b).is_some_and(|off| off <= join.snap))
}

/// Size, in strips, of the largest connected group of wall pairs; `bodies` are column
/// bounding boxes a strip joins when one of its face ends lies within `col_reach` of them.
fn largest_strip_network(segs: &[RawSeg], walls: &[(usize, usize)], jn: StripJoin, bodies: &[[f64; 4]]) -> usize {
    let n = walls.len();
    let mut parent: Vec<usize> = (0..n + bodies.len()).collect();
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
    let reach = jn.snap.max(jn.drafting_gap).max(jn.collinear_pocket);
    let tree = seg_tree(segs, &faces, reach);
    let body_tree: SegTree = RTree::bulk_load(
        bodies
            .iter()
            .enumerate()
            .map(|(b, r)| {
                let pad = jn.col_reach.max(jn.snap);
                GeomWithData::new(Rectangle::from_corners([r[0] - pad, r[1] - pad], [r[2] + pad, r[3] + pad]), b)
            })
            .collect(),
    );
    for &k in &faces {
        let wk = owner.get(&k).copied().unwrap_or(0);
        for pt in [segs[k].a, segs[k].b] {
            for nb in tree.locate_in_envelope_intersecting(AABB::from_point(pt)) {
                let o = nb.data;
                if o != k && ends_join(segs, k, pt, o, jn) {
                    if let Some(&wo) = owner.get(&o) {
                        join(&mut parent, wk, wo);
                    }
                }
            }
            for nb in body_tree.locate_in_envelope_intersecting(AABB::from_point(pt)) {
                join(&mut parent, wk, n + nb.data);
            }
        }
    }
    let door_joins = corner_doorways(segs, walls, &owner, jn);
    if !door_joins.is_empty() {
        // Only runs already joined to another strip take a doorway: an isolated outline (a
        // counter, a radiator) facing a wall or another outline across a doorway's width
        // stays isolated, so a row of them never adds up to an enclosure.
        let mut run_len: HashMap<usize, usize> = HashMap::new();
        for w in 0..n {
            *run_len.entry(root(&mut parent, w)).or_insert(0) += 1;
        }
        let in_run: Vec<bool> = (0..n).map(|w| run_len[&root(&mut parent, w)] >= 2).collect();
        for (a, b) in door_joins {
            if in_run[a] && in_run[b] {
                join(&mut parent, a, b);
            }
        }
    }
    let mut sizes: HashMap<usize, usize> = HashMap::new();
    for w in 0..n {
        *sizes.entry(root(&mut parent, w)).or_insert(0) += 1;
    }
    sizes.into_values().max().unwrap_or(0)
}

/// Strip pairs `(a, b)` joined by a corner doorway: at one end of strip `a`, the rays from
/// both of its face ends, continued along the faces, land first on faces of strip `b`, each
/// at a distance in the doorway range (the pass-2 corner test of `single_line_door_bridges`,
/// [`sl_ray_hit`]). Both faces must agree, so a wall end facing a stray stroke with one face
/// only is no doorway.
fn corner_doorways(segs: &[RawSeg], walls: &[(usize, usize)], owner: &HashMap<usize, usize>, jn: StripJoin) -> Vec<(usize, usize)> {
    let (g_lo, g_hi) = jn.doorway;
    if !(g_lo.is_finite() && g_hi.is_finite()) || g_hi <= 0.0 || g_lo > g_hi {
        return Vec::new();
    }
    let mut faces: Vec<usize> = owner.keys().copied().collect();
    faces.sort_unstable();
    let tree = seg_tree(segs, &faces, jn.snap);
    // The strip owning the nearest face the ray from the end `p` of face `k` lands on.
    let landing = |k: usize, p: [f64; 2], q: [f64; 2]| -> Option<usize> {
        let (dx, dy) = (p[0] - q[0], p[1] - q[1]);
        let len = dx.hypot(dy);
        if len <= f64::EPSILON {
            return None;
        }
        let d = [dx / len, dy / len];
        let r1 = [p[0] + d[0] * g_hi, p[1] + d[1] * g_hi];
        let pad = jn.snap;
        let env = AABB::from_corners(
            [p[0].min(r1[0]) - pad, p[1].min(r1[1]) - pad],
            [p[0].max(r1[0]) + pad, p[1].max(r1[1]) + pad],
        );
        tree.locate_in_envelope_intersecting(env)
            .filter(|nb| nb.data != k)
            // From just behind the end, so a face the end already meets lands first (at ~0)
            // and the end is no doorway.
            .filter_map(|nb| sl_ray_hit(p, d, &segs[nb.data], -jn.snap, g_hi).map(|(t, _)| (t, nb.data)))
            .min_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)))
            .filter(|&(t, _)| t >= g_lo)
            .and_then(|(_, o)| owner.get(&o).copied())
    };
    let mut out = Vec::new();
    for (w, &(i, j)) in walls.iter().enumerate() {
        let (si, sj) = (&segs[i], &segs[j]);
        let u = [si.b[0] - si.a[0], si.b[1] - si.a[1]];
        let along = |p: [f64; 2]| p[0] * u[0] + p[1] * u[1];
        // Each face's ends, ordered along the strip axis: [low end, high end].
        let ends = |s: &RawSeg| if along(s.a) <= along(s.b) { [(s.a, s.b), (s.b, s.a)] } else { [(s.b, s.a), (s.a, s.b)] };
        let (ei, ej) = (ends(si), ends(sj));
        for side in 0..2 {
            let (via_i, via_j) = (landing(i, ei[side].0, ei[side].1), landing(j, ej[side].0, ej[side].1));
            if let Some(a) = via_i.filter(|&a| via_j == Some(a) && a != w) {
                out.push((w, a));
            }
        }
    }
    out
}

/// Bounding boxes of the column bodies wall strips may stop against: each group of
/// touching column-layer segments, each obstacle ring, and, on plans without column layers,
/// each closed outline of non-wall-face candidates whose footprint lies in the obstacle
/// island band (a column drawn on layer `0` wider than any wall, so its sides never pair).
/// An open stroke group (a symbol cross) or a room-sized outline is no body.
fn column_bodies(segs: &[RawSeg], faces: &HashSet<usize>, jn: StripJoin, columns: ColumnMedia<'_>) -> Vec<[f64; 4]> {
    let mut bodies = Vec::new();
    let col_ends: Vec<([f64; 2], [f64; 2])> = columns.col_segs.iter().map(|&(a, b, _)| (a, b)).collect();
    for (group, _) in endpoint_groups(&col_ends, jn.snap) {
        bodies.push(bbox(group.iter().flat_map(|&g| [col_ends[g].0, col_ends[g].1])));
    }
    for ring in columns.islands {
        if !ring.is_empty() {
            bodies.push(bbox(ring.iter().copied()));
        }
    }
    let others: Vec<usize> = (0..segs.len()).filter(|k| !faces.contains(k) && !segs[*k].curved_wall).collect();
    let other_ends: Vec<([f64; 2], [f64; 2])> = others.iter().map(|&k| (segs[k].a, segs[k].b)).collect();
    let (min_area, max_area) = jn.island_area;
    for (group, closed) in endpoint_groups(&other_ends, jn.snap) {
        if !closed || group.len() < 3 {
            continue;
        }
        let r = bbox(group.iter().flat_map(|&g| [other_ends[g].0, other_ends[g].1]));
        let area = (r[2] - r[0]) * (r[3] - r[1]);
        if area >= min_area && area <= max_area {
            bodies.push(r);
        }
    }
    bodies
}

fn bbox(pts: impl IntoIterator<Item = [f64; 2]>) -> [f64; 4] {
    pts.into_iter().fold([f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY], |r, p| {
        [r[0].min(p[0]), r[1].min(p[1]), r[2].max(p[0]), r[3].max(p[1])]
    })
}

/// Groups segments whose endpoints meet within `snap`; a group is closed when every one of
/// its endpoints meets an endpoint of another segment of the group.
fn endpoint_groups(ends: &[([f64; 2], [f64; 2])], snap: f64) -> Vec<(Vec<usize>, bool)> {
    let snap = snap.max(0.0);
    let tree: RTree<GeomWithData<[f64; 2], usize>> =
        RTree::bulk_load(ends.iter().enumerate().flat_map(|(s, &(a, b))| [GeomWithData::new(a, s), GeomWithData::new(b, s)]).collect());
    let mut parent: Vec<usize> = (0..ends.len()).collect();
    let mut dangling = vec![false; ends.len()];
    for (s, &(a, b)) in ends.iter().enumerate() {
        for p in [a, b] {
            let env = AABB::from_corners([p[0] - snap, p[1] - snap], [p[0] + snap, p[1] + snap]);
            let mut met = false;
            for nb in tree.locate_in_envelope_intersecting(env) {
                let q = *nb.geom();
                if nb.data != s && (q[0] - p[0]).hypot(q[1] - p[1]) <= snap {
                    met = true;
                    join(&mut parent, s, nb.data);
                }
            }
            dangling[s] |= !met;
        }
    }
    let mut groups: HashMap<usize, (Vec<usize>, bool)> = HashMap::new();
    for s in 0..ends.len() {
        let g = groups.entry(root(&mut parent, s)).or_insert_with(|| (Vec::new(), true));
        g.0.push(s);
        g.1 &= !dangling[s];
    }
    let mut out: Vec<(Vec<usize>, bool)> = groups.into_values().collect();
    out.sort_by_key(|g| g.0[0]);
    out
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

/// The doorway rules single-line closure bridges with, all in drawing units.
#[derive(Debug, Clone, Copy)]
pub(super) struct Doorway {
    pub snap: f64,
    pub g_min: f64,
    pub g_max: f64,
    pub cos_face: f64,
}

/// Drops free-floating strokes from single-line wall candidates.
///
/// A stroke that touches no other candidate at either end and is shorter than the
/// narrowest doorway (`g_min`) encloses nothing by itself: on a layer-0 plan it is the
/// signature of an exploded symbol's strokes (the arms of a smoke detector cross). Two
/// kinds of floating stroke stay walls:
///
/// - strokes on an explicit wall layer, which the drafter declared as walls;
/// - doorway piers: a pier between two openings floats too, but it sits on a wall line
///   between doorways. See [`doorway_piers`].
pub(super) fn drop_floating_strokes(segs: &[RawSeg], sl: &[usize], door: Doorway) -> Vec<usize> {
    let tree = seg_tree(segs, sl, door.snap);
    let touches = |k: usize, pt: [f64; 2]| {
        tree.locate_in_envelope_intersecting(AABB::from_point(pt))
            .any(|nb| nb.data != k && dist_pt_seg(pt, segs[nb.data].a, segs[nb.data].b) <= door.snap)
    };
    let floating: HashSet<usize> = sl
        .iter()
        .copied()
        .filter(|&k| {
            let s = &segs[k];
            !s.is_wall_layer
                && (s.b[0] - s.a[0]).hypot(s.b[1] - s.a[1]) < door.g_min
                && !touches(k, s.a)
                && !touches(k, s.b)
        })
        .collect();
    if floating.is_empty() {
        return sl.to_vec();
    }
    let piers = doorway_piers(segs, sl, &floating, door);
    sl.iter().copied().filter(|k| !floating.contains(k) || piers.contains(k)).collect()
}

/// The floating strokes that are doorway piers.
///
/// Each end of a floating stroke is tested on its own, with the tests
/// `single_line_door_bridges` bridges doorways with, against walls only (a candidate that is
/// not floating, or is itself a pier), never through that function's greedy one-bridge-per-
/// end pairing: a symbol stroke nearer to a wall end must not take the wall end's doorway
/// away from the pier.
///
/// - An end *faces a wall end* when it and a free wall end face each other across a doorway
///   (pass 1).
/// - An end *meets a wall* when its ray lands on a wall across a doorway (pass 2), as at a
///   corner doorway.
///
/// A stroke is a pier when one end faces a wall end and the other end faces a wall end or
/// meets a wall, so a pier stays on a wall line; a stroke whose ends only meet walls (a
/// symbol arm across a corridor) is no pier. The test repeats until stable, so a run of
/// piers between doorways stays, while a row of symbols facing each other peels away from
/// its free ends. Last, a group of piers facing one another must face the end of a real
/// wall somewhere: two symbols that only lean on each other and on wall faces are no run.
fn doorway_piers(segs: &[RawSeg], sl: &[usize], floating: &HashSet<usize>, door: Doorway) -> HashSet<usize> {
    let ctx = PierTests::new(segs, sl, door);
    let mut own_ends: HashMap<usize, Vec<([f64; 2], [f64; 2])>> = HashMap::new();
    for &(k, p, d) in &ctx.free_ends {
        if floating.contains(&k) {
            own_ends.entry(k).or_default().push((p, d));
        }
    }
    // Floating strokes touch nothing, so both ends of one are free unless it is too short.
    let mut piers: HashSet<usize> = own_ends.iter().filter(|(_, e)| e.len() == 2).map(|(&k, _)| k).collect();
    loop {
        let is_wall = |x: usize| !floating.contains(&x) || piers.contains(&x);
        let lost: Vec<usize> = piers
            .iter()
            .copied()
            .filter(|&k| {
                let [(pa, da), (pb, db)] = [own_ends[&k][0], own_ends[&k][1]];
                let fa = ctx.faced_by(k, pa, da, &is_wall).iter().any(|&x| is_wall(x));
                let fb = ctx.faced_by(k, pb, db, &is_wall).iter().any(|&x| is_wall(x));
                !((fa && (fb || ctx.meets_wall(k, pb, db, &is_wall))) || (fb && ctx.meets_wall(k, pa, da, &is_wall)))
            })
            .collect();
        if lost.is_empty() {
            break;
        }
        for k in lost {
            piers.remove(&k);
        }
    }
    let is_wall = |x: usize| !floating.contains(&x) || piers.contains(&x);
    let mut next: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut anchored: Vec<usize> = Vec::new();
    for &k in &piers {
        let faced: Vec<usize> = own_ends[&k].iter().flat_map(|&(p, d)| ctx.faced_by(k, p, d, &is_wall)).collect();
        if faced.iter().any(|x| !floating.contains(x)) {
            anchored.push(k);
        }
        next.insert(k, faced.into_iter().filter(|x| piers.contains(x)).collect());
    }
    let mut kept: HashSet<usize> = anchored.iter().copied().collect();
    while let Some(k) = anchored.pop() {
        for &x in next.get(&k).map_or(&[][..], Vec::as_slice) {
            if kept.insert(x) {
                anchored.push(x);
            }
        }
    }
    kept
}

/// The pass-1 and pass-2 doorway tests of `single_line_door_bridges`, asked per end.
struct PierTests<'a> {
    segs: &'a [RawSeg],
    door: Doorway,
    snap: f64,
    g_lo: f64,
    sl_tree: SegTree,
    free_ends: Vec<(usize, [f64; 2], [f64; 2])>,
    end_tree: RTree<GeomWithData<[f64; 2], usize>>,
}

impl<'a> PierTests<'a> {
    fn new(segs: &'a [RawSeg], sl: &[usize], door: Doorway) -> Self {
        let snap = door.snap.max(1e-9);
        let sl_tree = single_line_seg_tree(segs, sl);
        let free_ends = single_line_free_ends(segs, sl, &sl_tree, snap);
        let end_tree =
            RTree::bulk_load(free_ends.iter().enumerate().map(|(e, &(_, p, _))| GeomWithData::new(p, e)).collect());
        Self { segs, door, snap, g_lo: door.g_min * SL_DOOR_GAP_MIN_FACTOR, sl_tree, free_ends, end_tree }
    }

    /// Owners of the free ends the end `p` (outward `d`) of stroke `k` faces across a doorway
    /// that crosses no wall.
    fn faced_by(&self, k: usize, p: [f64; 2], d: [f64; 2], is_wall: &dyn Fn(usize) -> bool) -> Vec<usize> {
        let g = self.door.g_max;
        let env = AABB::from_corners([p[0] - g, p[1] - g], [p[0] + g, p[1] + g]);
        let mut out: Vec<usize> = self
            .end_tree
            .locate_in_envelope_intersecting(env)
            .filter_map(|nb| {
                let (x, q, dq) = self.free_ends[nb.data];
                (x != k
                    && sl_ends_face(p, d, q, dq, self.g_lo, g, self.door.cos_face).is_some()
                    && !sl_bridge_crosses_wall(self.segs, &self.sl_tree, self.snap, p, q, |o| o == k || o == x || !is_wall(o)))
                .then_some(x)
            })
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Whether the ray from the end `p` (outward `d`) of stroke `k` lands on a wall across a
    /// doorway, the nearest wall on the ray, crossing no other wall on the way.
    fn meets_wall(&self, k: usize, p: [f64; 2], d: [f64; 2], is_wall: &dyn Fn(usize) -> bool) -> bool {
        let g = self.door.g_max;
        let r1 = [p[0] + d[0] * g, p[1] + d[1] * g];
        let pad = self.snap * 2.0;
        let env = AABB::from_corners(
            [p[0].min(r1[0]) - pad, p[1].min(r1[1]) - pad],
            [p[0].max(r1[0]) + pad, p[1].max(r1[1]) + pad],
        );
        self.sl_tree
            .locate_in_envelope_intersecting(env)
            .filter(|nb| nb.data != k && is_wall(nb.data))
            .filter_map(|nb| sl_ray_hit(p, d, &self.segs[nb.data], self.g_lo, g).map(|(t, hit)| (t, nb.data, hit)))
            .min_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)))
            .is_some_and(|(_, x, hit)| {
                !sl_bridge_crosses_wall(self.segs, &self.sl_tree, self.snap, p, hit, |o| o == k || o == x || !is_wall(o))
            })
    }
}

/// Records when a plan that names rooms closes none, so an empty result is never silent.
pub(super) fn note_unclosed_named_plan(
    degradation: &mut cad_kernel::DegradationMeta,
    rooms: &[VirtualRoom],
    texts: &[RoomText],
    wall_pairs: usize,
) {
    let labels = texts.iter().filter(|t| names_room_for_plan_evidence(&t.text)).count();
    if rooms.is_empty() && labels > 0 {
        degradation.push(format!("virtual_rooms_named_plan_closed_no_room(labels={labels},wall_pairs={wall_pairs})"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domains::aec_rooms_bridges::single_line_door_bridges;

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

    /// Default rule pack in mm: snap 9, drafting gap 175 (collinear pocket 1.7x), column
    /// reach 100, obstacle islands 0.02..=4 m2, doorways 500..=2600 (from 425 as bridged).
    const JOIN: StripJoin = StripJoin {
        snap: 9.0,
        drafting_gap: 175.0,
        collinear_pocket: 175.0 * PARALLEL_POCKET_FACTOR,
        col_reach: 100.0,
        island_area: (20_000.0, 4_000_000.0),
        doorway: (500.0 * SL_DOOR_GAP_MIN_FACTOR, 2600.0),
    };

    #[test]
    fn step2_join_takes_the_single_line_doorway_range() {
        let jn = StripJoin::step2(9.0, 175.0, 100.0, (20_000.0, 4_000_000.0), (500.0, 2600.0));
        assert_eq!(jn.doorway, JOIN.doorway);
        assert_eq!(jn.collinear_pocket, JOIN.collinear_pocket);
    }

    /// A 4000 x 3000 room, walls `w` thick on layer 0, with a `door` wide doorway at the
    /// bottom-left and the top-right corner: the walls fall into two L-shaped runs (left +
    /// top, bottom + right) of two strips each that touch nowhere. Faces only, as Step 1
    /// pairs them; the 240 mm jamb caps pair with nothing.
    fn room_with_diagonal_corner_doors(w: f64, door: f64) -> (Vec<RawSeg>, Vec<PairSpan>) {
        let (x1, y1) = (4000.0, 3000.0);
        let segs = vec![
            seg([-w, -w], [-w, y1 + w]),           // 0 left, outer
            seg([0.0, -w], [0.0, y1]),             // 1 left, inner
            seg([-w, y1 + w], [x1 - door, y1 + w]), // 2 top, outer
            seg([0.0, y1], [x1 - door, y1]),       // 3 top, inner
            seg([door, -w], [x1 + w, -w]),         // 4 bottom, outer
            seg([door, 0.0], [x1, 0.0]),           // 5 bottom, inner
            seg([x1 + w, -w], [x1 + w, y1 + w]),   // 6 right, outer
            seg([x1, 0.0], [x1, y1 + w]),          // 7 right, inner
        ];
        let pairs: Vec<PairSpan> = (0..4).map(|k| span(&segs, 2 * k, 2 * k + 1)).collect();
        (segs, pairs)
    }

    #[test]
    fn room_split_by_doorways_at_opposite_corners_is_one_network() {
        for (w, door) in [(120.0, 900.0), (240.0, 900.0), (240.0, 1500.0), (240.0, 500.0), (370.0, 2400.0)] {
            let (segs, pairs) = room_with_diagonal_corner_doors(w, door);
            assert!(evidence(&segs, &pairs), "w={w} door={door}");
        }
    }

    #[test]
    fn corner_gap_outside_the_doorway_range_joins_nothing() {
        // 3000 is wider than any doorway (g_max 2600), and 300 sits between the T-junction
        // gap (175) and the narrowest bridged doorway (425): both L-shaped runs stay apart.
        for door in [300.0, 3000.0] {
            let (segs, pairs) = room_with_diagonal_corner_doors(240.0, door);
            assert!(!evidence(&segs, &pairs), "door={door}");
        }
    }

    #[test]
    fn isolated_outlines_a_doorway_from_each_other_stay_isolated() {
        // A 2400 x 450 counter whose ends stop 900 short of two 450-deep vertical counters:
        // both faces of each end land on the same outline across a doorway's width, but no
        // outline is a wall run turning a corner, so three isolated outlines stay three.
        let segs = vec![
            seg([0.0, 0.0], [2400.0, 0.0]),
            seg([0.0, 450.0], [2400.0, 450.0]),
            seg([3300.0, -1000.0], [3300.0, 3000.0]),
            seg([3750.0, -1000.0], [3750.0, 3000.0]),
            seg([-900.0, -1000.0], [-900.0, 3000.0]),
            seg([-1350.0, -1000.0], [-1350.0, 3000.0]),
        ];
        let pairs = vec![span(&segs, 0, 1), span(&segs, 2, 3), span(&segs, 4, 5)];
        assert!(!evidence(&segs, &pairs));
    }

    const NO_COLUMNS: ColumnMedia<'static> = ColumnMedia { col_segs: &[], islands: &[] };

    fn evidence(segs: &[RawSeg], pairs: &[PairSpan]) -> bool {
        double_line_plan_evidence(segs, pairs, JOIN, NO_COLUMNS)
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
            assert!(evidence(&segs, &pairs), "w={w}");
        }
    }

    #[test]
    fn wall_layer_pair_is_plan_evidence_on_its_own() {
        let mut segs = vec![seg([0.0, 0.0], [3000.0, 0.0]), seg([0.0, 200.0], [3000.0, 200.0])];
        for s in &mut segs {
            s.is_wall_layer = true;
        }
        let pairs = vec![span(&segs, 0, 1)];
        assert!(evidence(&segs, &pairs));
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
        assert!(!evidence(&segs, &pairs));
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
        assert!(!evidence(&segs, &pairs));
    }

    #[test]
    fn two_joined_strips_are_not_yet_an_enclosure_but_three_are() {
        let (segs, pairs) = double_line_room(240.0);
        assert!(!evidence(&segs, &pairs[..2]));
        assert!(evidence(&segs, &pairs[..3]));
    }

    /// Infill walls 240 thick on a 6 m grid, broken at every `c` x `c` column: each wall run
    /// stops at the column faces, so no two strips touch. Returns the wall faces and their
    /// pairs, and the column outlines.
    fn framed_plan(nx: usize, ny: usize, c: f64) -> (Vec<RawSeg>, Vec<PairSpan>, Vec<([f64; 2], [f64; 2])>) {
        let (bay, t, h) = (6000.0, 240.0, c / 2.0);
        let mut segs = Vec::new();
        let mut pairs = Vec::new();
        for j in 0..=ny {
            for i in 0..nx {
                let (x0, x1, y) = (i as f64 * bay + h, (i + 1) as f64 * bay - h, j as f64 * bay);
                segs.push(seg([x0, y - t / 2.0], [x1, y - t / 2.0]));
                segs.push(seg([x0, y + t / 2.0], [x1, y + t / 2.0]));
                pairs.push(span(&segs, segs.len() - 2, segs.len() - 1));
            }
        }
        for i in 0..=nx {
            for j in 0..ny {
                let (y0, y1, x) = (j as f64 * bay + h, (j + 1) as f64 * bay - h, i as f64 * bay);
                segs.push(seg([x - t / 2.0, y0], [x - t / 2.0, y1]));
                segs.push(seg([x + t / 2.0, y0], [x + t / 2.0, y1]));
                pairs.push(span(&segs, segs.len() - 2, segs.len() - 1));
            }
        }
        let mut columns = Vec::new();
        for i in 0..=nx {
            for j in 0..=ny {
                let (cx, cy) = (i as f64 * bay, j as f64 * bay);
                let p = [[cx - h, cy - h], [cx + h, cy - h], [cx + h, cy + h], [cx - h, cy + h]];
                for e in 0..4 {
                    columns.push((p[e], p[(e + 1) % 4]));
                }
            }
        }
        (segs, pairs, columns)
    }

    #[test]
    fn infill_walls_broken_at_column_layer_columns_are_one_network() {
        // Reviewer case: column outlines live in `col_segs`, not among the candidates, so the
        // strips only meet through the columns. Without them every strip is an island.
        // (A 400 mm column leaves its wall ends within Step 2's drafting gap of each other.)
        for c in [600.0, 800.0] {
            for (nx, ny) in [(2, 1), (3, 2)] {
                let (segs, pairs, cols) = framed_plan(nx, ny, c);
                assert!(!evidence(&segs, &pairs), "c={c} {nx}x{ny}: strips alone stay isolated");
                let col_segs: Vec<ObstacleSegment> = cols.iter().map(|&(a, b)| (a, b, None)).collect();
                let on_layer = ColumnMedia { col_segs: &col_segs, islands: &[] };
                assert!(double_line_plan_evidence(&segs, &pairs, JOIN, on_layer), "c={c} {nx}x{ny}: col_segs");
                let rings: Vec<Vec<[f64; 2]>> = cols.chunks(4).map(|q| q.iter().map(|e| e.0).collect()).collect();
                let rings: Vec<&[[f64; 2]]> = rings.iter().map(Vec::as_slice).collect();
                let filled = ColumnMedia { col_segs: &[], islands: &rings };
                assert!(double_line_plan_evidence(&segs, &pairs, JOIN, filled), "c={c} {nx}x{ny}: solid fills");
            }
        }
    }

    #[test]
    fn infill_walls_broken_at_layer0_columns_are_one_network() {
        // No column layer: the 600 and 800 mm columns are closed layer-0 outlines wider than
        // any wall, so their sides never pair and only their closed footprint joins the walls.
        for c in [600.0, 800.0] {
            let (mut segs, pairs, cols) = framed_plan(2, 1, c);
            segs.extend(cols.iter().map(|&(a, b)| seg(a, b)));
            assert!(evidence(&segs, &pairs), "c={c}");
        }
    }

    #[test]
    fn open_strokes_or_room_sized_outlines_at_the_columns_join_nothing() {
        // A symbol cross in place of each column is an open group, no body.
        let (mut segs, pairs, _) = framed_plan(2, 1, 600.0);
        for (cx, cy) in [(0.0, 0.0), (6000.0, 0.0), (12000.0, 0.0), (0.0, 6000.0), (6000.0, 6000.0), (12000.0, 6000.0)] {
            segs.push(seg([cx - 300.0, cy], [cx + 300.0, cy]));
            segs.push(seg([cx, cy - 300.0], [cx, cy + 300.0]));
        }
        assert!(!evidence(&segs, &pairs));
        // A closed 2.5 m square around each column is past the obstacle island band.
        let (mut segs, pairs, _) = framed_plan(2, 1, 600.0);
        for (cx, cy) in [(0.0, 0.0), (6000.0, 0.0), (12000.0, 0.0), (0.0, 6000.0), (6000.0, 6000.0), (12000.0, 6000.0)] {
            let p = [[cx - 1250.0, cy - 1250.0], [cx + 1250.0, cy - 1250.0], [cx + 1250.0, cy + 1250.0], [cx - 1250.0, cy + 1250.0]];
            segs.extend((0..4).map(|e| seg(p[e], p[(e + 1) % 4])));
        }
        assert!(!evidence(&segs, &pairs));
    }

    /// Three 240 mm strips: `a` along y, `b` continuing `a` after a collinear `pocket`, and
    /// `c` running up from `b`'s far end, `t_gap` short of `b`'s inner face.
    fn three_strips(pocket: f64, t_gap: f64) -> (Vec<RawSeg>, Vec<PairSpan>) {
        let x1 = 3000.0 + pocket;
        let segs = vec![
            seg([0.0, 0.0], [3000.0, 0.0]),
            seg([0.0, 240.0], [3000.0, 240.0]),
            seg([x1, 0.0], [x1 + 3000.0, 0.0]),
            seg([x1, 240.0], [x1 + 3000.0, 240.0]),
            seg([x1 + 2760.0, 240.0 + t_gap], [x1 + 2760.0, 3000.0]),
            seg([x1 + 3000.0, 240.0 + t_gap], [x1 + 3000.0, 3000.0]),
        ];
        let pairs = vec![span(&segs, 0, 1), span(&segs, 2, 3), span(&segs, 4, 5)];
        (segs, pairs)
    }

    #[test]
    fn strips_join_across_step2_pockets_but_not_beyond_them() {
        // Collinear drafting pocket of 250 (Step 2 bridges up to 1.7 x 175 with a parallel
        // match) and a T-junction stopping 150 short (Step 2 bridges up to 175 outright).
        let (segs, pairs) = three_strips(250.0, 0.0);
        assert!(evidence(&segs, &pairs), "collinear pocket 250");
        let (segs, pairs) = three_strips(0.0, 150.0);
        assert!(evidence(&segs, &pairs), "T-junction gap 150");
        // Past both bounds the strips stay apart.
        let (segs, pairs) = three_strips(400.0, 0.0);
        assert!(!evidence(&segs, &pairs), "collinear gap 400");
        let (segs, pairs) = three_strips(0.0, 350.0);
        assert!(!evidence(&segs, &pairs), "T-junction gap 350");
        // A parallel run 100 off the line, its ends 269 away, is no collinear pocket.
        let (mut segs, pairs) = three_strips(250.0, 0.0);
        for s in &mut segs[2..4] {
            s.a[1] += 100.0;
            s.b[1] += 100.0;
        }
        for s in &mut segs[4..6] {
            s.a[1] += 100.0;
        }
        assert!(!evidence(&segs, &pairs), "offset run");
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
        assert_eq!(drop_floating_strokes(&segs, &sl, door(500.0, 2600.0)), vec![0, 1, 2, 3, 6, 7]);
    }

    /// Default rule pack: 500 mm narrowest doorway, 2600 mm widest, 15 degree facing cone.
    fn door(g_min: f64, g_max: f64) -> Doorway {
        Doorway { snap: 10.0, g_min, g_max, cos_face: 15.0_f64.to_radians().cos() }
    }

    /// 10 m x 8 m single-line hall whose bottom wall is the runs `bottom` along y = 0.
    fn hall_with_bottom(bottom: &[(f64, f64)]) -> Vec<RawSeg> {
        let mut segs = vec![
            seg([10000.0, 0.0], [10000.0, 8000.0]),
            seg([10000.0, 8000.0], [0.0, 8000.0]),
            seg([0.0, 8000.0], [0.0, 0.0]),
        ];
        segs.extend(bottom.iter().map(|&(x0, x1)| seg([x0, 0.0], [x1, 0.0])));
        segs
    }

    fn kept(segs: &[RawSeg], door: Doorway) -> Vec<usize> {
        let sl: Vec<usize> = (0..segs.len()).collect();
        drop_floating_strokes(segs, &sl, door)
    }

    #[test]
    fn pier_between_two_doorways_stays_a_wall_under_default_and_industrial_rules() {
        // Default: door 1500 / pier 400 / door 1500. Without the pier the wall ends are
        // 3400 apart, wider than any doorway, and the hall cannot close.
        let segs = hall_with_bottom(&[(0.0, 3000.0), (4500.0, 4900.0), (6400.0, 10000.0)]);
        assert_eq!(kept(&segs, door(500.0, 2600.0)), vec![0, 1, 2, 3, 4, 5]);
        // Industrial: door 3000 / pier 1000 / door 3000, pier far shorter than g_min 2500.
        let segs = hall_with_bottom(&[(0.0, 1000.0), (4000.0, 5000.0), (8000.0, 10000.0)]);
        assert_eq!(kept(&segs, door(2500.0, 6000.0)), vec![0, 1, 2, 3, 4, 5]);
        // Doorways at the narrow (430) and wide (2600) ends of the band still make a pier.
        let segs = hall_with_bottom(&[(0.0, 3000.0), (3430.0, 3830.0), (6430.0, 10000.0)]);
        assert_eq!(kept(&segs, door(500.0, 2600.0)), vec![0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn run_of_piers_anchored_to_walls_stays_but_a_row_of_facing_symbols_peels_away() {
        // door / pier / door / pier / door between two wall ends.
        let segs = hall_with_bottom(&[
            (0.0, 2000.0),
            (3000.0, 3400.0),
            (4400.0, 4800.0),
            (5800.0, 10000.0),
        ]);
        assert_eq!(kept(&segs, door(500.0, 2600.0)), vec![0, 1, 2, 3, 4, 5, 6]);
        // Three 300 mm symbol arms 2 m apart in the hall: the middle one faces both
        // neighbours across a doorway width, but the row reaches no wall.
        let mut segs = hall_with_bottom(&[(0.0, 10000.0)]);
        for x in [2000.0, 4300.0, 6600.0] {
            segs.push(seg([x - 150.0, 4000.0], [x + 150.0, 4000.0]));
        }
        assert_eq!(kept(&segs, door(500.0, 2600.0)), vec![0, 1, 2, 3]);
    }

    #[test]
    fn stroke_facing_a_doorway_on_one_side_only_is_no_pier() {
        // The far side is 4100 away, wider than any doorway: one bridge is not a pier.
        let segs = hall_with_bottom(&[(0.0, 3000.0), (4500.0, 4900.0), (9000.0, 10000.0)]);
        assert_eq!(kept(&segs, door(500.0, 2600.0)), vec![0, 1, 2, 3, 5]);
        // Same stroke 1 m inside the hall, off the wall line: a ray-cast into a wall face
        // lands inside the wall, not on a wall end, so it is no doorway.
        let mut segs = hall_with_bottom(&[(0.0, 3000.0), (6400.0, 10000.0)]);
        segs.push(seg([4500.0, 1000.0], [4900.0, 1000.0]));
        assert_eq!(kept(&segs, door(500.0, 2600.0)), vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn symbol_strokes_still_leave_under_industrial_rules() {
        let mut segs = hall_with_bottom(&[(0.0, 10000.0)]);
        segs.push(seg([1850.0, 2000.0], [2150.0, 2000.0]));
        segs.push(seg([2000.0, 1850.0], [2000.0, 2150.0]));
        assert_eq!(kept(&segs, door(2500.0, 6000.0)), vec![0, 1, 2, 3]);
    }

    #[test]
    fn floating_stroke_on_an_explicit_wall_layer_stays() {
        let mut segs = hall_with_bottom(&[(0.0, 10000.0)]);
        let mut stub = seg([4000.0, 3000.0], [4400.0, 3000.0]);
        stub.is_wall_layer = true;
        segs.push(stub);
        assert_eq!(kept(&segs, door(500.0, 2600.0)), vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn symbol_taking_a_wall_end_doorway_does_not_drop_the_pier() {
        // door 1500 / pier 400 / door 1500. A symbol stroke S1 sits 503 from the left wall
        // end and a tilted stroke S2 faces it: the greedy bridging pairs S1 with the wall end
        // and with S2, so the pier's left end got no bridge and the pier was dropped.
        let mut segs = hall_with_bottom(&[(0.0, 3000.0), (4500.0, 4900.0), (6400.0, 10000.0)]);
        segs.push(seg([3500.0, 60.0], [3700.0, 60.0]));
        let tilt = 20.0_f64.to_radians();
        segs.push(seg([4200.0, 130.0], [4200.0 + 200.0 * tilt.cos(), 130.0 + 200.0 * tilt.sin()]));
        let mut bridges = Vec::new();
        let sl: Vec<usize> = (0..segs.len()).collect();
        let d = door(500.0, 2600.0);
        single_line_door_bridges(&segs, &sl, d.snap, d.g_min, d.g_max, d.cos_face, &mut bridges);
        assert!(!bridges.iter().any(|&(a, b)| [a, b].contains(&[3000.0, 0.0]) && [a, b].contains(&[4500.0, 0.0])));
        let kept = kept(&segs, d);
        assert!(kept.contains(&4), "pier: {kept:?}");
        assert!(!kept.contains(&7), "tilted symbol: {kept:?}");
    }

    #[test]
    fn pier_beside_a_corner_doorway_stays() {
        // door 1500 / pier 400 / corner doorway 1500 to a cross wall that runs on past the
        // corner: the pier's right end meets that wall mid-run, not at an end.
        let segs = vec![
            seg([6400.0, -3000.0], [6400.0, 8000.0]),
            seg([6400.0, 8000.0], [0.0, 8000.0]),
            seg([0.0, 8000.0], [0.0, 0.0]),
            seg([0.0, 0.0], [3000.0, 0.0]),
            seg([4500.0, 0.0], [4900.0, 0.0]),
        ];
        assert_eq!(kept(&segs, door(500.0, 2600.0)), vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn strokes_that_only_meet_wall_faces_are_no_piers() {
        // A 4 m x 2.4 m corridor. A symbol arm across it meets both long walls; two arms along
        // it face each other and each meets an end wall. None faces a wall end.
        let corridor = || {
            vec![
                seg([0.0, 0.0], [4000.0, 0.0]),
                seg([4000.0, 0.0], [4000.0, 2400.0]),
                seg([4000.0, 2400.0], [0.0, 2400.0]),
                seg([0.0, 2400.0], [0.0, 0.0]),
            ]
        };
        let mut across = corridor();
        across.push(seg([2000.0, 1050.0], [2000.0, 1350.0]));
        assert_eq!(kept(&across, door(500.0, 2600.0)), vec![0, 1, 2, 3]);
        let mut along = corridor();
        along.push(seg([850.0, 1200.0], [1150.0, 1200.0]));
        along.push(seg([2850.0, 1200.0], [3150.0, 1200.0]));
        assert_eq!(kept(&along, door(500.0, 2600.0)), vec![0, 1, 2, 3]);
    }
}
