//! Align angular stations on very close projected spline/arc pairs. An
//! independent chord mesh can cross dozens of times between two contacts.
use super::{arc_overlap, NormalizedScene, OpenSeg};
use std::collections::BTreeMap;
use std::f64::consts::TAU;

type Parts = BTreeMap<usize, Vec<OpenSeg>>;

pub(super) fn align(
    scene: &NormalizedScene,
    segments: &[&OpenSeg],
    candidates: std::collections::BTreeSet<(usize, usize, usize, usize)>,
    replacements: &mut Parts,
) {
    let mut claims = BTreeMap::new();
    let mut pending = Vec::new();
    let mut left = 65536usize;
    for (s, base, a, ab) in candidates {
        if crate::mcp_stdio::request_cancelled() {
            return;
        }
        let Some(map) = &scene.entities[s].spline_map else {
            continue;
        };
        let n = scene.entities[a].points.len().saturating_sub(1);
        let cost = n.saturating_add(map.ends.len());
        if cost > left {
            break;
        }
        left -= cost;
        let Some(parts) = pair(scene, segments, s, base, a, ab) else {
            continue;
        };
        let count = parts.values().map(Vec::len).sum::<usize>();
        if count > left {
            break;
        }
        left -= count;
        for &id in parts.keys() {
            *claims.entry(id).or_insert(0usize) += 1;
        }
        pending.push((s, a, parts));
    }
    for (s, a, parts) in pending {
        if parts
            .keys()
            .any(|i| claims[i] != 1 || replacements.contains_key(i))
        {
            continue;
        }
        crate::cad_trace!("topo.radial_alignment","spline"=>s,"arc"=>a,"chords"=>parts.len());
        replacements.extend(parts);
    }
}

fn pair(
    scene: &NormalizedScene,
    segments: &[&OpenSeg],
    s: usize,
    base: usize,
    a: usize,
    ab: usize,
) -> Option<Parts> {
    let map = scene.entities[s].spline_map.as_ref()?;
    let arc = *scene.entities[a].projected_arc.as_deref()?;
    let (det, scale) = arc.crossing_frame()?;
    let n = scene.entities[a].points.len().checked_sub(1)?;
    let step = arc.sweep.abs() / n as f64;
    let eps = 128. * f64::EPSILON * (scale + arc.center.0.abs().max(arc.center.1.abs()));
    let tol = eps * scale / det.abs();
    if n == 0
        || tol >= super::tol::MAX_RADIAL_ANGLE_TOL_RAD
        || map.ends.is_empty()
        || map.ends.len() > 4096
    {
        return None;
    }
    let mut parts = Parts::new();
    let mut cuts = BTreeMap::<usize, Vec<(f64, (f64, f64))>>::new();
    let mut samples = 0;
    let mut first = f64::INFINITY;
    let mut last = 0.0_f64;
    let mut station = |p: (f64, f64)| {
        let dx = p.0 - arc.center.0;
        let dy = p.1 - arc.center.1;
        let u = (dx * arc.v.1 - dy * arc.v.0) / det;
        let v = (dy * arc.u.0 - dx * arc.u.1) / det;
        let mut q = ((v.atan2(u) - arc.start) * arc.sweep.signum()).rem_euclid(TAU);
        if TAU - q <= tol {
            q = 0.;
        }
        if !q.is_finite() || q > arc.sweep.abs() + tol {
            return None;
        }
        first = first.min(q);
        last = last.max(q);
        let j = ((q / step).floor() as usize).min(n - 1);
        let t = q - j as f64 * step;
        let angle = arc.start + arc.sweep.signum() * q;
        let on = arc.point(angle);
        if t > tol && t < step - tol {
            cuts.entry(j).or_default().push((t, on));
        }
        Some(if (p.0 - on.0).hypot(p.1 - on.1) <= eps {
            on
        } else {
            p
        })
    };
    for (i, span) in map.spans.iter().enumerate() {
        let mut stops = span.radial_stations(&arc, n)?;
        let end = map
            .spans
            .get(i + 1)
            .map_or(map.ends.len(), |next| next.first_chord);
        let start = span.first_chord;
        if start >= end || end > map.ends.len() {
            return None;
        }
        stops.extend_from_slice(&map.ends[start..end]);
        stops.sort_by(f64::total_cmp);
        stops.dedup_by(|x, y| (*x - *y).abs() < 32. * f64::EPSILON);
        samples += stops.len();
        if samples > 8192 {
            return None;
        }
        let mut k = start;
        let mut previous = station(segments.get(base + start)?.a)?;
        for w in stops.windows(2) {
            let (lo, hi) = (w[0], w[1]);
            while k < end && map.ends[k] <= lo + 32. * f64::EPSILON {
                k += 1;
            }
            if k >= end {
                return None;
            }
            let seg = *segments.get(base + k)?;
            let src = seg.origin?;
            if src.chord != [s, k] || src.interval != [0., 1.] {
                return None;
            }
            let range = map.interval(k, [0., 1.])?.local;
            let fraction = |t: f64| ((t - range[0]) / (range[1] - range[0])).clamp(0., 1.);
            let (p, delta_area, exact_len) = span.measure_piece(lo, hi)?;
            let pieces = parts.entry(base + k).or_default();
            let from = previous;
            let to = station((p[0], p[1]))?;
            previous = to;
            if hi == 1. && (p[0] - seg.b.0).hypot(p[1] - seg.b.1) > eps * 4. {
                return None;
            }
            pieces.push(OpenSeg {
                a: from,
                b: to,
                delta_area,
                exact_len,
                is_approx: true,
                origin: Some(src.portion(fraction(lo), fraction(hi))),
                ..seg.clone()
            });
        }
    }
    if last - first < step || parts.len() != map.ends.len() {
        return None;
    }
    for j in (first / step).floor() as usize..((last / step).ceil() as usize).min(n) {
        let seg = *segments.get(ab + j)?;
        let src = seg.origin?;
        if src.chord != [a, j] || src.interval != [0., 1.] {
            return None;
        }
        let cut = cuts.entry(j).or_default();
        cut.sort_by(|x, y| x.0.total_cmp(&y.0));
        cut.dedup_by(|x, y| (x.0 - y.0).abs() <= tol);
        let mut out = Vec::new();
        arc_overlap::split(seg, seg.src_arc?, cut, &mut out);
        // The spline is represented by chords in polygon overlay. Lifting
        // only the opposite arc would invert narrow strips. Keep both signed
        // integral corrections for the face measurement.
        for edge in &mut out {
            let sub = edge.src_arc?;
            let mid = (sub.start + sub.sweep * 0.5 - arc.start) * arc.sweep.signum();
            if mid >= first && mid <= last {
                edge.src_arc = None;
                edge.is_approx = true;
            }
        }
        parts.insert(ab + j, out);
    }
    Some(parts)
}
