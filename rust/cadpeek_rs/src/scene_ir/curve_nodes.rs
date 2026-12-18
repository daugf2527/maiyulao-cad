//! Refine verified two-curve faces once, before final graph traversal.
//! All incident faces see the same replacement edges and crossing vertices.
use super::{
    extract_cycles_from_open_segments_local, ArcMetric, FxHashMap, NormalizedScene, OpenSeg,
    StitchedCycleLocal,
};
use crate::curves::ArcLens;

type Chord = [usize; 2];

struct Candidate {
    spline: Chord,
    lens: ArcLens,
}

fn local(p: [f64; 2], offset: [f64; 2]) -> (f64, f64) {
    (p[0] - offset[0], p[1] - offset[1])
}

// Keep the old samples outside the two roots. The intermediate samples
// are for graph incidence and containment, never used to integrate a span.
const STEPS: usize = 8;

impl Candidate {
    fn split_spline(
        &self,
        scene: &NormalizedScene,
        seg: &OpenSeg,
        offset: [f64; 2],
        out: &mut Vec<OpenSeg>,
    ) -> Option<()> {
        let src = seg.origin?;
        let range = src.spline_parameters(scene)?;
        let map = scene.entities[self.spline[0]].spline_map.as_ref()?;
        let span = &map.spans[map
            .spans
            .binary_search_by_key(&range.span, |s| s.index)
            .ok()?];
        let [lo, hi] = range.local;
        let [a, b] = self.lens.hits;
        let mut roots = Vec::with_capacity(2);
        for hit in [a, b] {
            if lo < hit.local && hit.local < hi {
                roots.push((hit.local, local(hit.point, offset)));
            }
        }
        let pieces = super::spline_nodes::split_at_contacts(
            seg,
            [seg.a, seg.b],
            range.local,
            &mut roots,
            &[(a.local, b.local)],
            |t, u| {
                let (point, area, len) = span.measure_piece(t, u)?;
                Some(([point[0] - offset[0], point[1] - offset[1]], area, len))
            },
        )?;
        out.extend(pieces);
        Some(())
    }

    fn split_arc(&self, seg: &OpenSeg, offset: [f64; 2], out: &mut Vec<OpenSeg>) -> Option<()> {
        let arc = seg.src_arc?;
        let src = seg.origin?;
        let mut hits = self.lens.hits;
        if (hits[1].angle - hits[0].angle) / arc.sweep < 0. {
            hits.swap(0, 1);
        }
        let [a, b] = hits;
        let at = |angle: f64| ((angle - arc.start) / arc.sweep).clamp(0., 1.);
        let (lo, hi) = (at(a.angle), at(b.angle));
        let h = 0.5 * arc.sweep;
        if h.abs() >= std::f64::consts::FRAC_PI_2 || h.sin() == 0. {
            return None;
        }
        // Inverse of chord_angle_offset, on the ORIGINAL sample chord.
        let fraction = |t: f64| (0.5 + 0.5 * ((2. * t - 1.) * h).sin() / h.sin()).clamp(0., 1.);
        let count = (STEPS as f64 * (hi - lo) * arc.sweep / (b.angle - a.angle))
            .ceil()
            .clamp(1., STEPS as f64) as usize;
        let mut t0 = 0.;
        let mut start = seg.a;
        for i in 0..=count + 1 {
            let t1 = if i == count + 1 {
                1.
            } else if i == count {
                hi
            } else {
                lo + (hi - lo) * i as f64 / count as f64
            };
            if t1 <= t0 {
                continue;
            }
            let mut sub = arc;
            sub.start += t0 * arc.sweep;
            sub.sweep *= t1 - t0;
            let end = if t1 == 1. {
                seg.b
            } else if i == 0 {
                local(a.point, offset)
            } else if i == count {
                local(b.point, offset)
            } else {
                arc.point(arc.start + t1 * arc.sweep)
            };
            out.push(OpenSeg {
                origin: Some(src.portion(fraction(t0), fraction(t1))),
                a: start,
                b: end,
                src_arc: Some(sub),
                delta_area: super::shallow::segment_area(sub.det(), sub.sweep),
                exact_len: ArcMetric::xy(sub.u, sub.v).length(sub.start, sub.sweep),
                ..seg.clone()
            });
            start = end;
            t0 = t1;
        }
        Some(())
    }
}

// A lens entirely inside one arc chord can have no sampled face
// from which refine() could recover the two crossings.
pub(super) fn recover_lenses(
    scene: &NormalizedScene,
    segments: &[&OpenSeg],
    replacements: &mut std::collections::BTreeMap<usize, Vec<OpenSeg>>,
    radial: &mut std::collections::BTreeSet<(usize,usize,usize,usize)>,
) {
    use rstar::AABB;
    if !segments.iter().any(|s| s.src_arc.is_some())
        || !segments.iter().any(|s| {
            s.is_approx
                && s.origin
                    .is_some_and(|o| scene.entities[o.chord[0]].spline_map.is_some())
        })
    {
        return;
    }
    let mut arcs = FxHashMap::default();
    let mut splines = std::collections::BTreeMap::new();
    let mut skipped = std::collections::BTreeMap::<&'static str, usize>::new();
    for (id, seg) in segments.iter().enumerate() {
        let Some(src) = seg.origin.filter(|s| s.interval == [0., 1.]) else {
            continue;
        };
        let [row, chord] = src.chord;
        let e = &scene.entities[row];
        if chord != 0 || e.closed {
            continue;
        }
        if let Some(arc) = e.projected_arc.as_deref().filter(|_| seg.src_arc.is_some()) {
            if arc.crossing_frame().is_some() {
                arcs.insert(row, id);
            } else {
                *skipped.entry("degenerate_arc").or_default() += 1;
            }
        } else if e.spline_map.is_some() {
            splines.insert(row, id);
        }
    }
    if arcs.is_empty() || splines.is_empty() {
        if !skipped.is_empty() {
            crate::cad_trace!("topo.lens_candidates","solved"=>0,"skipped"=>skipped);
        }
        return;
    }
    let mut visits = 0usize;
    let mut solves = 0usize;
    let mut claims = FxHashMap::<usize, usize>::default();
    let mut candidates = Vec::new();
    for (row, base) in splines {
        let e = &scene.entities[row];
        let Some(map) = &e.spline_map else { continue };
        if map.ends.len() + 1 != e.points.len() {
            continue;
        }
        let mut height = None;
        for (i, span) in map.spans.iter().enumerate() {
            if crate::mcp_stdio::request_cancelled() {
                return;
            }
            let start = span.first_chord;
            let end = map
                .spans
                .get(i + 1)
                .map_or(map.ends.len(), |s| s.first_chord);
            if start >= end || end > map.ends.len() {
                continue;
            }
            let Some(bounds) = span.with_controls_xyw(|net| {
                AABB::from_points(net.iter().map(|p| p.first_chunk::<2>().unwrap()))
            }) else {
                continue;
            };
            for hit in scene.entity_rtree.locate_in_envelope_intersecting(bounds) {
                visits += 1;
                if visits > 1_500_000 || crate::mcp_stdio::request_cancelled() {
                    crate::cad_trace!("topo.lens_fallback","reason"=>"index_budget_or_cancelled");
                    return;
                }
                let Some(&arc_base) = arcs.get(&hit.data) else {
                    continue;
                };
                let conic = &scene.entities[hit.data];
                let Some(arc) = conic.projected_arc.as_deref() else {
                    continue;
                };
                solves += 1;
                if solves > 16384 || candidates.len() >= 1024 {
                    crate::cad_trace!("topo.lens_fallback","reason"=>"pair_budget");
                    return;
                }
                let lens = match span.arc_lens(arc) {
                    Ok(lens) => lens,
                    Err("crossing_count") => {
                        // Disjoint near-parallel curves can have many
                        // intersections between their independent chords.
                        if span.radial_stations(arc, conic.points.len().saturating_sub(1)).is_some() {
                            radial.insert((row, base, hit.data, arc_base));
                        }
                        continue;
                    }
                    Err(reason) => {
                        if reason == "ambiguous_contact" {
                            radial.insert((row,base,hit.data,arc_base));
                        }
                        let count = skipped.entry(reason).or_default();
                        *count += 1;
                        if *count == 1 {
                            crate::cad_trace!("topo.lens_fallback","reason"=>reason,"row"=>row,"arc"=>hit.data);
                        }
                        continue;
                    }
                };
                let [a, b] = lens.hits;
                let k = start + map.ends[start..end].partition_point(|&t| t <= a.local);
                let last = start + map.ends[start..end].partition_point(|&t| t <= b.local);
                if k == end || last >= end || last < k || last - k >= STEPS {
                    continue;
                }
                let Some(range) = map.interval(k, [0., 1.]) else {
                    continue;
                };
                if range.span != span.index
                    || !(range.local[0] < a.local && a.local < range.local[1])
                    || !map.interval(last, [0., 1.]).is_some_and(|r| {
                        r.span == span.index && r.local[0] < b.local && b.local < r.local[1]
                    })
                {
                    continue;
                }
                let n = conic.points.len() - 1;
                let station = |t| (t - arc.start) / arc.sweep * n as f64;
                let (u, v) = (station(a.angle), station(b.angle));
                let j = u.floor() as usize;
                if j >= n || !(u > j as f64 && v > j as f64 && v < (j + 1) as f64) {
                    continue;
                }
                let (sid, aid) = (base + k, arc_base + j);
                let whole = |id: usize, chord| {
                    segments.get(id).is_some_and(|s| {
                        s.origin
                            .is_some_and(|o| o.chord == chord && o.interval == [0., 1.])
                    })
                };
                if !(k..=last).all(|index| whole(base + index, [row, index]))
                    || !whole(aid, [hit.data, j])
                    || segments[aid].src_arc.is_none()
                {
                    continue;
                }
                // Internal samples must lie on the same original span at their recorded
                // parameters. Projected chord fractions alone do not establish this.
                if !(k..last).all(|index| {
                    let p = segments[base + index].b;
                    let t = map.ends[index];
                    let scale = arc.u.0.hypot(arc.u.1).max(arc.v.0.hypot(arc.v.1));
                    p == segments[base + index + 1].a
                        && span.measure_piece(0., t).is_some_and(|([x, y], _, _)| {
                            (x - p.0).hypot(y - p.1)
                                <= 128. * f64::EPSILON * scale.max(x.abs()).max(y.abs())
                        })
                }) {
                    *skipped.entry("inconsistent_chords").or_default() += 1;
                    continue;
                }
                if let Err(reason) = super::polygonize::plane(
                    [
                        *height.get_or_insert_with(|| e.source_z_bounds()),
                        conic.source_z_bounds(),
                    ]
                    .into_iter(),
                ) {
                    crate::cad_trace!("topo.lens_fallback","reason"=>reason,"row"=>row,"arc"=>hit.data);
                    continue;
                }
                let ids = sid..base + last + 1;
                for id in ids.clone().chain([aid]) {
                    *claims.entry(id).or_default() += 1;
                }
                candidates.push((
                    ids,
                    aid,
                    Candidate {
                        spline: [row, k],
                        lens,
                    },
                ));
            }
        }
    }
    crate::cad_trace!("topo.lens_candidates","solved"=>solves,"skipped"=>skipped);
    for (ids, aid, candidate) in candidates {
        if ids
            .clone()
            .chain([aid])
            .any(|id| claims[&id] != 1 || replacements.contains_key(&id))
        {
            crate::cad_trace!("topo.lens_fallback","reason"=>"competing_source");
            continue;
        }
        let mut spline = Vec::with_capacity(ids.len());
        let mut arc = Vec::with_capacity(STEPS + 2);
        if !ids.clone().all(|sid| {
            let mut parts = Vec::new();
            if candidate
                .split_spline(scene, segments[sid], [0.; 2], &mut parts)
                .is_none()
                || parts.is_empty()
            {
                return false;
            }
            spline.push((sid, parts));
            true
        }) || candidate
            .split_arc(segments[aid], [0.; 2], &mut arc)
            .is_none()
            || arc.len() < 4
            || spline
                .iter()
                .flat_map(|(_, parts)| parts)
                .chain(&arc)
                .any(|s| {
                    s.a == s.b
                        || !s.exact_len.is_finite()
                        || !s.delta_area.is_finite()
                        || !s.b.0.is_finite()
                        || !s.b.1.is_finite()
                        || !s.origin.is_some_and(|o| o.interval[0] < o.interval[1])
                })
        {
            crate::cad_trace!("topo.lens_fallback","reason"=>"invalid_subdivision");
            continue;
        }
        crate::cad_trace!("topo.lens_roots","spline"=>candidate.spline,"chords"=>ids.len(),
            "arc"=>segments[aid].origin,"lens"=>candidate.lens);
        replacements.extend(spline);
        replacements.insert(aid, arc);
    }
}

pub(super) fn refine(
    scene: &NormalizedScene,
    segments: &[OpenSeg],
    faces: &[StitchedCycleLocal],
    offset: [f64; 2],
    eps: f64,
) -> Option<Vec<StitchedCycleLocal>> {
    let mut by_chord = FxHashMap::default();
    let mut candidates = Vec::new();
    // Previously split chords carry fractions of the original sample.
    // Refining those a second time would apply the fractions twice.
    let subdivided: std::collections::BTreeSet<_> = segments
        .iter()
        .filter_map(|s| s.origin.filter(|o| o.interval != [0., 1.]).map(|o| o.chord))
        .collect();
    for face in faces {
        if !subdivided.is_empty()
            && face
                .origins
                .edges
                .iter()
                .any(|(_, s)| subdivided.contains(&s.chord))
        {
            continue;
        }
        let Some(Ok(lens)) = face.origins.check_arc_spline(scene, face.pts.len()) else {
            continue;
        };
        let edges = &face.origins.edges;
        let spline = edges
            .iter()
            .find(|(_, s)| scene.entities[s.chord[0]].spline_map.is_some())?
            .1
            .chord;
        for (_, s) in edges {
            // A second claim on either source chord needs multi-contact noding.
            if by_chord.insert(s.chord, candidates.len()).is_some() {
                return None;
            }
        }
        candidates.push(Candidate { spline, lens });
    }
    if candidates.is_empty() {
        return None;
    }
    // Only the first and last chord on each curve can contain a new root.
    let extra = candidates.len().checked_mul(2 * (STEPS + 2))?;
    let capacity = segments.len().checked_add(extra)?;
    let _guard = crate::memory_budget::reserve(
        "curve refinement",
        capacity.checked_mul(std::mem::size_of::<OpenSeg>())?,
    )
    .ok()?;
    let mut refined = Vec::with_capacity(capacity);
    for seg in segments {
        let Some((src, id)) = seg
            .origin
            .and_then(|s| by_chord.get(&s.chord).map(|&id| (s, id)))
        else {
            refined.push(seg.clone());
            continue;
        };
        let candidate = &candidates[id];
        if src.chord[0] == candidate.spline[0] {
            candidate.split_spline(scene, seg, offset, &mut refined)?;
        } else {
            candidate.split_arc(seg, offset, &mut refined)?;
        }
    }
    let (result, truncated, err) =
        extract_cycles_from_open_segments_local(&refined, eps, eps, eps * eps);
    if truncated || err.is_some() || result.len() != faces.len() {
        crate::cad_trace!("topo.curve_rejected", "before" => faces.len(), "after" => result.len());
        return None;
    }
    // Fail closed if another contact displaced a root or broke a lens.
    let mut matched = vec![false; candidates.len()];
    for face in &result {
        let Some((_, src)) = face.origins.edges.first() else {
            continue;
        };
        let Some(&id) = by_chord.get(&src.chord) else {
            continue;
        };
        if !face
            .origins
            .edges
            .iter()
            .all(|(_, s)| by_chord.get(&s.chord) == Some(&id))
        {
            continue;
        }
        let lens = candidates[id].lens;
        let Some(Ok(_)) = face.origins.check_arc_spline(scene, face.pts.len()) else {
            return None;
        };
        if matched[id]
            || (face.exact_area? - lens.area).abs() > super::tol::REL_AREA_PARITY_TOL * lens.area
            || !lens.hits.iter().all(|hit| {
                let (x, y) = local(hit.point, offset);
                face.pts
                    .iter()
                    .any(|p| (p[0] - x).hypot(p[1] - y) <= super::tol::PARAM_ENDPOINT_EPS * eps)
            })
        {
            crate::cad_trace!("topo.curve_mismatch","expected" => lens.area, "actual" => face.exact_area.unwrap_or_default());
            return None;
        }
        matched[id] = true;
    }
    crate::cad_trace!("topo.curve_refine", "candidates" => candidates.len(), "matched" => matched.iter().filter(|&&x|x).count());
    matched.into_iter().all(|m| m).then_some(result)
}

#[cfg(test)]
mod tests {
    use super::super::{
        build_normalized_scene_with_opts, extract_closed_loops_in_scene, NormalizedScene,
    };
    use acadrust::entities::{Arc, Line, Spline};
    use acadrust::types::Vector3;
    use acadrust::{CadDocument, EntityType};
    use std::f64::consts::PI;

    fn drawing(mirror: bool, y: f64, duplicate: bool, adjacent: bool) -> NormalizedScene {
        let mut doc = CadDocument::new();
        let mut arc = Arc::from_center_radius_angles(Vector3::new(0., 0., 0.), 1., 0., PI);
        if mirror {
            arc.normal = Vector3::new(0., 0., -1.);
        }
        doc.add_entity(EntityType::Arc(arc)).unwrap();
        for _ in 0..=usize::from(duplicate) {
            let mut s = Spline::new();
            s.degree = 1;
            s.control_points = vec![Vector3::new(-2., y, 0.), Vector3::new(2., y, 0.)];
            s.knots = vec![0., 0., 1., 1.];
            doc.add_entity(EntityType::Spline(s)).unwrap();
        }
        if adjacent {
            doc.add_entity(EntityType::Line(Line::from_coords(-1., 0., 0., 1., 0., 0.)))
                .unwrap();
        }
        build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap()
    }

    #[test]
    fn both_faces_share_exact_roots_and_partition_semicircle() {
        for mirror in [false, true] {
            let scene = drawing(mirror, 0.5, false, true);
            let result = extract_closed_loops_in_scene(&scene, &[], None, 0., true, 0);
            assert_eq!(result.loops.len(), 2);
            let lens = result
                .loops
                .iter()
                .find(|r| r.check_arc_spline(&scene).is_some())
                .unwrap();
            let sum = result.loops.iter().map(|r| r.area).sum::<f64>();
            assert!((sum - PI / 2.).abs() < 1e-9);
            assert!((lens.area - (PI / 3. - 3f64.sqrt() / 4.)).abs() < 1e-10);
            for x in [-3f64.sqrt() / 2., 3f64.sqrt() / 2.] {
                for r in &result.loops {
                    assert!(r
                        .vertices
                        .iter()
                        .any(|p| (p[0] - x).hypot(p[1] - 0.5) < 1e-12));
                }
            }
        }
    }

    #[test]
    fn coincident_sources_tangent_and_gap_are_not_refined() {
        let scene = drawing(false, 0.5, true, false);
        let result = extract_closed_loops_in_scene(&scene, &[], None, 0., true, 0);
        assert_eq!(result.loops.len(), 1);
        assert!(matches!(
            result.loops[0].check_arc_spline(&scene),
            Some(Err("multiple_contributors"))
        ));
        for y in [1., 1.00001] {
            let scene = drawing(false, y, false, false);
            assert!(
                extract_closed_loops_in_scene(&scene, &[], None, 0., true, 0)
                    .loops
                    .is_empty()
            );
        }
    }
}
