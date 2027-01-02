//! Revisit only graph edges whose distinct spline sources have measurable separation.
//! Source fractions stay relative to the scene sample, including on reversed faces.
use super::{EdgeSource, NormalizedScene, OpenSeg, StitchedCycleLocal};
use crate::curves::SplineSpan;
use curvo::prelude::{
    CurveIntersectionSolverOptions, HasIntersection, Intersects, NurbsCurve2D, Split,
};
use nalgebra::Point3;
use rstar::{Envelope, AABB};
use std::collections::{BTreeMap, BTreeSet};

mod bracket;
mod line_contacts;
mod lenses;
mod metrics;
pub(super) use metrics::{integrate_partition, integrate_walk};
pub(super) use line_contacts::{line_contacts, split_at_contacts};

type Chord = [usize; 2];
type Point = (f64, f64);
type Curve = NurbsCurve2D<f64>;
const MAX_CHORDS: usize = 64;
const MAX_PAIRS: usize = 128;

// Curvo scales the distance by the smaller nonzero curve size internally.
pub(super) const RELATIVE_DISTANCE: f64 = 1e-10;

pub(super) fn intersection_options() -> CurveIntersectionSolverOptions<f64> {
    CurveIntersectionSolverOptions::default()
        .with_minimum_distance(RELATIVE_DISTANCE)
        .with_step_size_tolerance(1e-13)
        .with_cost_tolerance(1e-25)
}

pub(super) fn control_bounds(curve: &Curve) -> AABB<[f64; 2]> {
    let bounds = curvo::prelude::BoundingBox::from(curve);
    AABB::from_corners([bounds.min().x, bounds.min().y], [bounds.max().x, bounds.max().y])
}

struct Piece {
    curve: Curve,
    bounds: AABB<[f64; 2]>,
    interval: [f64; 2],
    domain: [f64; 2],
    cuts: Vec<(f64, Point)>,
}

fn span(scene: &NormalizedScene, src: EdgeSource) -> Option<&SplineSpan> {
    let map = scene.entities.get(src.chord[0])?.spline_map.as_ref()?;
    let range = src.spline_parameters(scene)?;
    map.spans.get(
        map.spans
            .binary_search_by_key(&range.span, |s| s.index)
            .ok()?,
    )
}

pub(super) fn curve(span: &SplineSpan, offset: [f64; 2], range: [f64; 2]) -> Option<Curve> {
    span.with_controls_xyw(|net| curve_from_controls(net, offset, range))?
}

/// Evaluate one native knot span using the same weighted control net as
/// scene intersections. The parameter is local to the selected span.
pub fn evaluate_span(span: &SplineSpan, t: f64) -> Option<[f64; 2]> {
    if !(0.0..=1.0).contains(&t) {
        return None;
    }
    let origin = span.with_controls_xyw(|net| net.first().copied())??;
    let [x, y, _] = origin;
    let c = curve(span, [x, y], [0., 1.])?;
    if t == 0. || t == 1. {
        let [a, b, _] = span.with_controls_xyw(|net| {
            if t == 0. { net.first().copied() } else { net.last().copied() }
        })??;
        return Some([a, b]);
    }
    let p = c.point_at(t);
    let result = [x + p.x, y + p.y];
    result.iter().all(|v| v.is_finite()).then_some(result)
}

fn curve_from_controls(controls: &[[f64; 3]], offset: [f64; 2], [lo, hi]: [f64; 2]) -> Option<Curve> {
    let n = controls.len();
    if !(2..=4).contains(&n) || !(0. <= lo && lo < hi && hi <= 1.) {
        return None;
    }
    let scale = controls.iter().map(|p| p[2]).fold(0., f64::max);
    let pts: Vec<_> = controls
        .iter()
        .map(|&[x, y, w]| {
            let w = w / scale;
            Point3::new((x - offset[0]) * w, (y - offset[1]) * w, w)
        })
        .collect();
    if pts.iter().any(|p| p.z <= 0. || !p.coords.iter().all(|v| v.is_finite())) {
        return None;
    }
    let mut knots = vec![0.; 2 * n];
    knots[n..].fill(1.);
    let mut c = Curve::try_new(n - 1, pts, knots).ok()?;
    if lo > 0. {
        c = c.try_split(lo).ok()?.1;
    }
    if hi < 1. {
        c = c.try_split(hi).ok()?.0;
    }
    (c.knots_domain() == (lo, hi)).then_some(c)
}

// Bound the swept area between a source subarc and the actual graph chord.
// Two triangles account for the joins between their respective endpoints.
fn arc_chord_bound(
    arc: &crate::transform::ProjectedArc,
    src: EdgeSource,
    a: [f64; 2],
    b: [f64; 2],
) -> Result<f64, &'static str> {
    let [start, end] = src.arc_parameters(arc).ok_or("invalid_arc_span")?;
    let sweep = (end - start).abs();
    if !(sweep > 0. && sweep <= std::f64::consts::PI) {
        return Err("invalid_arc_span");
    }
    let (p, q) = (arc.point(start), arc.point(end));
    let joins = super::orient2d_pt(a.into(), p, q).abs()
        + super::orient2d_pt(a.into(), q, b.into()).abs();
    Ok(arc.det().abs() * sweep.powi(3) / 12. + joins / 2.)
}

// Trace-only scratch. A face can walk a long polyline in either direction.
// Keep one end offset per native segment, never a copy of the sampled arcs.
pub(super) struct SamplingBudget {
    splines: usize,
    segments: usize,
    row: Option<usize>,
    ends: Vec<usize>,
}

impl SamplingBudget {
    pub(super) fn new() -> Self {
        Self { splines: 150_000, segments: 150_000, row: None, ends: Vec::new() }
    }

    fn slot(
        &mut self,
        [row, chord]: Chord,
        parts: &[super::PolyCurveSeg],
        count: usize,
    ) -> Result<(usize, Option<crate::transform::ProjectedArc>), &'static str> {
        if self.row != Some(row) {
            self.segments = self.segments.checked_sub(parts.len()).ok_or("polyline_evidence_budget")?;
            self.row = None;
            self.ends.clear();
            let mut end = 0;
            for part in parts {
                end += super::open_poly_steps(part);
                self.ends.push(end);
            }
            if end != count {
                return Err("missing_polyline_slot");
            }
            self.row = Some(row);
        }
        let vertex = self.ends.partition_point(|&end| end <= chord);
        let part = parts.get(vertex).ok_or("missing_polyline_slot")?;
        let arc = match *part {
            super::PolyCurveSeg::Line(..) => None,
            super::PolyCurveSeg::Arc(a) | super::PolyCurveSeg::Shallow(a, _) => {
                let n = super::open_poly_steps(part);
                let start = self.ends[vertex] - n;
                Some(super::arc_sample_interval(a, chord - start, n))
            }
        };
        Ok((vertex, arc))
    }
}

// Explicitly check the native bulge. A nonzero bulge can occupy one sample
// slot even when it was too small to produce a PolyCurveSeg::Arc.
fn sampled_source(
    e: &super::SceneEntity,
    [row, chord]: Chord,
    budget: &mut SamplingBudget,
) -> Result<Option<crate::transform::ProjectedArc>, &'static str> {
    use super::spatial::Geometry;
    let n = e.points.len().saturating_sub(1);
    if e.closed || chord >= n {
        return Err("invalid_source_chord");
    }
    if e.etype == "LINE" && n == 1 {
        return Ok(None);
    }
    let arc = match e.etype.as_str() {
        "ARC" | "ELLIPSE" => e.projected_arc.as_deref().map(|a| super::arc_sample_interval(*a, chord, n)),
        "POLYLINE" | "LWPOLYLINE" => {
            let spatial = e.spatial.as_ref().ok_or("missing_polyline_source")?;
            match spatial.geometry.as_ref() {
                Geometry::Polyline { vertices, closed: false } if vertices.len() == n + 1 => return Ok(None),
                Geometry::Planar { xy_bulge, closed: false, .. } => {
                    let (vertex, part) = if let Some(parts) = &e.curve_segments {
                        if parts.len() != xy_bulge.len().saturating_sub(1) {
                            return Err("missing_polyline_slot");
                        }
                        budget.slot([row, chord], parts, n)?
                    } else if xy_bulge.len() == n + 1 {
                        (chord, None)
                    } else {
                        return Err("missing_polyline_slot");
                    };
                    if part.is_none() && xy_bulge.get(vertex).is_some_and(|v| v[2] == 0.) {
                        return Ok(None);
                    }
                    part
                }
                _ => return Err("unsupported_polyline_source"),
            }
        }
        _ => return Err("unsupported_sampled_source"),
    };
    arc.filter(|_| e.seg_curvatures.len() == n && e.seg_curvatures[chord].1 > 0.)
        .map(Some).ok_or("missing_arc_interval")
}

// Equality of graph endpoints alone does not identify a Bezier subcurve.
// Compare the original directed interval and the entire placed control net.
pub(super) fn same_piece(scene: &NormalizedScene, a: EdgeSource, b: EdgeSource) -> bool {
    let (Some(x), Some(y)) = (a.spline_parameters(scene), b.spline_parameters(scene)) else {
        return false;
    };
    if x.local != y.local || x.interpolated || y.interpolated || x.projected != y.projected {
        return false;
    }
    let (Some(first), Some(second)) = (span(scene, a), span(scene, b)) else {
        return false;
    };
    first.with_controls_xyw(|p| second.with_controls_xyw(|q| p == q)) == Some(Some(true))
}

/// The graph chord and the corresponding positive-weight Bezier lie in
/// the convex hull of the two graph endpoints and the restricted control net.
/// Sum the hull areas before any cancellation across different edges.
pub(super) fn sampled_ring_bound(
    scene: &NormalizedScene,
    pts: &[[f64; 2]],
    origins: &super::LoopOrigins,
    budget: &mut SamplingBudget,
) -> Result<f64, &'static str> {
    use geo::{Area, ConvexHull, MultiPoint};
    if pts.len() < 3 || origins.edges.len() < pts.len() {
        return Err("missing_or_coincident_edges");
    }
    let mut area = 0.;
    let mut pos = 0;
    let mut visited = 0;
    for (i, group) in origins.edges.chunk_by(|a, b| a.0 == b.0).enumerate() {
        let (index, src) = group[0];
        if index != i {
            return Err("ambiguous_edge_order");
        }
        if i >= pts.len() {
            return Err("invalid_edge_index");
        }
        let prev = if pos == 0 { origins.edges.len() - 1 } else { pos - 1 };
        pos += group.len();
        visited += 1;
        let e = scene.entities.get(src.chord[0]).ok_or("missing_row")?;
        if e.etype != "SPLINE" {
            let part = sampled_source(e, src.chord, budget)?;
            for &(_, other) in &group[1..] {
                let row = scene.entities.get(other.chord[0]).ok_or("missing_row")?;
                if sampled_source(row, other.chord, budget).ok() != Some(part)
                    || (part.is_some() && src.interval != other.interval)
                {
                    return Err("missing_or_coincident_edges");
                }
            }
            if let Some(arc) = part {
                area += arc_chord_bound(&arc, src, pts[i], pts[(i + 1) % pts.len()])?;
            }
            continue;
        }
        if !group[1..].iter().all(|&(_, other)| same_piece(scene, src, other)) {
            return Err("missing_or_coincident_edges");
        }
        if budget.splines == 0 || cad_kernel::request_ctx::request_cancelled() {
            return Err("spline_evidence_budget");
        }
        budget.splines -= 1;
        let range = src.spline_parameters(scene).ok_or("missing_spline_parameters")?;
        if range.interpolated {
            return Err("unverified_spline_interval");
        }
        // Kurbo's projected interior parameters only partition the span.
        // At each such point the adjacent curve must use the very same
        // parameter, so the joins to the graph endpoint cancel in pairs.
        if range.projected {
            let forward = src.interval == [0., 1.];
            for (end, neighbor) in [(0, prev), (1, pos % origins.edges.len())] {
                let t = range.local[end];
                if t == 0. || t == 1. {
                    continue;
                }
                // Contributions on the preceding edge need not end with the
                // same source that starts this edge. Search that edge only.
                let edge = origins.edges[neighbor].0;
                let continues = |&(id, other): &(usize, EdgeSource)| {
                    let contiguous = if forward == (end == 1) {
                        src.chord[1].checked_add(1) == Some(other.chord[1])
                    } else {
                        other.chord[1].checked_add(1) == Some(src.chord[1])
                    };
                    id == edge && contiguous && other.chord[0] == src.chord[0]
                        && other.interval == src.interval
                        && other.spline_parameters(scene).is_some_and(|next| {
                            next.span == range.span && next.local[1 - end] == t
                        })
                };
                let matched = if end == 0 {
                    origins.edges[..=neighbor].iter().rev().take_while(|p| p.0 == edge).any(continues)
                } else {
                    origins.edges[neighbor..].iter().take_while(|p| p.0 == edge).any(continues)
                };
                if !matched {
                    return Err("discontinuous_spline_interval");
                }
            }
        }
        if (range.local[0] < range.local[1]) != (src.interval[0] < src.interval[1]) {
            return Err("nonmonotone_spline_interval");
        }
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        let mut local = range.local;
        local.sort_by(f64::total_cmp);
        let piece = span(scene, src).and_then(|s| curve(s, a, local))
            .ok_or("unsupported_spline_controls")?;
        let mut hull = Vec::with_capacity(piece.control_points().len() + 2);
        hull.push(geo::Point::new(0., 0.));
        hull.push(geo::Point::new(b[0] - a[0], b[1] - a[1]));
        for p in piece.control_points() {
            let (x, y) = (p.x / p.z, p.y / p.z);
            if !(p.z > 0. && x.is_finite() && y.is_finite()) {
                return Err("invalid_spline_control");
            }
            hull.push(geo::Point::new(x, y));
        }
        area += MultiPoint(hull).convex_hull().unsigned_area();
    }
    if visited != pts.len() {
        return Err("missing_or_coincident_edges");
    }
    area.is_finite().then_some(area).ok_or("nonfinite_sampling_bound")
}

fn tangent_sine(a: &Curve, u: f64, b: &Curve, v: f64) -> f64 {
    let ta = a.tangent_at(u);
    let tb = b.tangent_at(v);
    ta.perp(&tb).abs() / (ta.norm() * tb.norm())
}

const MIN_CROSSING_SINE: f64 = 1e-6;

fn checked_hit(
    a: &Piece, b: &Piece, u: f64, v: f64, tol: f64,
) -> Result<(Point, f64, f64), &'static str> {
    if !(a.interval[0]..=a.interval[1]).contains(&u)
        || !(b.interval[0]..=b.interval[1]).contains(&v)
    {
        return Err("outside_span");
    }
    let (pa, pb) = (a.curve.point_at(u), b.curve.point_at(v));
    let residual = (pa - pb).norm();
    if !residual.is_finite() || residual > tol {
        return Err("invalid_residual");
    }
    let pt = ((pa.x + pb.x) * 0.5, (pa.y + pb.y) * 0.5);
    Ok((pt, residual, tangent_sine(&a.curve, u, &b.curve, v)))
}

#[cfg(any(test, feature = "test-probes"))]
pub fn replay_pair_cases(
    cases: &[[(Vec<[f64; 3]>, [f64; 2]); 2]],
) -> Result<Vec<serde_json::Value>, String> {
    use serde_json::json;
    if cases.is_empty() {
        return Err("empty replay cases".to_string());
    }
    let mut rows = Vec::new();
    for pair in cases {
        let [x, y, _] = pair[0]
            .0
            .first()
            .copied()
            .ok_or_else(|| "empty control polygon".to_string())?;
        let mut curves_vec = Vec::with_capacity(2);
        for (net, range) in pair {
            let c = curve_from_controls(net, [x, y], *range)
                .ok_or_else(|| "invalid control curve".to_string())?;
            curves_vec.push(c);
        }
        let [c0, c1]: [Curve; 2] = curves_vec
            .try_into()
            .map_err(|_| "expected pair of curves".to_string())?;
        let curves = [c0, c1];
        for order in [[0, 1], [1, 0]] {
            let [a, b] = order.map(|i| &curves[i]);
            let hits = a
                .find_intersection(b, Some(intersection_options()))
                .map_err(|e| format!("intersection failed: {e:?}"))?;
            let mut samples = Vec::new();
            for hit in hits {
                let params = [hit.a().1, hit.b().1];
                let [u, v] = order.map(|i| params[i]);
                let [a, b] = &curves;
                let residual = (a.point_at(u) - b.point_at(v)).norm();
                let sine = tangent_sine(a, u, b, v);
                if !residual.is_finite() || !sine.is_finite() {
                    return Err("non-finite residual or sine".to_string());
                }
                samples.push(json!({"parameters":[u,v],"residual":residual,
                    "abs_sine":sine,"passes_angle":sine > MIN_CROSSING_SINE}));
            }
            let crossing = bracket::crossing(a, b).map(|params| {
                let [u, v] = order.map(|i| params[i]);
                let [a, b] = &curves;
                let p = a.point_at(u);
                json!({"parameters":[u,v],"residual":(p-b.point_at(v)).norm(),
                    "xy":[p.x+x,p.y+y],"abs_sine":tangent_sine(a,u,b,v)})
            });
            rows.push(json!({"order":order,"samples":samples,"crossing":crossing}));
        }
    }
    Ok(rows)
}

impl Piece {
    fn new(scene: &NormalizedScene, key: Chord, offset: [f64; 2]) -> Option<Self> {
        let src = EdgeSource::whole(key[0], key[1]);
        let interval = src.spline_parameters(scene)?.local;
        let s = span(scene, src)?;
        let curve = curve(s, offset, interval)?;
        Some(Self {
            bounds: control_bounds(&curve),
            curve,
            interval,
            domain: s.domain,
            cuts: vec![],
        })
    }
    fn original(&self, t: f64) -> f64 {
        self.domain[0] + (self.domain[1] - self.domain[0]) * t
    }
    fn emit(&mut self, seg: &OpenSeg, out: &mut Vec<OpenSeg>, tol: f64) -> Option<()> {
        let src = seg.origin?;
        let [lo, hi] = self.interval;
        self.cuts.push((lo, seg.a));
        self.cuts.push((hi, seg.b));
        self.cuts.sort_by(|a, b| a.0.total_cmp(&b.0));
        let (mut last_t, mut last_p) = (lo, seg.a);
        for &(t, p) in &self.cuts {
            if !t.is_finite() || !(lo..=hi).contains(&t) {
                return None;
            }
            if (last_p.0 - p.0).hypot(last_p.1 - p.1) <= tol {
                continue;
            }
            if t <= last_t {
                return None;
            }
            // Two distinct arcs can join the same pair of graph nodes.
            // Keep interior curve samples so a lens has separate graph paths.
            let mut start = last_p;
            let mut a = last_t;
            for i in 1..=8 {
                let b = if i == 8 {
                    t
                } else {
                    last_t + (t - last_t) * (i as f64 / 8.)
                };
                if b <= a {
                    return None;
                }
                let q = self.curve.point_at(b);
                if !q.x.is_finite() || !q.y.is_finite() {
                    return None;
                }
                let end = if i == 8 { p } else { (q.x, q.y) };
                out.push(OpenSeg {
                    a: start,
                    b: end,
                    origin: Some(src.portion((a - lo) / (hi - lo), (b - lo) / (hi - lo))),
                    delta_area: 0.,
                    exact_len: 0.,
                    src_arc: None,
                    is_approx: true,
                    ..seg.clone()
                });
                start = end;
                a = b;
            }
            (last_t, last_p) = (t, p);
        }
        Some(())
    }
}

fn separated(
    scene: &NormalizedScene,
    f: &StitchedCycleLocal,
    offset: [f64; 2],
    tol: f64,
    g: &[(usize, EdgeSource)],
) -> bool {
    if g.len() < 2 {
        return false;
    }
    let edge = g[0].0;
    let points =
        [f.pts[edge], f.pts[(edge + 1) % f.pts.len()]].map(|[x, y]| [x + offset[0], y + offset[1]]);
    let at = |src: EdgeSource, t: f64| -> Option<f64> {
        let range = src.spline_parameters(scene)?;
        Some(
            span(scene, src)?
                .section(range.local, points, t)
                .ok()?
                .offset,
        )
    };
    [0.25, 0.5, 0.75].into_iter().any(|t| {
        let mut first = None;
        for (_, src) in g {
            let Some(value) = at(*src, t) else { continue };
            let (row, u) = *first.get_or_insert((src.chord[0], value));
            if row != src.chord[0] && (value - u).abs() > tol * 16. {
                return true;
            }
        }
        false
    })
}

pub(super) struct Precision {
    pub(super) keys: BTreeSet<Chord>,
    /// Only skip a pair if its two curves were explicitly noded against each other.
    pub(super) already_noded: bool,
    pub(super) tol: f64,
}
impl Precision {
    pub(super) fn contains(&self, seg: &OpenSeg) -> bool {
        seg.origin.is_some_and(|s| self.keys.contains(&s.chord))
    }
}

pub(super) fn refine(
    scene: &NormalizedScene,
    segs: &[OpenSeg],
    faces: &[StitchedCycleLocal],
    offset: [f64; 2],
    eps: f64,
) -> Option<Vec<StitchedCycleLocal>> {
    let tol = (eps * 1e-5).max(64. * f64::EPSILON * offset[0].abs().max(offset[1].abs()));
    if !(tol > 0. && tol < eps) {
        return None;
    }
    let mut keys = BTreeSet::new();
    for f in faces {
        if f.origins.edges.len() <= f.pts.len() || f.pts.is_empty() {
            continue;
        }
        let mut nearby = BTreeSet::new();
        for group in f.origins.edges.chunk_by(|a, b| a.0 == b.0) {
            if separated(scene, f, offset, tol, group) {
                let i = group[0].0;
                let n = f.pts.len();
                nearby.extend([(i + n - 1) % n, i, (i + 1) % n]);
            }
        }
        for (edge, s) in &f.origins.edges {
            if !nearby.contains(edge) {
                continue;
            }
            if scene.entities[s.chord[0]].spline_map.is_some() {
                keys.insert(s.chord);
            }
            if keys.len() > MAX_CHORDS {
                crate::cad_trace!("topo.spline_budget","chords"=>keys.len());
                return None;
            }
        }
    }
    if keys.is_empty() {
        return None;
    }
    if segs.iter().any(|s| s.origin.is_some_and(|o| keys.contains(&o.chord) && o.interval != [0., 1.])) {
        crate::cad_trace!("topo.spline_fallback","reason"=>"already_subdivided");
        return None;
    }
    crate::cad_trace!("topo.spline_partition","segments"=>segs.len(),"chords"=>keys,"tol"=>tol,"snap"=>eps);
    let mut pieces = BTreeMap::new();
    for &key in &keys {
        let Some(piece) = Piece::new(scene, key, offset) else {
            crate::cad_trace!("topo.spline_fallback","reason"=>"unsupported_span","chord"=>key);
            return None;
        };
        pieces.insert(key, piece);
    }
    let mut pairs = 0;
    let mut cuts = Vec::new();
    let mut recovered = Vec::new();
    for (&ka, a) in &pieces {
        for (&kb, b) in pieces.range((std::ops::Bound::Excluded(ka), std::ops::Bound::Unbounded)) {
            if ka[0] == kb[0] {
                continue;
            }
            if !a.bounds.intersects(&b.bounds) {
                continue;
            }
            pairs += 1;
            if pairs > MAX_PAIRS {
                crate::cad_trace!("topo.spline_budget","pairs"=>pairs);
                return None;
            }
            let hits = match a.curve.find_intersection(&b.curve, Some(intersection_options())) {
                Ok(hits) => hits,
                Err(err) => {
                    crate::cad_trace!("topo.spline_fallback","reason"=>"solver_error",
                        "chords"=>[ka,kb],"error"=>err.to_string());
                    return None;
                }
            };
            crate::cad_trace!("topo.spline_pair","chords"=>[ka,kb],"hits"=>hits.len());
            if hits.len() > 9 {
                crate::cad_trace!("topo.spline_fallback","reason"=>"ambiguous_hits",
                    "chords"=>[ka,kb],"hits"=>hits.len());
                return None;
            }
            let single = hits.len() == 1;
            for hit in hits {
                let (u, v) = (hit.a().1, hit.b().1);
                let (pt, residual, sine) = match checked_hit(a, b, u, v, tol) {
                    Ok(hit) => hit,
                    Err(reason) => {
                        crate::cad_trace!("topo.spline_fallback","reason"=>reason,
                            "chords"=>[ka,kb],"local"=>[u,v],"tol"=>tol);
                        return None;
                    }
                };
                // An unresolved tangency may return a cloud of near-zero
                // residuals. Preserve the existing endpoint, never split the cloud.
                if !sine.is_finite() || sine <= MIN_CROSSING_SINE {
                    crate::cad_trace!("topo.spline_tangent","chords"=>[ka,kb],"local"=>[u,v],"sine"=>sine);
                    if single && sine.is_finite() {
                        if let Some(hit) = bracket::recover(scene, [ka,kb], [a,b], [u,v], tol) {
                            recovered.push(hit);
                        }
                    }
                    continue;
                }
                crate::cad_trace!("topo.spline_hit","chords"=>[ka,kb],"local"=>[u,v],"parameters"=>[a.original(u),b.original(v)],"point"=>[pt.0+offset[0],pt.1+offset[1]],"residual"=>residual);
                cuts.extend([(ka, u, pt), (kb, v, pt)]);
            }
        }
    }
    let original_count = cuts.len();
    for hit in &recovered {
        let paired = hit.paired(&recovered, tol);
        crate::cad_trace!("topo.spline_bracket","chords"=>[hit.trunk,hit.arm],
            "local"=>hit.parameters,"paired"=>paired,"residual"=>hit.residual,
            "point"=>[hit.point.0+offset[0],hit.point.1+offset[1]]);
        if paired {
            let [u,v] = hit.parameters;
            cuts.extend([(hit.trunk,u,hit.point),(hit.arm,v,hit.point)]);
        }
    }
    // In case a graph endpoint or another cut absorbs only one of the
    // paired intersections, keep the pre-recovery subdivision intact.
    let extra = &cuts[original_count..];
    let conflict = extra.iter().any(|&(key, t, point)| {
        let close = |p: Point| (p.0 - point.0).hypot(p.1 - point.1) <= tol;
        cuts[..original_count].iter().any(|&(k, u, p)| {
            key == k && (u == t || close(p))
        }) || segs.iter().filter(|s| s.origin.is_some_and(|o| o.chord == key))
            .any(|s| close(s.a) || close(s.b))
    });
    if conflict {
        crate::cad_trace!("topo.spline_fallback","reason"=>"cut_conflict","cuts"=>extra.len());
        cuts.truncate(original_count);
    }
    #[cfg(any(test, feature = "test-probes"))]
    if let Some(request) = super::layer_probe::spline_cuts() {
        for ([ka, kb], [u, v], xy) in request {
            let (Some(a), Some(b)) = (pieces.get(&ka), pieces.get(&kb)) else {
                continue;
            };
            assert!(ka[0] != kb[0] && a.interval[0] < u && u < a.interval[1]
                    && b.interval[0] < v && v < b.interval[1]);
            let (pa, pb) = (a.curve.point_at(u), b.curve.point_at(v));
            let residual = (pa - pb).norm();
            let pt = ((pa.x + pb.x) * 0.5, (pa.y + pb.y) * 0.5);
            assert!(residual <= tol && (pt.0 + offset[0] - xy[0]).hypot(pt.1 + offset[1] - xy[1]) <= tol);
            crate::cad_trace!("topo.spline_trial","chords"=>[ka,kb],"local"=>[u,v],
                "point"=>[pt.0+offset[0],pt.1+offset[1]],"residual"=>residual,"tol"=>tol);
            cuts.extend([(ka, u, pt), (kb, v, pt)]);
        }
    }
    let capacity = segs.len().checked_add((keys.len() + cuts.len()) * 8)?;
    let _guard = crate::memory_budget::reserve(
        "spline partition",
        capacity.checked_mul(std::mem::size_of::<OpenSeg>())?,
    )
    .map_err(|err| {
        crate::cad_trace!("topo.spline_fallback","reason"=>"memory_budget","error"=>err.to_string());
    }).ok()?;
    for &(k, t, p) in &cuts {
        pieces.get_mut(&k)?.cuts.push((t, p));
    }
    let mut refined = Vec::with_capacity(capacity);
    for s in segs {
        if let Some(piece) = s.origin.and_then(|o| pieces.get_mut(&o.chord)) {
            if piece.emit(s, &mut refined, tol).is_none() {
                crate::cad_trace!("topo.spline_fallback","reason"=>"invalid_subdivision",
                    "chord"=>s.origin.map(|o|o.chord));
                return None;
            }
        } else {
            refined.push(s.clone());
        }
    }
    if cuts[original_count..].iter().any(|&(key, _, p)| {
        !refined.iter().any(|s| s.origin.is_some_and(|o| o.chord == key) && s.b == p)
    }) {
        crate::cad_trace!("topo.spline_fallback","reason"=>"incomplete_pair");
        return None;
    }
    let precision = Precision { keys, tol, already_noded: true };
    let (result, truncated, err) = super::extract_cycles_from_open_segments_local_with_limits(
        &refined,
        eps,
        eps,
        eps * eps,
        Some(super::noding_budget_ms()),
        1_500_000,
        None,
        super::FacePolicy::default(),
        Some(&precision),
    );
    crate::cad_trace!("topo.spline_rebuild","before"=>faces.len(),"after"=>result.len(),"truncated"=>truncated,"reason"=>err);
    if truncated || err.is_some() {
        return None;
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::{entities::Spline, Vector3};

    #[test]
    fn polyline_slots_match_forward_walk_in_both_directions() {
        use super::super::{open_poly_intervals, PolyCurveSeg};
        let arc = crate::transform::ProjectedArc {
            center: (3., 2.), u: (1., 0.), v: (0., 4.), start: 0., sweep: -2.,
        };
        let line = PolyCurveSeg::Line([0.; 2], [0.; 2]);
        let parts = [line, PolyCurveSeg::Arc(arc), line, PolyCurveSeg::Arc(arc)];
        let expected: Vec<_> = open_poly_intervals(&parts).collect();
        let mut budget = SamplingBudget::new();
        budget.segments = parts.len();
        for i in (0..expected.len()).rev().chain(0..expected.len()) {
            let (vertex, part) = budget.slot([0, i], &parts, expected.len()).unwrap();
            assert_eq!(vertex, expected[i].0);
            let angles = |a: crate::transform::ProjectedArc| [a.start, a.sweep];
            assert_eq!(part.map(angles), expected[i].1.map(angles));
        }
        assert_eq!(budget.slot([1, 0], &parts, expected.len()).unwrap_err(), "polyline_evidence_budget");
        assert_eq!(SamplingBudget::new().slot([0, 0], &parts, 3).unwrap_err(), "missing_polyline_slot");
    }

    #[test]
    fn arc_sampling_covers_trimmed_and_reversed_affine_arcs() {
        use crate::transform::ProjectedArc;
        let src = EdgeSource::whole(0, 0).portion(0.25, 0.875);
        for sweep in [-0.35, 0.35] {
            let arc = ProjectedArc {
                center: (17., -3.), u: (4., 1.), v: (0., -2.), start: 0.25, sweep,
            };
            let [s, t] = src.arc_parameters(&arc).unwrap();
            let (a, b) = (arc.point(s).into(), arc.point(t).into());
            let exact = 0.5 * arc.det().abs() * ((t - s) - (t - s).sin()).abs();
            let bound = arc_chord_bound(&arc, src, a, b).unwrap();
            assert!(bound >= exact && bound < exact * 1.01);
            assert_eq!(arc_chord_bound(&arc, src.oriented(true), b, a), Ok(bound));
            let moved = [b[0] + 0.5, b[1]];
            let join = 0.25 * (b[1] - a[1]).abs();
            assert!(arc_chord_bound(&arc, src, a, moved).unwrap() >= exact + join);
        }
    }

    #[test]
    fn accepted_intersections_require_both_trimmed_domains_and_residual() {
        let piece = |p, q| {
            let curve = curve_from_controls(&[p, q], [0., 0.], [0.25, 0.75]).unwrap();
            Piece {
                bounds: control_bounds(&curve), curve, interval: [0.25, 0.75],
                domain: [0., 1.], cuts: Vec::new(),
            }
        };
        let a = piece([0., 0., 1.], [1., 0., 1.]);
        let b = piece([0.5, -1., 1.], [0.5, 1., 1.]);
        let ((x, y), residual, sine) = checked_hit(&a, &b, 0.5, 0.5, 1e-9).unwrap();
        assert!((x - 0.5).hypot(y) <= f64::EPSILON);
        assert!(residual <= f64::EPSILON && (sine - 1.).abs() <= f64::EPSILON);
        for (u, v) in [(0.249, 0.5), (0.5, 0.751), (f64::NAN, 0.5)] {
            assert_eq!(checked_hit(&a, &b, u, v, 1e-9), Err("outside_span"));
        }
        assert_eq!(checked_hit(&a, &b, 0.51, 0.5, 1e-9), Err("invalid_residual"));
        let near = piece([0., -1e-8, 1.], [1., 1e-8, 1.]);
        assert!(checked_hit(&a, &near, 0.5, 0.5, 1e-9).unwrap().2 < MIN_CROSSING_SINE);
    }

    #[test]
    fn weighted_trim_keeps_parameter_after_placement() {
        let mut spline = Spline::from_control_points(
            2,
            vec![
                Vector3::new(1., 0., 0.),
                Vector3::new(1., 1., 0.),
                Vector3::new(0., 1., 0.),
            ],
        );
        spline.weights = vec![1., 0.5_f64.sqrt(), 1.];
        let trace = crate::curves::trace_spline(&spline, |p| {
            Vector3::new(30. - 2. * p.x, 20. + 3. * p.y, 0.)
        })
        .unwrap();
        let s = &trace.parts[0].parameters.spans[0];
        let part = curve(s, [30., 20.], [0.25, 0.875]).unwrap();
        let bounds = control_bounds(&part);
        let pts: Vec<_> = part.dehomogenized_control_points().into_iter()
            .map(|p| [p.x, p.y]).collect();
        assert_eq!(bounds, AABB::from_points(&pts));
        let [x, y] = bounds.upper();
        assert!(bounds.intersects(&AABB::from_point([x, y])));
        assert!(!bounds.intersects(&AABB::from_point([x.next_up(), y])));
        let q = part.point_at(0.5);
        assert!((q.x + 2. * 0.5_f64.sqrt()).abs() < 1e-12);
        assert!((q.y - 3. * 0.5_f64.sqrt()).abs() < 1e-12);
        assert!(curve(s, [30., 20.], [0.75, 0.25]).is_none());
    }

    #[test]
    fn separated_sources_survive_default_snap_and_duplicates_keep_provenance() {
        use super::super::{build_normalized_scene_with_opts, extract_closed_loops_in_scene};
        use acadrust::{entities::Line, CadDocument, EntityType};
        for gap in [0., 1e-6] {
            let mut doc = CadDocument::new();
            for y in [0., gap] {
                let mut s = Spline::new();
                s.degree = 1;
                s.knots = vec![0., 0., 1., 1.];
                s.control_points = vec![Vector3::new(0., y, 0.), Vector3::new(10., y, 0.)];
                doc.add_entity(EntityType::Spline(Box::new(s))).unwrap();
            }
            for (x, y, u, v) in [(0., -1., 0., 4.), (10., -1., 10., 4.), (0., 4., 10., 4.)] {
                doc.add_entity(EntityType::Line(Line::from_coords(x, y, 0., u, v, 0.)))
                    .unwrap();
            }
            let scene = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
            let loops = extract_closed_loops_in_scene(&scene, &[], None, 0., true, 0);
            assert!(!loops.loops_incomplete);
            let merged = loops
                .loops
                .iter()
                .any(|r| r.origins.edges.len() > r.vertices.len());
            assert_eq!(merged, gap == 0.);
            if gap > 0. {
                assert!(loops
                    .loops
                    .iter()
                    .any(|r| (r.area - 10. * gap).abs() < 1e-11));
            }
        }
    }
}
