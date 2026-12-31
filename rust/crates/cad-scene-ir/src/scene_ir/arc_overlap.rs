//! Give coincident projected arcs the same chord endpoints before line noding.
//! Sampling each arc independently otherwise creates alternating crossings
//! along a single curve. Keep all contributors for layer and source queries.
use super::{ArcMetric, OpenSeg, PolyCurveSeg};
use crate::memory_budget::{reserve, Reservation};
use crate::transform::ProjectedArc;
use rstar::{primitives::GeomWithData, RTree, AABB};
use std::f64::consts::{PI, TAU};

type Point = (f64, f64);

// Equal centers and equal M M^T identify the same ellipse independently
// of the basis orientation. Use roundoff, never the drafting gap tolerance.
pub(super) fn same_conic(a: ProjectedArc, b: ProjectedArc, scale: f64) -> bool {
    let tol = 128. * f64::EPSILON * scale;
    if (a.center.0 - b.center.0).abs() > tol || (a.center.1 - b.center.1).abs() > tol {
        return false;
    }
    let shape = |c: ProjectedArc| {
        [
            c.u.0.hypot(c.v.0),
            c.u.1.hypot(c.v.1),
            (c.u.0 / scale) * c.u.1 + (c.v.0 / scale) * c.v.1,
        ]
    };
    shape(a)
        .into_iter()
        .zip(shape(b))
        .all(|(x, y)| (x - y).abs() <= tol)
}

const ANGLE_ROUNDOFF: f64 = 128. * f64::EPSILON * TAU;

/// All members must already have the same support. Map their parameter bases
/// directly, without subtracting large world coordinates at the endpoints.
pub(super) fn covers_turn(
    reference: ProjectedArc,
    arcs: impl Iterator<Item = ProjectedArc>,
) -> bool {
    let mut intervals = Vec::new();
    for arc in arcs {
        let sign = reference.det().signum();
        let x = sign * (reference.v.1 * arc.u.0 - reference.v.0 * arc.u.1);
        let y = sign * (reference.u.0 * arc.u.1 - reference.u.1 * arc.u.0);
        let direction = sign * arc.det().signum();
        let sweep = direction * arc.sweep;
        let lo = (y.atan2(x) + direction * arc.start + sweep.min(0.)).rem_euclid(TAU);
        let hi = lo + sweep.abs();
        intervals.push((lo, hi.min(TAU)));
        if hi > TAU {
            intervals.push((0., hi - TAU));
        }
    }
    intervals.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    let mut end = 0.;
    for (lo, hi) in intervals {
        if lo > end + ANGLE_ROUNDOFF {
            return false;
        }
        end = hi.max(end);
    }
    end >= TAU - ANGLE_ROUNDOFF
}

/// Preserve the individual edges for lineage, but give a single-turn closed
/// bulge chain the same containment certificate as a native circle/ellipse.
pub(super) fn full_conic(segments: &[PolyCurveSeg]) -> Option<ProjectedArc> {
    let arc_of = |segment: &PolyCurveSeg| match *segment {
        PolyCurveSeg::Arc(a) | PolyCurveSeg::Shallow(a, _) => Some(a),
        PolyCurveSeg::Line(..) => None,
    };
    let first = arc_of(segments.first()?)?;
    let (_, scale) = first.crossing_frame()?;
    let mut turn = 0.;
    for segment in segments {
        let arc = arc_of(segment)?;
        arc.crossing_frame()?;
        if !same_conic(first, arc, scale) || arc.sweep.signum() != first.sweep.signum() {
            return None;
        }
        turn += arc.sweep.abs();
    }
    let arcs = segments.iter().filter_map(arc_of);
    ((turn - TAU).abs() <= ANGLE_ROUNDOFF && covers_turn(first, arcs))
        .then_some(ProjectedArc { start: 0., sweep: TAU, ..first })
}

fn interior_angle(arc: ProjectedArc, p: Point, det: f64) -> Option<f64> {
    let dx = p.0 - arc.center.0;
    let dy = p.1 - arc.center.1;
    let x = (arc.v.1 * dx - arc.v.0 * dy) / det;
    let y = (arc.u.0 * dy - arc.u.1 * dx) / det;
    let angle = (arc.sweep.signum() * (y.atan2(x) - arc.start)).rem_euclid(TAU);
    let eps = 128. * f64::EPSILON;
    (angle > eps && angle < arc.sweep.abs() - eps).then_some(angle)
}

/// Whether `p` is within `gap` of the arc.
pub(super) fn on_arc(arc: ProjectedArc, p: Point, gap: f64) -> bool {
    let det = arc.det();
    let (dx, dy) = (p.0 - arc.center.0, p.1 - arc.center.1);
    let radius = (arc.v.1 * dx - arc.v.0 * dy).hypot(arc.u.0 * dy - arc.u.1 * dx) / det.abs();
    let near = |(x, y): Point| (p.0 - x).hypot(p.1 - y) <= gap;
    near((arc.center.0 + dx / radius, arc.center.1 + dy / radius))
        && (arc.full()
            || interior_angle(arc, p, det).is_some()
            || near(arc.point(arc.start))
            || near(arc.point(arc.start + arc.sweep)))
}

pub(super) fn split(
    seg: &OpenSeg,
    arc: ProjectedArc,
    cuts: &[(f64, Point)],
    out: &mut Vec<OpenSeg>,
) {
    let metric = ArcMetric::xy(arc.u, arc.v);
    let half = 0.5 * arc.sweep.abs();
    let mut start = seg.a;
    let mut prev = 0.;
    let mut t0 = 0.;
    for (angle, end) in cuts.iter().copied().chain([(arc.sweep.abs(), seg.b)]) {
        let part = ProjectedArc {
            start: arc.start + arc.sweep.signum() * prev,
            sweep: arc.sweep.signum() * (angle - prev),
            ..arc
        };
        // Inverse of chord_angle_offset on the original sampled chord.
        let t1 = if angle == arc.sweep.abs() {
            1.
        } else {
            (0.5 + 0.5 * (angle - half).sin() / half.sin()).clamp(0., 1.)
        };
        out.push(OpenSeg {
            a: start,
            b: end,
            src_arc: Some(part),
            origin: seg.origin.map(|s| s.portion(t0, t1)),
            delta_area: super::shallow::segment_area(part.det(), part.sweep),
            exact_len: metric.length(part.start, part.sweep),
            ..seg.clone()
        });
        start = end;
        t0 = t1;
        prev = angle;
    }
}

pub(super) struct Aligned {
    pub segments: Vec<OpenSeg>,
    _workspace: Vec<Reservation<'static>>,
}

pub(super) fn align(
    segments: &[OpenSeg],
    max_splits: usize,
    checks_left: &mut u64,
) -> Result<Option<Aligned>, String> {
    let eligible = |s: &OpenSeg| {
        s.src_arc
            .filter(|a| !s.is_approx && a.sweep.abs() < PI && a.crossing_frame().is_some())
    };
    let count = segments.iter().filter(|s| eligible(s).is_some()).count();
    if count < 2 {
        return Ok(None);
    }
    let _index = reserve("arc endpoints", count.saturating_mul(256))?;
    let mut endpoints = Vec::with_capacity(count * 2);
    for (i, seg) in segments.iter().enumerate() {
        if eligible(seg).is_some() {
            for (x, y) in [seg.a, seg.b] {
                endpoints.push(GeomWithData::new([x, y], i));
            }
        }
    }
    let tree = RTree::bulk_load(endpoints);
    let mut cuts = Vec::new();
    let mut workspace = Vec::new();
    let mut added = 0;
    let mut out = Vec::new();
    let mut from = 0;
    for (i, seg) in segments.iter().enumerate() {
        let Some(arc) = eligible(seg) else { continue };
        let Some((det, scale)) = arc.crossing_frame() else {
            continue;
        };
        let Some((x0, y0, x1, y1)) = arc.bbox() else {
            continue;
        };
        let tol = 256. * f64::EPSILON * scale;
        let bounds = AABB::from_corners([x0 - tol, y0 - tol], [x1 + tol, y1 + tol]);
        cuts.clear();
        for endpoint in tree.locate_in_envelope_intersecting(bounds) {
            if endpoint.data == i {
                continue;
            }
            *checks_left = checks_left
                .checked_sub(1)
                .ok_or_else(|| "loop_noding_budget_exceeded(arc_endpoint_checks)".to_owned())?;
            let other = &segments[endpoint.data];
            let [x, y] = *endpoint.geom();
            if [seg.a, seg.b]
                .iter()
                .any(|p| (x - p.0).abs() <= tol && (y - p.1).abs() <= tol)
            {
                continue;
            }
            if !other.src_arc.is_some_and(|b| same_conic(arc, b, scale)) {
                continue;
            }
            if let Some(q) = interior_angle(arc, (x, y), det) {
                cuts.push((q, (x, y)));
            }
        }
        if cuts.is_empty() {
            continue;
        }
        cuts.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        cuts.dedup_by(|a, b| (a.0 - b.0).abs() <= 128. * f64::EPSILON);
        added += cuts.len();
        if added > max_splits {
            return Err(format!("loop_noding_budget_exceeded(arc_splits={added})"));
        }
        let required = segments.len() + added;
        if required > out.capacity() {
            let target = required
                .max(out.capacity().saturating_mul(2))
                .min(segments.len().saturating_add(max_splits));
            workspace.push(reserve(
                "aligned arcs",
                (target - out.capacity()).saturating_mul(std::mem::size_of::<OpenSeg>()),
            )?);
            out.reserve_exact(target - out.len());
        }
        out.extend_from_slice(&segments[from..i]);
        split(seg, arc, &cuts, &mut out);
        from = i + 1;
    }
    if out.is_empty() {
        return Ok(None);
    }
    out.extend_from_slice(&segments[from..]);
    crate::cad_trace!("topo.shared_arc_samples","segments"=>segments.len(),"splits"=>added);
    Ok(Some(Aligned {
        segments: out,
        _workspace: workspace,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene_ir::EdgeSource;

    fn sample(row: usize, arc: ProjectedArc) -> OpenSeg {
        OpenSeg {
            origin: Some(EdgeSource::whole(row, 0)),
            src_arc: Some(arc),
            exact_len: ArcMetric::xy(arc.u, arc.v).length(arc.start, arc.sweep),
            delta_area: 0.5 * arc.det() * (arc.sweep - arc.sweep.sin()),
            ..OpenSeg::straight(
                arc.point(arc.start),
                arc.point(arc.start + arc.sweep),
                if row == 0 { "A" } else { "B" },
            )
        }
    }

    #[test]
    fn reversed_overlap_preserves_source_intervals_and_layers() {
        let a = ProjectedArc {
            center: (0., 0.),
            u: (2., 0.),
            v: (0., 1.),
            start: -0.4,
            sweep: 0.8,
        };
        let b = ProjectedArc {
            start: 0.7,
            sweep: -0.6,
            ..a
        };
        let edges = [sample(0, a), sample(1, b)];
        let result = align(&edges, 2, &mut 20).unwrap().unwrap();
        let parts = result.segments;
        assert_eq!(parts.len(), 4);
        assert_eq!(parts[1].a, parts[3].b);
        assert_eq!(parts[1].b, parts[3].a);
        for (row, pair) in parts.chunks_exact(2).enumerate() {
            assert!((pair[0].exact_len + pair[1].exact_len - edges[row].exact_len).abs() < 1e-12);
            for s in pair {
                let origin = s.origin.unwrap();
                assert_eq!(origin.chord, [row, 0]);
                assert_eq!(s.layer, edges[row].layer);
                let [lo, hi] = origin.arc_parameters(&[a, b][row]).unwrap();
                let sub = s.src_arc.unwrap();
                assert!((lo - sub.start).abs() < 1e-12 && (hi - lo - sub.sweep).abs() < 1e-12);
            }
        }
        assert!(align(&edges, 1, &mut 20).is_err());
        assert!(align(&edges, 2, &mut 0).is_err());
        let shifted = ProjectedArc {
            center: (1e-10, 0.),
            ..b
        };
        assert!(align(&[sample(0, a), sample(1, shifted)], 2, &mut 20)
            .unwrap()
            .is_none());
    }
}
