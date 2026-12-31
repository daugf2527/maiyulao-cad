//! Recover narrow faces before a sampled chord can hide both line crossings.
use super::super::{mixed_faces, open_poly_intervals, polygonize, spatial::Geometry};
use super::{curve, tangent_sine, NormalizedScene, OpenSeg, MIN_CROSSING_SINE};
use curvo::prelude::{NurbsCurve2D, Split};
use nalgebra::Point2;
use rstar::{Envelope, AABB};
use std::collections::BTreeMap;

type Point = (f64, f64);
type Cut = (f64, Point);
const CHORD_BUDGET: usize = 4096;
const MAX_CONTACT_CHORDS: usize = CHORD_BUDGET / 8;

// A fold outside the face does not invalidate an ordered projection between
// its crossings. Curvo preserves the original parameter domain when trimming.
fn ordered_between(c: &super::Curve, d: nalgebra::Vector2<f64>, lo: f64, hi: f64) -> bool {
    let ordered = |curve: &super::Curve| {
        let mut direction = None;
        curve.control_points().windows(2).all(|pair| {
            let p = |i: usize| pair[i].xy() / pair[i].z;
            let step = (p(1) - p(0)).dot(&d);
            step.is_finite() && step != 0. && *direction.get_or_insert(step > 0.) == (step > 0.)
        })
    };
    if ordered(c) {
        return true;
    }
    let piece = if lo == 0. {
        c.try_split(hi).ok().map(|pair| pair.0)
    } else if hi == 1. {
        c.try_split(lo).ok().map(|pair| pair.1)
    } else {
        c.try_split(lo)
            .and_then(|(_, right)| right.try_split(hi))
            .ok()
            .map(|pair| pair.0)
    };
    piece.is_some_and(|middle| middle.knots_domain() == (lo, hi) && ordered(&middle))
}

#[derive(Clone, Copy)]
struct Crossing {
    span: usize,
    hit: (f64, f64),
    eps: f64,
    origin: [f64; 2],
}

#[derive(Default)]
struct Plan {
    cuts: BTreeMap<usize, Vec<Cut>>,
    vertices: BTreeMap<usize, Point>,
    covered: Vec<(f64, f64)>,
    partners: Vec<(usize, f64, Point)>,
}

struct ContactSource<'a> {
    source: [usize; 3],
    map: &'a crate::curves::SplineMap,
    indices: &'a std::ops::Range<usize>,
    segs: &'a [&'a OpenSeg],
    line_id: usize,
}

struct ContactRange<'a> {
    divider: bool,
    span: usize,
    curve: &'a super::Curve,
    segment: &'a super::Curve,
    origin: [f64; 2],
    eps: f64,
    hits: &'a [(f64, f64)],
    interval: [f64; 2],
}

impl ContactSource<'_> {
    // A single hit can divide an otherwise closed walk. Reject folds or a
    // second span touching the same support; those need the paired solver.
    fn divider(
        &self,
        range: &ContactRange<'_>,
        plans: &mut BTreeMap<usize, Plan>,
        budget: &mut usize,
    ) -> Result<f64, &'static str> {
        let map = self.map;
        if map.metric_error.is_some() || map.ends.last() != Some(&1.)
            || map.spans.first().is_none_or(|s| s.first_chord != 0)
            || map.spans.len() > MAX_CONTACT_CHORDS || map.ends.len() > *budget
        {
            return Err("unsupported_divider");
        }
        let line = range.segment;
        let a = line.point_at(0.);
        let d = line.point_at(1.) - a;
        let mut pieces = Vec::new();
        let mut tail = None;
        for (i, span) in map.spans.iter().enumerate() {
            let c = curve(span, range.origin, [0., 1.]).ok_or("unsupported_span")?;
            if i > 0 && (span.first_chord <= map.spans[i-1].first_chord
                || map.ends.get(span.first_chord - 1) != Some(&1.)
                || map.spans[i-1].domain[1] != span.domain[0]
                || tail.is_none_or(|p: Point2<f64>| (p - c.point_at(0.)).norm() > range.eps))
            {
                return Err("other_contact");
            }
            if i != range.span {
                let mut side = None;
                for p in c.control_points() {
                    let det = d.perp(&(p.xy() / p.z - a));
                    if !det.is_finite() || det.abs() <= range.eps*d.norm()
                        || *side.get_or_insert(det > 0.) != (det > 0.)
                    {
                        return Err("other_contact");
                    }
                }
            }
            tail = Some(c.point_at(1.));
            pieces.push(c);
        }
        let mut residual = 0.;
        for (i, c) in pieces.iter().enumerate() {
            let hit = i == range.span;
            let error = self.prepare(ContactRange {
                span: i, curve: c, hits: if hit { range.hits } else { &[] },
                divider: true, interval: [0., 1.], ..*range
            }, plans.entry(i).or_default(), budget)?;
            if hit {
                residual = error;
            }
        }
        Ok(residual)
    }

    fn prepare(
        &self,
        range: ContactRange<'_>,
        plan: &mut Plan,
        chord_budget: &mut usize,
    ) -> Result<f64, &'static str> {
        let ContactRange {
            divider,
            span: i,
            curve: c,
            segment,
            origin,
            eps,
            hits,
            interval: [lo, hi],
        } = range;
        // Complete intervening spans have no cuts but still require the
        // same chord verification, budget and integration as a joined pair.
        let paired = hits.len() <= 1;
        let [row, line, chord] = self.source;
        let map = self.map;
        let indices = self.indices;
        let segs = self.segs;
        let line_id = self.line_id;
        let span = &map.spans[i];
        let start = span.first_chord;
        let end = map
            .spans
            .get(i + 1)
            .map_or(map.ends.len(), |s| s.first_chord);
        let direction = segment.point_at(1.) - segment.point_at(0.);
        let ends = map.ends.get(start..end).ok_or("unverified_interval")?;
        let ordinal = |t| start + ends.partition_point(|&v| v < t);
        let first = ordinal(lo);
        let last = ordinal(hi);
        if last >= end || first > last {
            return Err("unverified_contact");
        }
        let controls = c.control_points();
        let weighted = controls.iter().any(|p| p.z != controls[0].z);
        // Require an uninterrupted set of original, unsplit chords.
        if paired || weighted || last - first > 1 {
            // A transverse divider can be perpendicular to the spline's
            // end-to-end chord. Check the whole span along its own chord,
            // not along the divider used for two-root lenses.
            let axis = if divider {
                c.point_at(1.) - c.point_at(0.)
            } else {
                direction
            };
            // Complete runs are capped as a whole by the shared chord
            // budget in divider(); the tighter per-lens cap is for pairs.
            if (last - first >= MAX_CONTACT_CHORDS && !divider)
                || controls.iter().any(|p| p.z < 0.125)
                || !ordered_between(c, axis, lo, hi)
            {
                return Err(if weighted {
                    "weighted_span_guard"
                } else {
                    "polynomial_span_guard"
                });
            }
            let Some(left) = chord_budget.checked_sub(last - first + 1) else {
                return Err("chord_budget");
            };
            *chord_budget = left;
        }
        let matches_first = |id: usize| segs[id].origin.is_some_and(|s| s.chord == [row, first]);
        let Some(base) = indices
            .start
            .checked_add(first)
            .filter(|&id| id < indices.end && matches_first(id))
            .or_else(|| indices.clone().find(|&id| matches_first(id)))
        else {
            return Err("unverified_contact");
        };
        let mut corrected = Vec::new();
        let verified = (first..=last).all(|k| {
            let id = base + (k - first);
            if id >= indices.end
                || !segs[id]
                    .origin
                    .is_some_and(|s| s.chord == [row, k] && s.interval == [0., 1.])
            {
                return false;
            }
            if k == last {
                return true;
            }
            let (x, y) = segs[id].b;
            let t = map.ends[k];
            if id + 1 >= indices.end
                || segs[id + 1].a != (x, y)
                || !(0. < t && t < 1.)
                || (k > start && map.ends[k - 1] >= t)
            {
                return false;
            }
            let p = c.point_at(t);
            let drift = (p.x - (x - origin[0])).hypot(p.y - (y - origin[1]));
            if drift <= eps + 8. * f64::EPSILON * x.abs().max(y.abs()) {
                return true;
            }
            // A flattened cubic's intermediate points may be off the
            // original curve. Re-evaluate only shared interior vertices.
            if !map.projected[k] || !drift.is_finite() || !(lo < t && t < hi) {
                return false;
            }
            corrected.push((id, (p.x + origin[0], p.y + origin[1])));
            true
        });
        if !verified {
            return Err("inconsistent_chords");
        }
        if divider {
            for (t, (x, y)) in [(0., segs[base].a), (1., segs[base + last - first].b)] {
                let p = c.point_at(t);
                let drift = (p.x - (x - origin[0])).hypot(p.y - (y - origin[1]));
                if !drift.is_finite() || drift > eps + 8. * f64::EPSILON * x.abs().max(y.abs()) {
                    return Err("unverified_endpoint");
                }
            }
        }
        let mut accepted = Vec::new();
        for &(u, t) in hits {
            let k = ordinal(t);
            let id = base + (k - first);
            let Some(range) = map.interval(k, [0., 1.]) else {
                break;
            };
            if !(range.local[0] < t && t <= range.local[1]) {
                break;
            }
            let point = segment.point_at(u);
            let residual = (point - c.point_at(t)).norm();
            if !residual.is_finite() || residual > eps {
                break;
            }
            let mut xy = (point.x + origin[0], point.y + origin[1]);
            let at_end = t == range.local[1];
            if at_end {
                let (x, y) = segs[id].b;
                if (x - xy.0).hypot(y - xy.1) > eps {
                    break;
                }
                xy = (x, y);
            }
            accepted.push((id, t, xy, residual, at_end));
        }
        if accepted.len() != hits.len() {
            return Err("unverified_interval");
        }
        let residual = accepted.iter().map(|x| x.3).fold(0., f64::max);
        if !paired {
            crate::cad_trace!("topo.line_spline_roots","row"=>row,"line"=>line,"chord"=>chord,
                "span"=>span.index,"hits"=>hits,"eps"=>eps,"domain"=>span.domain,
                "reprojected"=>corrected.len(),"max_residual"=>residual);
        }
        let Plan {
            cuts,
            vertices,
            covered,
            partners,
        } = plan;
        vertices.extend(corrected);
        for id in base..=base + (last - first) {
            cuts.entry(id).or_default();
        }
        covered.push((lo, hi));
        for ((id, t, point, _, at_end), (u, _)) in accepted.into_iter().zip(hits.iter().copied()) {
            if !at_end {
                cuts.entry(id).or_default().push((t, point));
            }
            partners.push((line_id, u, point));
        }
        Ok(residual)
    }
}

type SplitBatch = (Vec<(usize, Vec<OpenSeg>)>, Vec<(usize, f64, Point)>);

fn commit(
    row: usize,
    staged: Vec<SplitBatch>,
    result: &mut BTreeMap<usize, Vec<OpenSeg>>,
    line_cuts: &mut BTreeMap<usize, Vec<Cut>>,
) {
    for (parts, partners) in staged {
        crate::cad_trace!("topo.line_spline_split","row"=>row,"chords"=>parts.len());
        result.extend(parts);
        for (id, u, p) in partners {
            line_cuts.entry(id).or_default().push((u, p));
        }
    }
}

pub(in crate::scene_ir) fn line_contacts(
    scene: &NormalizedScene,
    segs: &[&OpenSeg],
    groups: &[Vec<usize>],
) -> BTreeMap<usize, Vec<OpenSeg>> {
    let mut result = BTreeMap::new();
    if !segs.iter().any(|s| {
        s.is_approx
            && s.origin.is_some_and(|o| {
                scene
                    .entities
                    .get(o.chord[0])
                    .is_some_and(|e| e.spline_map.is_some())
            })
    }) {
        return result;
    }
    let mut lines = rustc_hash::FxHashMap::<usize, std::ops::Range<usize>>::default();
    let mut line_cuts = BTreeMap::<usize, Vec<Cut>>::new();
    // Each selected row normally contributes a contiguous run of chords.
    // Keep one range per entity and resolve only actual hits within it.
    let mut rows = BTreeMap::<usize, std::ops::Range<usize>>::new();
    for (id, s) in segs.iter().enumerate() {
        let Some(o) = s.origin.filter(|o| o.interval == [0., 1.]) else {
            continue;
        };
        let [row, _] = o.chord;
        let Some(e) = scene.entities.get(row) else {
            continue;
        };
        if (e.etype == "LINE" && e.points.len() == 2)
            || matches!(e.etype.as_str(), "LWPOLYLINE" | "POLYLINE")
        {
            lines.entry(row).or_insert(id..id).end = id + 1;
        } else if e.spline_map.is_some() {
            rows.entry(row).or_insert(id..id).end = id + 1;
        }
    }
    if lines.is_empty() {
        super::lenses::recover(scene, segs, &rows, groups, &mut result);
        return result;
    }
    let mut remaining = 1_500_000usize;
    let mut edge_budget = 1_500_000usize;
    let mut budget = 16384usize;
    let mut filtered = 0usize;
    let mut chord_budget = CHORD_BUDGET;
    let mut pending = Vec::new();
    let mut join_counts = BTreeMap::new();
    'rows: for (&row, indices) in &rows {
        let entity = &scene.entities[row];
        let Some(map) = entity.spline_map.as_ref() else {
            continue;
        };
        if map.ends.len() + 1 != entity.points.len() {
            continue;
        }
        // Commit only after every span between the two hits is verified.
        let mut plans = BTreeMap::<usize, Plan>::new();
        let mut singles = BTreeMap::<usize, Crossing>::new();
        let mut joined = Vec::new();
        for (i, span) in map.spans.iter().enumerate() {
            let start = span.first_chord;
            let end = map
                .spans
                .get(i + 1)
                .map_or(map.ends.len(), |p| p.first_chord);
            if start >= end || end > map.ends.len() {
                continue;
            }
            let Some(Some(bounds)) = span.with_controls_xyw(|net| {
                if !(3..=4).contains(&net.len()) {
                    return None;
                }
                Some(AABB::from_points(
                    net.iter().filter_map(|p| p.first_chunk::<2>()),
                ))
            }) else {
                continue;
            };
            let mut local = None;
            'hits: for hit in scene.entity_rtree.locate_in_envelope_intersecting(bounds) {
                if remaining == 0 {
                    crate::cad_trace!("topo.line_spline_fallback","reason"=>"index_budget");
                    return BTreeMap::new();
                }
                remaining -= 1;
                if cad_kernel::request_ctx::request_cancelled() {
                    return BTreeMap::new();
                }
                let Some(ids) = lines.get(&hit.data) else {
                    continue;
                };
                let line = &scene.entities[hit.data];
                let mut plane = None;
                let mut slots = line
                    .curve_segments
                    .as_deref()
                    .map(|p| open_poly_intervals(p).enumerate());
                for line_id in ids.clone() {
                    if edge_budget == 0 || cad_kernel::request_ctx::request_cancelled() {
                        crate::cad_trace!("topo.line_spline_fallback","reason"=>"edge_budget");
                        return BTreeMap::new();
                    }
                    edge_budget -= 1;
                    let edge = segs[line_id];
                    let Some(src) = edge
                        .origin
                        .filter(|o| o.chord[0] == hit.data && o.interval == [0., 1.])
                    else {
                        continue;
                    };
                    let chord = src.chord[1];
                    if edge.is_approx
                        || edge.src_arc.is_some()
                        || edge.exact_len != 0.
                        || edge.delta_area != 0.
                    {
                        continue;
                    }
                    let Some([p, q]) = line.points.get(chord..=chord + 1) else {
                        continue;
                    };
                    if !bounds.intersects(&AABB::from_corners(*p, *q)) {
                        continue;
                    }
                    // Even a nonzero bulge can be sampled as one chord. Verify the
                    // native vertex, including slots omitted as degenerate edges.
                    if line.etype != "LINE" {
                        let Some(Geometry::Planar {
                            xy_bulge,
                            closed: false,
                            ..
                        }) = line.spatial.as_ref().map(|s| s.geometry.as_ref())
                        else {
                            continue;
                        };
                        let vertex = if let Some(slots) = &mut slots {
                            let Some((i, (vertex, None))) = slots.find(|(i, _)| *i >= chord) else {
                                continue;
                            };
                            if i != chord {
                                continue;
                            }
                            vertex
                        } else if line.points.len() == xy_bulge.len() {
                            chord
                        } else {
                            continue;
                        };
                        if !xy_bulge.get(vertex).is_some_and(|v| v[2] == 0.) {
                            continue;
                        }
                    }
                    // A positive-weight Bezier cannot cross the supporting line
                    // more often than its control polygon. Ignore zero ordinates.
                    let changes = span
                        .with_controls_xyw(|net| {
                            let mut previous = None;
                            let mut changes = 0;
                            for &[x, y, w] in net {
                                if !w.is_finite() || w <= 0. {
                                    return None;
                                }
                                let side =
                                    super::super::orient2d_pt((*p).into(), (*q).into(), (x, y));
                                if !side.is_finite() {
                                    return None;
                                }
                                if side == 0. {
                                    continue;
                                }
                                let positive = side > 0.;
                                if previous
                                    .replace(positive)
                                    .is_some_and(|old| old != positive)
                                {
                                    changes += 1;
                                }
                            }
                            Some(changes)
                        })
                        .flatten();
                    let single = changes == Some(1);
                    if changes == Some(0) {
                        filtered += 1;
                        continue;
                    }
                    if budget == 0 {
                        crate::cad_trace!("topo.line_spline_fallback","reason"=>"candidate_budget");
                        return BTreeMap::new();
                    }
                    budget -= 1;
                    let origin = bounds.lower();
                    let Some(c) = local.get_or_insert_with(|| curve(span, origin, [0., 1.])) else {
                        crate::cad_trace!("topo.line_spline_fallback","reason"=>"unsupported_span","row"=>row);
                        break 'hits;
                    };
                    let [a, b] = [p, q].map(|r| Point2::new(r[0] - origin[0], r[1] - origin[1]));
                    let scale = (b - a).norm().max(a.coords.norm()).max(b.coords.norm());
                    let eps = scale * 128. * f64::EPSILON;
                    let segment = NurbsCurve2D::polyline(&[a, b], true);
                    let mut hits = match mixed_faces::line_curve(&segment, c, eps) {
                        Ok(h) if h.len() >= 2 || (single && h.len() == 1) => h,
                        Ok(_) => continue,
                        Err(reason) => {
                            crate::cad_trace!("topo.line_spline_fallback","reason"=>reason,"row"=>row);
                            continue;
                        }
                    };
                    hits.sort_by(|a, b| a.1.total_cmp(&b.1));
                    hits.dedup_by(|a, b| a.1 == b.1);
                    if !(2..=3).contains(&hits.len()) && !(single && hits.len() == 1) {
                        continue;
                    }
                    if let Err(reason) = plane
                        .get_or_insert_with(|| {
                            polygonize::plane(
                                [entity.source_z_bounds(), line.source_z_bounds()].into_iter(),
                            )
                        })
                        .as_ref()
                    {
                        crate::cad_trace!("topo.line_spline_fallback","reason"=>reason,"row"=>row);
                        continue;
                    }
                    if hits.iter().any(|&(u, t)| {
                        let sine = tangent_sine(&segment, u, c, t);
                        !(u > 0.
                            && u < 1.
                            && t > 0.
                            && t < 1.
                            && sine.is_finite()
                            && sine > MIN_CROSSING_SINE)
                    }) {
                        crate::cad_trace!("topo.line_spline_fallback","reason"=>"endpoint_or_tangent","row"=>row);
                        continue;
                    }
                    let source = ContactSource {
                        source: [row, hit.data, chord],
                        map,
                        indices,
                        segs,
                        line_id,
                    };
                    let (Some(first_hit), Some(last_hit)) = (hits.first(), hits.last()) else {
                        continue;
                    };
                    let range = ContactRange {
                        divider: false,
                        span: i,
                        curve: c,
                        segment: &segment,
                        origin,
                        eps,
                        hits: &hits,
                        interval: [first_hit.1, last_hit.1],
                    };
                    if single && hits.len() == 1 {
                        match source.divider(&range, &mut plans, &mut chord_budget) {
                            Ok(residual) => {
                                crate::cad_trace!("topo.line_spline_divider","row"=>row,
                                    "line"=>hit.data,"parameter"=>hits[0].1,"residual"=>residual);
                                continue;
                            }
                            Err("other_contact") => {}
                            Err(reason) => {
                                crate::cad_trace!("topo.line_spline_fallback","reason"=>reason,"row"=>row);
                                continue 'rows;
                            }
                        }
                    }
                    if hits.len() > 1 {
                        if let Err(reason) =
                            source.prepare(range, plans.entry(i).or_default(), &mut chord_budget)
                        {
                            crate::cad_trace!("topo.line_spline_fallback","reason"=>reason,"row"=>row);
                            if reason == "chord_budget" {
                                return BTreeMap::new();
                            }
                        }
                        continue;
                    }
                    let current = Crossing {
                        span: i,
                        hit: hits[0],
                        origin,
                        eps,
                    };
                    let Some(left) = singles.insert(line_id, current) else {
                        continue;
                    };
                    let (u, t) = left.hit;
                    let (v, s) = current.hit;
                    // A skipped span may be a complete side of the face. Require
                    // every intervening control hull to miss the supporting line
                    // and its projection to advance strictly between both hits.
                    let first = left.span + 1;
                    if i < first || i - first >= MAX_CONTACT_CHORDS {
                        crate::cad_trace!("topo.line_spline_fallback","reason"=>"span_budget","row"=>row);
                        continue;
                    }
                    let Some(prev) = curve(&map.spans[left.span], left.origin, [0., 1.]) else {
                        continue;
                    };
                    let points =
                        [p, q].map(|r| Point2::new(r[0] - left.origin[0], r[1] - left.origin[1]));
                    let direction = b - a;
                    let project = |xy: [f64; 2]| {
                        (Point2::new(xy[0] - origin[0], xy[1] - origin[1]) - a)
                            .dot(&direction) / direction.norm_squared()
                    };
                    let forward = |from: f64, to: f64| {
                        if u < v { from < to } else { from > to }
                    };
                    let mut last_u = u;
                    let mut tail = prev.point_at(1.);
                    let mut offset = left.origin;
                    let mut tol = left.eps;
                    let mut side = None;
                    let mut middle = Vec::new();
                    for k in first..=i {
                        let part = &map.spans[k];
                        let slot = part.first_chord;
                        if slot == 0 || slot >= map.ends.len()
                            || map.ends[slot - 1] != 1.
                            || map.spans[k - 1].domain[1] != part.domain[0]
                        {
                            break;
                        }
                        let joint = entity.points[slot];
                        let at_join = project(joint);
                        let distance = |point: Point2<f64>, base: [f64; 2]| {
                            (point.x - (joint[0] - base[0])).hypot(point.y - (joint[1] - base[1]))
                        };
                        if !(distance(tail, offset) <= tol
                            && forward(last_u, at_join) && forward(at_join, v))
                        {
                            break;
                        }
                        if k == i {
                            if distance(c.point_at(0.), origin) <= eps {
                                last_u = v;
                            }
                            break;
                        }
                        let valid = part.with_controls_xyw(|net| {
                            let mut from = None;
                            net.iter().all(|&[x, y, w]| {
                                let det = super::super::orient2d_pt((*p).into(), (*q).into(), (x, y));
                                let value = project([x, y]);
                                w > 0. && w.is_finite() && det.is_finite()
                                    && det.abs() > eps * direction.norm()
                                    && *side.get_or_insert(det > 0.) == (det > 0.)
                                    && from.replace(value).is_none_or(|prev| forward(prev, value))
                            })
                        });
                        if valid != Some(true) { break; }
                        let Some(piece) = curve(part, origin, [0., 1.]) else { break };
                        let d0 = distance(piece.point_at(0.), origin);
                        if d0.is_nan() || d0 > eps { break; }
                        tail = piece.point_at(1.);
                        offset = origin;
                        tol = eps;
                        last_u = at_join;
                        middle.push(piece);
                    }
                    if u == v || last_u != v {
                        let reason = if first == i { "unverified_join" } else { "unverified_middle_span" };
                        crate::cad_trace!("topo.line_spline_fallback","reason"=>reason,"row"=>row);
                        continue;
                    }
                    let previous_range = ContactRange {
                        divider: false,
                        span: left.span,
                        curve: &prev,
                        segment: &NurbsCurve2D::polyline(&points, true),
                        origin: left.origin,
                        eps: left.eps,
                        hits: &[left.hit],
                        interval: [t, 1.],
                    };
                    let pair = source
                        .prepare(
                            previous_range,
                            plans.entry(left.span).or_default(),
                            &mut chord_budget,
                        )
                        .and_then(|residual| {
                            for (j, piece) in middle.iter().enumerate() {
                                let k = first + j;
                                source.prepare(
                                    ContactRange {
                                        divider: false,
                                        span: k,
                                        curve: piece,
                                        segment: &segment,
                                        origin,
                                        eps,
                                        hits: &[],
                                        interval: [0., 1.],
                                    },
                                    plans.entry(k).or_default(),
                                    &mut chord_budget,
                                )?;
                            }
                            let next = ContactRange {
                                interval: [0., s],
                                ..range
                            };
                            source
                                .prepare(next, plans.entry(i).or_default(), &mut chord_budget)
                                .map(|last| residual.max(last))
                        });
                    match pair {
                        Ok(residual) => joined.push((
                            line_id,
                            [left.span, i],
                            [t, s],
                            residual,
                            eps.max(left.eps),
                        )),
                        Err(reason) => {
                            crate::cad_trace!("topo.line_spline_fallback","reason"=>reason,"row"=>row);
                            if reason == "chord_budget" {
                                return BTreeMap::new();
                            }
                            continue 'rows;
                        }
                    }
                }
            }
        }
        let mut staged = Vec::new();
        for (
            i,
            Plan {
                cuts,
                vertices,
                covered,
                partners,
            },
        ) in plans
        {
            if cuts.is_empty() {
                continue;
            }
            let span = &map.spans[i];
            let parts: Option<Vec<_>> = cuts
                .into_iter()
                .map(|(id, mut roots)| {
                    let seg = segs[id];
                    let interval = seg.origin?.spline_parameters(scene)?.local;
                    let start = id.checked_sub(1).and_then(|i| vertices.get(&i));
                    let end = vertices.get(&id);
                    let endpoints = [
                        start.copied().unwrap_or(seg.a),
                        end.copied().unwrap_or(seg.b),
                    ];
                    split_at_contacts(seg, endpoints, interval, &mut roots, &covered, |t, u| {
                        span.measure_piece(t, u)
                    })
                    .map(|parts| (id, parts))
                })
                .collect();
            if let Some(parts) = parts {
                staged.push((parts, partners));
            } else {
                crate::cad_trace!("topo.line_spline_fallback","reason"=>"invalid_subdivision","row"=>row);
                continue 'rows;
            }
        }
        if !joined.is_empty() {
            for &(id, ..) in &joined {
                *join_counts.entry(id).or_insert(0usize) += 1;
            }
            pending.push((row, joined, staged));
            continue;
        }
        commit(row, staged, &mut result, &mut line_cuts);
    }
    // Shared lines can change the endpoint clusters of neighbouring faces.
    // Commit only isolated pairs, leaving other rows on the verified path.
    for (row, joined, staged) in pending {
        if joined
            .iter()
            .any(|(id, ..)| join_counts[id] != 1 || line_cuts.contains_key(id))
        {
            crate::cad_trace!("topo.line_spline_fallback","reason"=>"shared_join_line","row"=>row);
            continue;
        }
        for (id, spans, parameters, residual, eps) in joined {
            crate::cad_trace!("topo.line_spline_join","row"=>row,"line_id"=>id,"spans"=>spans,
                "parameters"=>parameters,"residual"=>residual,"eps"=>eps);
        }
        commit(row, staged, &mut result, &mut line_cuts);
    }
    crate::cad_trace!("topo.line_spline_candidates","visited"=>1_500_000-remaining,
        "filtered"=>filtered,"solved"=>16384-budget);
    // Both incident sources must use the very same graph node, including
    // when the line is reversed or several different spans cross it.
    for (id, mut cuts) in line_cuts {
        let line = segs[id];
        let Some(src) = line.origin else {
            return BTreeMap::new();
        };
        cuts.sort_by(|a, b| a.0.total_cmp(&b.0));
        cuts.dedup();
        cuts.push((1., line.b));
        let (mut from, mut a) = (0., line.a);
        let mut parts = Vec::with_capacity(cuts.len());
        for (to, b) in cuts {
            if from >= to || a == b {
                crate::cad_trace!("topo.line_spline_fallback","reason"=>"collapsed_line_interval");
                return BTreeMap::new();
            }
            parts.push(OpenSeg {
                a,
                b,
                origin: Some(src.portion(from, to)),
                ..line.clone()
            });
            (from, a) = (to, b);
        }
        result.insert(id, parts);
    }
    super::lenses::recover(scene, segs, &rows, groups, &mut result);
    result
}

pub(in crate::scene_ir) fn split_at_contacts(
    seg: &OpenSeg,
    [a, b]: [Point; 2],
    [lo, hi]: [f64; 2],
    roots: &mut Vec<Cut>,
    covered: &[(f64, f64)],
    measure: impl Fn(f64, f64) -> Option<([f64; 2], f64, f64)>,
) -> Option<Vec<OpenSeg>> {
    roots.sort_by(|a, b| a.0.total_cmp(&b.0));
    roots.dedup();
    let steps = if roots.is_empty() && !covered.contains(&(lo, hi)) {
        1
    } else {
        8
    };
    split_steps(seg, [a,b], [lo,hi], roots, covered, steps, measure)
}

pub(super) fn split_steps(
    seg: &OpenSeg,
    [a, b]: [Point; 2],
    [lo, hi]: [f64; 2],
    roots: &mut Vec<Cut>,
    covered: &[(f64, f64)],
    steps: usize,
    measure: impl Fn(f64, f64) -> Option<([f64; 2], f64, f64)>,
) -> Option<Vec<OpenSeg>> {
    let src = seg.origin?;
    roots.push((hi, b));
    let mut out = Vec::new();
    let (mut t, mut p) = (lo, a);
    for &(end, point) in roots.iter() {
        if !covered.iter().any(|&(a, b)| a <= t && end <= b) {
            if p == point || end <= t {
                return None;
            }
            out.push(OpenSeg {
                a: p,
                b: point,
                origin: Some(src.portion((t - lo) / (hi - lo), (end - lo) / (hi - lo))),
                ..seg.clone()
            });
            (p, t) = (point, end);
            continue;
        }
        let from = t;
        for i in 1..=steps {
            let u = if i == steps {
                end
            } else {
                from + (end - from) * (i as f64 / steps as f64)
            };
            let ([x, y], delta_area, exact_len) = measure(t, u)?;
            let q = if i == steps { point } else { (x, y) };
            if p == q {
                return None;
            }
            out.push(OpenSeg {
                a: p,
                b: q,
                delta_area,
                exact_len,
                origin: Some(src.portion((t - lo) / (hi - lo), (u - lo) / (hi - lo))),
                ..seg.clone()
            });
            (p, t) = (q, u);
        }
    }
    Some(out)
}
