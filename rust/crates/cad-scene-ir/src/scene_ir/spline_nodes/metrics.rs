//! Restore entire spline runs only after noding. Proportional division of
//! an area correction at an intersection on a display chord is not valid.
use super::{NormalizedScene, StitchedCycleLocal};
use crate::scene_ir::{
    arc_sample_interval, curve_check, polygonize, polyline_perimeter, shallow, ArcMetric,
};
use std::collections::BTreeSet;

// A recovered lens only integrates the portion between its roots. The
// portions outside those roots can also bound faces, e.g. with end caps.
// Recheck every directed interval against both graph endpoints before
// committing any part of a partition. A chord fraction alone is not proof.
pub(in crate::scene_ir) fn integrate_partition(
    scene: &NormalizedScene,
    faces: &mut [StitchedCycleLocal],
    offset: [f64; 2],
    partition: usize,
) -> Option<()> {
    if faces.len() < 2 || faces.iter().map(|f| f.pts.len()).sum::<usize>() > 16384 {
        return None;
    }
    let mut rows = BTreeSet::new();
    let mut metrics = Vec::with_capacity(faces.len());
    for face in faces.iter() {
        let n = face.pts.len();
        if n < 3 || face.origins.cluster.is_some() || n != face.origins.edges.len() {
            crate::cad_trace!("topo.partition_refused","reason"=>"ambiguous_walk","nodes"=>n,
                "moved"=>face.origins.cluster.is_some(),"edges"=>face.origins.edges.len());
            return None;
        }
        let edges = &face.origins.edges;
        let first = (0..n).find(|&i| edges[i].1.chord[0] != edges[(i + n - 1) % n].1.chord[0])?;
        let [ox, oy] = face.pts[first];
        let (mut area, mut length) = (0., 0.);
        let mut curves = BTreeSet::new();
        let mut step = 0;
        while step < n {
            let i = (first + step) % n;
            let (index, src) = edges[i];
            let [row, k] = src.chord;
            let e = scene.entities.get(row)?;
            if i != index || e.closed || k + 1 >= e.points.len() {
                return None;
            }
            rows.insert(row);
            let p = face.pts[i];
            step += 1;
            let mut tail = src;
            if e.spline_map.is_some() {
                // An internal display station can be projected (not exactly
                // on the curve). Eliminate it only on an uninterrupted run
                // in a single span. Both ends still require source residuals.
                let span = src.spline_parameters(scene)?.span;
                while step < n {
                    let j = (first + step) % n;
                    let (slot, next) = edges[j];
                    if slot != j
                        || !curve_check::continues(tail, next)
                        || next.spline_parameters(scene)?.span != span
                    {
                        break;
                    }
                    tail = next;
                    step += 1;
                }
            }
            let q = face.pts[(first + step) % n];
            let tol =
                32. * f64::EPSILON * e.bbox.iter().fold(e.length.abs(), |m, v| m.max(v.abs()));
            let at = |point: [f64; 2], node: [f64; 2]| {
                let residual =
                    (point[0] - offset[0] - node[0]).hypot(point[1] - offset[1] - node[1]);
                if residual.is_nan() || residual > tol {
                    crate::cad_trace!("topo.partition_refused","reason"=>"displaced_parameter",
                        "source"=>src,"residual"=>residual,"tolerance"=>tol);
                    return false;
                }
                true
            };
            area += 0.5 * ((p[0] - ox) * (q[1] - oy) - (p[1] - oy) * (q[0] - ox));
            if e.etype == "LINE" {
                let [a, b] = src.interval.map(|t| {
                    std::array::from_fn(|j| e.points[k][j] * (1. - t) + e.points[k + 1][j] * t)
                });
                if !at(a, p) || !at(b, q) {
                    return None;
                }
                length += (p[0] - q[0]).hypot(p[1] - q[1]);
                continue;
            }
            curves.insert(row);
            if let Some(map) = e.spline_map.as_ref() {
                if map.metric_error.is_some() {
                    return None;
                }
                let span = super::span(scene, src)?;
                let a = src.spline_parameters(scene)?.local[0];
                let b = tail.spline_parameters(scene)?.local[1];
                let (lo, hi, start, end, sign) = if a < b {
                    (a, b, p, q, 1.)
                } else {
                    (b, a, q, p, -1.)
                };
                let from = if lo == 0. {
                    span.with_controls_xyw(|net| [net[0][0], net[0][1]])?
                } else {
                    span.measure_piece(0., lo)?.0
                };
                let (to, correction, len) = span.measure_piece(lo, hi)?;
                if !at(from, start) || !at(to, end) {
                    return None;
                }
                area += sign * correction;
                length += len;
            } else {
                let arc = *e.projected_arc.as_deref()?;
                let count = e.seg_curvatures.len();
                if arc.full() || count + 1 != e.points.len() {
                    return None;
                }
                let [a, b] = src.arc_parameters(&arc_sample_interval(arc, k, count))?;
                if !at(arc.point(a).into(), p) || !at(arc.point(b).into(), q) {
                    return None;
                }
                area += shallow::segment_area(arc.det(), b - a);
                length += ArcMetric::xy(arc.u, arc.v).length(a, b - a);
            }
        }
        if curves.len() < 2
            || !area.is_finite()
            || area <= 0.
            || !length.is_finite()
            || length <= 0.
        {
            return None;
        }
        metrics.push((area, length));
    }
    polygonize::plane(rows.iter().map(|&i| scene.entities[i].source_z_bounds())).ok()?;
    crate::cad_trace!("topo.source_partition","rows"=>rows,"metrics"=>metrics);
    for (face, (area, length)) in faces.iter_mut().zip(metrics) {
        face.exact_area = Some(area);
        face.exact_perim = Some(length);
        face.origins.spline_partition = Some(partition);
    }
    Some(())
}

pub(in crate::scene_ir) fn integrate_walk(
    scene: &NormalizedScene,
    face: &mut StitchedCycleLocal,
    offset: [f64; 2],
) -> Option<()> {
    let edges = &face.origins.edges;
    let n = face.pts.len();
    if !face.used_approx
        || (face.exact_area.is_some() || face.exact_perim.is_some())
            && face.curve_segments.is_none()
        || face.origins.cluster.is_some()
        || n < 3
        || edges.len() != n
    {
        return None;
    }
    // A face walk can start in the middle of a run, in either direction.
    let start = (0..n).find(|&i| edges[i].1.chord[0] != edges[(i + n - 1) % n].1.chord[0])?;
    let [ox, oy] = face.pts[start];
    let mut area = 0.;
    let chord = |i: usize, j: usize| {
        let [x, y] = face.pts[i];
        let [u, v] = face.pts[j];
        ((x - ox) * (v - oy) - (u - ox) * (y - oy)) * 0.5
    };
    let mut length = 0.;
    let mut runs = 0;
    let mut k = 0;
    while k < n {
        let i = (start + k) % n;
        let (index, src) = edges[i];
        let row = src.chord[0];
        let e = scene.entities.get(row)?;
        if index != i {
            return None;
        }
        if e.spline_map.is_none() && e.projected_arc.is_none() {
            if !matches!(e.etype.as_str(), "LINE" | "LWPOLYLINE" | "POLYLINE")
                || !e.seg_curvatures.is_empty()
                || e.curve_segments.is_some()
            {
                return None;
            }
            let [x, y] = face.pts[i];
            let [u, v] = face.pts[(i + 1) % n];
            area += chord(i, (i + 1) % n);
            length += (u - x).hypot(v - y);
            k += 1;
            continue;
        }
        let (count, delta) = if let Some(map) = e.spline_map.as_deref() {
            runs += 1;
            (map.ends.len(), map.signed_chord_area()?)
        } else {
            let arc = e.projected_arc.as_deref()?;
            if arc.full() || !matches!(e.etype.as_str(), "ARC" | "ELLIPSE") {
                return None;
            }
            (
                e.seg_curvatures.len(),
                shallow::segment_area(arc.det(), arc.sweep),
            )
        };
        let forward = src.interval == [0., 1.];
        if count == 0
            || count > n - k
            || e.points.len() != count + 1
            || (!forward && src.interval != [1., 0.])
        {
            return None;
        }
        for j in 0..=count {
            let id = (i + j) % n;
            let p = if forward { j } else { count - j };
            let [x, y] = e.points[p];
            // A trigonometric endpoint, e.g. sin(pi), need not be bitwise
            // zero. Only allow roundoff at the two joins, never a moved node
            // or a displaced interior vertex.
            let expected = [x - offset[0], y - offset[1]];
            if face.pts[id] != expected {
                if j != 0 && j != count {
                    return None;
                }
                let tolerance = 8. * f64::EPSILON * x.abs().max(y.abs()).max(e.length);
                if (face.pts[id][0] - expected[0]).hypot(face.pts[id][1] - expected[1]) > tolerance
                {
                    return None;
                }
            }
            if j < count {
                let (index, edge) = edges[id];
                let chord = if forward { p } else { p - 1 };
                if index != id || edge.chord != [row, chord] || edge.interval != src.interval {
                    return None;
                }
            }
        }
        area += chord(i, (i + count) % n) + if forward { delta } else { -delta };
        length += e.length * scene.space_scale(&e.space);
        k += count;
    }
    if runs == 0 || !area.is_finite() || area <= 0. || !length.is_finite() || length <= 0. {
        return None;
    }
    crate::cad_trace!("topo.source_integral", "runs" => runs, "area" => area,
        "length" => length, "sampled_length" => polyline_perimeter(&face.pts, true));
    face.exact_area = Some(area);
    face.exact_perim = Some(length);
    Some(())
}
