//! Native arc spans inside `segmentRelations`.
//!
//! A curved run follows exactly the same rules as a straight one: same-layer collinear
//! deduplication, opposite-face pairing inside `parallel_gap`, and cross-layer matching
//! within `against_max_gap`. For every point of the query span the relation holds when
//! - the foot point on the partner's support falls inside the partner's extent,
//! - the separation lies inside the band (`|d| <= collinear_tol` for deduplication), and
//! - the two tangents agree within `angle_tol_deg`.
//!
//! On a circle every one of these predicates is a shifted cosine of the polar angle, and
//! along a straight span a quadratic of the arc length, so all of their boundaries are
//! solved in closed form. The parameter range is cut at every boundary and each piece is
//! classified by evaluating the predicates directly at its midpoint: no sampling, no chord
//! approximation, and lengths stay analytic.
//!
//! A non-circular (affinely distorted) arc has no closed-form offset curve. It is
//! deduplicated against the same support (parametric overlap of one ellipse) and reported
//! as `affine_arc_len`; it is never paired or matched across layers.

use super::{
    merge_intervals, subtract_intervals, ClipWindow, RelationsCfg, SegVec, MIN_MATCH_LEN,
};
use crate::curves::shallow::ChordArc;
use crate::scene_ir::PolyCurveSeg;
use crate::transform::ProjectedArc;
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use std::cmp::Ordering;
use std::f64::consts::TAU;

/// Relative roundoff, in units of the arc's own scale, under which the two basis vectors of
/// a projected arc count as equally long and orthogonal (a circle rather than an ellipse).
/// Same bound as `scene_ir::arc_overlap::same_conic`; never a drafting tolerance.
const ROUNDOFF: f64 = 128. * f64::EPSILON;

pub(super) type SpanTree = RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>;

#[derive(Debug, Clone, Copy)]
pub(super) enum ArcGeom {
    /// Counter-clockwise angular interval `[lo, lo + sweep]` of a circle (`0 < sweep <= TAU`).
    Circle {
        c: [f64; 2],
        r: f64,
        lo: f64,
        sweep: f64,
    },
    /// Positive-sweep parametric interval of a non-circular projected conic.
    Conic(ProjectedArc),
}

/// One native arc piece (after optional `bbox` clipping).
#[derive(Debug, Clone)]
pub(super) struct ArcSpan {
    pub layer: String,
    pub layer_low: String,
    pub geom: ArcGeom,
    /// Analytic length of this piece.
    pub len: f64,
    pub bbox: [f64; 4],
}

/// A native arc as the scene stores it, before any clipping.
#[derive(Debug, Clone)]
pub(super) struct SourceArc {
    pub layer: String,
    pub part: PolyCurveSeg,
}

fn positive(arc: ProjectedArc) -> ProjectedArc {
    if arc.sweep < 0. {
        ProjectedArc {
            start: arc.start + arc.sweep,
            sweep: -arc.sweep,
            ..arc
        }
    } else {
        arc
    }
}

fn conic_length(arc: ProjectedArc) -> f64 {
    PolyCurveSeg::Arc(arc).arc_length(None).unwrap_or(0.)
}

impl ArcGeom {
    fn from_param(arc: ProjectedArc) -> Option<Self> {
        let arc = positive(arc);
        let ((ux, uy), (vx, vy)) = (arc.u, arc.v);
        let (lu, lv) = (ux.hypot(uy), vx.hypot(vy));
        let scale = lu.max(lv);
        let det = arc.det();
        if !(scale.is_finite() && scale > 0. && arc.sweep > 0. && arc.sweep.is_finite()) {
            return None;
        }
        let circular = det != 0.
            && (lu - lv).abs() <= ROUNDOFF * scale
            && (ux * vx + uy * vy).abs() <= ROUNDOFF * scale * scale;
        if !circular {
            return Some(Self::Conic(arc));
        }
        // p(t) = c + r e(alpha + t) for det > 0, c + r e(alpha - t) for a mirrored basis.
        let alpha = uy.atan2(ux);
        let sweep = arc.sweep.min(TAU);
        let lo = if det > 0. {
            alpha + arc.start
        } else {
            alpha - arc.start - sweep
        };
        Some(Self::Circle {
            c: [arc.center.0, arc.center.1],
            r: 0.5 * (lu + lv),
            lo: lo.rem_euclid(TAU),
            sweep,
        })
    }

    fn length(&self) -> f64 {
        match *self {
            Self::Circle { r, sweep, .. } => r * sweep,
            Self::Conic(arc) => conic_length(arc),
        }
    }

    /// Size of the parameter domain the deduplication intervals live in: arc length on a
    /// circle, conic parameter on an ellipse.
    fn domain(&self) -> f64 {
        match *self {
            Self::Circle { r, sweep, .. } => r * sweep,
            Self::Conic(arc) => arc.sweep,
        }
    }

    fn sub(&self, t0: f64, t1: f64) -> Self {
        match *self {
            Self::Circle { c, r, lo, .. } => Self::Circle {
                c,
                r,
                lo: (lo + t0 / r).rem_euclid(TAU),
                sweep: ((t1 - t0) / r).min(TAU),
            },
            Self::Conic(arc) => Self::Conic(ProjectedArc {
                start: arc.start + t0,
                sweep: t1 - t0,
                ..arc
            }),
        }
    }

    fn as_projected(&self) -> ProjectedArc {
        match *self {
            Self::Circle { c, r, lo, sweep } => ProjectedArc {
                center: (c[0], c[1]),
                u: (r, 0.),
                v: (0., r),
                start: lo,
                sweep,
            },
            Self::Conic(arc) => arc,
        }
    }
}

impl ArcSpan {
    fn new(layer: &str, geom: ArcGeom) -> Option<Self> {
        let len = geom.length();
        let (x0, y0, x1, y1) = geom.as_projected().bbox()?;
        (len.is_finite() && len > 0.).then(|| Self {
            layer: layer.to_owned(),
            layer_low: layer.to_ascii_lowercase(),
            geom,
            len,
            bbox: [x0, y0, x1, y1],
        })
    }

    fn piece(&self, t0: f64, t1: f64) -> Option<Self> {
        Self::new(&self.layer, self.geom.sub(t0, t1))
    }
}

fn projected(part: &PolyCurveSeg) -> Option<ProjectedArc> {
    match part {
        PolyCurveSeg::Arc(arc) | PolyCurveSeg::Shallow(arc, _) => Some(*arc),
        PolyCurveSeg::Line(..) => None,
    }
}

/// Point of `part` at the middle of its sub-interval `(start, sweep)`, evaluated in the same
/// frame the window cut used (chord frame for a shallow arc, so its sagitta survives).
fn piece_midpoint(part: &PolyCurveSeg, start: f64, sweep: f64) -> Option<[f64; 2]> {
    match part {
        PolyCurveSeg::Arc(arc) => Some(arc.point(start + 0.5 * sweep).into()),
        PolyCurveSeg::Shallow(arc, ends) => {
            // `ChordArc::sample` takes the fraction of the full sweep from its start.
            let rel = start + 0.5 * sweep - (arc.start + 0.5 * arc.sweep);
            Some(ChordArc::new(*arc, *ends).sample(0.5 + rel / arc.sweep))
        }
        PolyCurveSeg::Line(..) => None,
    }
}

/// Parameter intervals of `part` owned by the analysis window: cut at the closed rectangle,
/// then each piece kept only when the half-open window owns it, the same seam rule as lines.
fn visible_params(part: &PolyCurveSeg, win: &ClipWindow) -> Vec<ProjectedArc> {
    let bb = win.rect();
    let intervals = match part {
        PolyCurveSeg::Arc(arc) => arc.intervals_in_rect(bb),
        PolyCurveSeg::Shallow(arc, ends) => ChordArc::new(*arc, *ends).intervals_in_rect(bb),
        PolyCurveSeg::Line(..) => Vec::new(),
    };
    let Some(arc) = projected(part) else {
        return Vec::new();
    };
    intervals
        .into_iter()
        .filter(|&(start, sweep)| {
            piece_midpoint(part, start, sweep).is_some_and(|p| win.owns_point(p))
        })
        .map(|(start, sweep)| ProjectedArc {
            start,
            sweep,
            ..arc
        })
        .collect()
}

/// Bounding boxes `[xmin, ymin, xmax, ymax]` of the unclipped source arcs, the curved part of
/// the far extent that window edge ownership is resolved against.
pub(super) fn source_bounds(sources: &[SourceArc]) -> impl Iterator<Item = [f64; 4]> + '_ {
    sources.iter().filter_map(|src| {
        let arc = projected(&src.part)?;
        ArcGeom::from_param(arc)
            .and_then(|g| ArcSpan::new(&src.layer, g))
            .map(|a| a.bbox)
    })
}

/// Arcs of one side of the analysis, split by role.
#[derive(Debug, Default)]
pub(super) struct Collected {
    /// Visible pieces of arcs longer than `max_cap_len`; they enter deduplication.
    pub main: Vec<ArcSpan>,
    /// Short-cap candidates (native length `<= max_cap_len`).
    pub caps: Vec<super::native::Cap>,
    /// Every unclipped arc, the strands that cap topology tests against.
    pub strands: Vec<ArcSpan>,
}

/// Measures every native arc once with its analytic length and routes it like a straight
/// span: the cap test uses the native (pre-clip) length, the visible length is accumulated.
pub(super) fn collect(
    sources: &[SourceArc],
    cfg: &RelationsCfg,
    mut by_layer: Option<&mut std::collections::BTreeMap<String, super::LayerAccum>>,
) -> Collected {
    let mut out = Collected::default();
    for src in sources {
        let Some(arc) = projected(&src.part) else {
            continue;
        };
        let Some(full) = ArcGeom::from_param(arc).and_then(|g| ArcSpan::new(&src.layer, g)) else {
            continue;
        };
        let pieces: Vec<ArcSpan> = match cfg.bbox {
            None => vec![full.clone()],
            Some(win) => visible_params(&src.part, &win)
                .into_iter()
                .filter_map(|p| ArcGeom::from_param(p).and_then(|g| ArcSpan::new(&src.layer, g)))
                .collect(),
        };
        let source = full.len;
        let visible: f64 = pieces.iter().map(|p| p.len).sum();
        let strand = out.strands.len();
        out.strands.push(full.clone());
        if !(visible.is_finite() && visible > 0.) {
            continue;
        }
        let clipped = super::is_clipped(visible, source);
        let (len, pieces) = if clipped {
            (visible, pieces)
        } else {
            (source, vec![full])
        };
        if let Some(map) = by_layer.as_deref_mut() {
            map.entry(src.layer.clone()).or_default().record_span(
                source,
                len,
                clipped,
                cfg.max_cap_len,
            );
        }
        if source <= cfg.max_cap_len {
            if by_layer.is_some() {
                out.caps
                    .extend(super::native::Cap::arc(strand, &src.layer, src.part, len));
            }
        } else {
            out.main.extend(pieces);
        }
    }
    out
}

pub(super) fn build_tree(arcs: &[ArcSpan], pad: f64) -> SpanTree {
    RTree::bulk_load(
        arcs.iter()
            .enumerate()
            .map(|(i, a)| {
                let b = a.bbox;
                GeomWithData::new(
                    Rectangle::from_corners([b[0] - pad, b[1] - pad], [b[2] + pad, b[3] + pad]),
                    i,
                )
            })
            .collect(),
    )
}

/// A span parameterised by arc length `s` from its start.
#[derive(Clone, Copy)]
enum Curve {
    Line { a: [f64; 2], d: [f64; 2] },
    Circle { c: [f64; 2], r: f64, lo: f64 },
}

fn dot(a: [f64; 2], b: [f64; 2]) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}

fn cross(a: [f64; 2], b: [f64; 2]) -> f64 {
    a[0] * b[1] - a[1] * b[0]
}

fn sub(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [a[0] - b[0], a[1] - b[1]]
}

fn unit(angle: f64) -> [f64; 2] {
    let (s, c) = angle.sin_cos();
    [c, s]
}

impl Curve {
    fn of_line(s: &SegVec) -> Self {
        Self::Line {
            a: s.a,
            d: [s.ux, s.uy],
        }
    }

    fn of_arc(a: &ArcSpan) -> Option<Self> {
        match a.geom {
            ArcGeom::Circle { c, r, lo, .. } => Some(Self::Circle { c, r, lo }),
            ArcGeom::Conic(_) => None,
        }
    }

    fn point(self, s: f64) -> [f64; 2] {
        match self {
            Self::Line { a, d } => [a[0] + s * d[0], a[1] + s * d[1]],
            Self::Circle { c, r, lo } => {
                let e = unit(lo + s / r);
                [c[0] + r * e[0], c[1] + r * e[1]]
            }
        }
    }

    fn tangent(self, s: f64) -> [f64; 2] {
        match self {
            Self::Line { d, .. } => d,
            Self::Circle { r, lo, .. } => {
                let e = unit(lo + s / r);
                [-e[1], e[0]]
            }
        }
    }

    /// Foot of `p` on the support: arc-length position of the foot, signed distance of `p`
    /// from the support, and the unit tangent there. `None` at the centre of a circle.
    fn foot(self, p: [f64; 2]) -> Option<(f64, f64, [f64; 2])> {
        match self {
            Self::Line { a, d } => {
                let q = sub(p, a);
                Some((dot(q, d), cross(d, q), d))
            }
            Self::Circle { c, r, lo } => {
                let q = sub(p, c);
                let rho = q[0].hypot(q[1]);
                (rho > 0.).then(|| {
                    let s = r * (q[1].atan2(q[0]) - lo).rem_euclid(TAU);
                    (s, rho - r, [-q[1] / rho, q[0] / rho])
                })
            }
        }
    }
}

/// Band of accepted separations `lo <= |d| <= hi` and the tangent cone `cos_tol`.
#[derive(Clone, Copy)]
struct Probe {
    band: [f64; 2],
    cos_tol: f64,
}

fn holds(u: Curve, s: f64, v: Curve, kv: (f64, f64), pr: Probe) -> bool {
    let p = u.point(s);
    let Some((t, d, tv)) = v.foot(p) else {
        return false;
    };
    t >= kv.0
        && t <= kv.1
        && d.abs() >= pr.band[0]
        && d.abs() <= pr.band[1]
        && dot(u.tangent(s), tv).abs() >= pr.cos_tol
}

/// Real roots of `a x^2 + b x + c = 0`, cancellation-free.
fn quadratic(a: f64, b: f64, c: f64) -> Vec<f64> {
    if a == 0. {
        return if b == 0. { Vec::new() } else { vec![-c / b] };
    }
    let disc = b * b - 4. * a * c;
    if !(disc >= 0.) {
        return Vec::new();
    }
    let q = -0.5 * (b + b.signum() * disc.sqrt());
    let mut out = vec![q / a];
    if q != 0. {
        out.push(c / q);
    }
    out
}

/// Arc-length positions on circle `(r, lo)` inside `(s0, s1)` of the polar angle `angle`.
fn push_angle(out: &mut Vec<f64>, r: f64, lo: f64, angle: f64, (s0, s1): (f64, f64)) {
    let base = r * (angle - lo).rem_euclid(TAU);
    for s in [base, base + r * TAU] {
        if s > s0 && s < s1 {
            out.push(s);
        }
    }
}

/// Angles where `base + amp * cos(theta - phase) == target`.
fn cos_level(base: f64, amp: f64, phase: f64, target: f64) -> Vec<f64> {
    if amp == 0. {
        return Vec::new();
    }
    let x = (target - base) / amp;
    if !(-1.0..=1.0).contains(&x) {
        return Vec::new();
    }
    let delta = x.acos();
    vec![phase + delta, phase - delta]
}

/// Radii `rv +/- band` the separation from a circle of radius `rv` can switch at.
fn radius_levels(rv: f64, band: [f64; 2]) -> Vec<f64> {
    band.iter()
        .flat_map(|&b| [rv + b, rv - b])
        .filter(|rho| *rho >= 0.)
        .collect()
}

/// Every parameter on `u` inside `range` where one predicate of `holds` can switch.
fn boundaries(u: Curve, range: (f64, f64), v: Curve, kv: (f64, f64), pr: Probe) -> Vec<f64> {
    let mut out = Vec::new();
    match (u, v) {
        (Curve::Circle { c, r, lo }, Curve::Line { a, d }) => {
            let n = [-d[1], d[0]];
            let ca = sub(c, a);
            let (pd, pn) = (d[1].atan2(d[0]), n[1].atan2(n[0]));
            // foot `t = (c - a).d + r cos(theta - pd)`, offset `d x (c - a) + r cos(theta - pn)`,
            // tangent agreement `|t_u . d| = |cos(theta - pn)|`.
            let mut levels = vec![(0., 1., pn, pr.cos_tol), (0., 1., pn, -pr.cos_tol)];
            levels.extend([kv.0, kv.1].map(|t| (dot(ca, d), r, pd, t)));
            for b in pr.band {
                levels.extend([(cross(d, ca), r, pn, b), (cross(d, ca), r, pn, -b)]);
            }
            for (base, amp, phase, target) in levels {
                for ang in cos_level(base, amp, phase, target) {
                    push_angle(&mut out, r, lo, ang, range);
                }
            }
        }
        (
            Curve::Circle { c, r, lo },
            Curve::Circle {
                c: cv,
                r: rv,
                lo: lov,
            },
        ) => {
            let w = sub(c, cv);
            let m = w[0].hypot(w[1]);
            let pw = w[1].atan2(w[0]);
            let (base, amp) = (m * m + r * r, 2. * r * m);
            for rho in radius_levels(rv, pr.band) {
                for ang in cos_level(base, amp, pw, rho * rho) {
                    push_angle(&mut out, r, lo, ang, range);
                }
            }
            // |e . (p - cv)| = cos_tol |p - cv| with x = cos(theta - pw).
            let ct2 = pr.cos_tol * pr.cos_tol;
            for x in quadratic(m * m, 2. * r * m * (1. - ct2), r * r - ct2 * base) {
                for ang in cos_level(0., 1., pw, x) {
                    push_angle(&mut out, r, lo, ang, range);
                }
            }
            for psi in foot_rays(lov, rv, kv) {
                let e = unit(psi);
                let we = dot(w, e);
                for lam in quadratic(1., -2. * we, m * m - r * r) {
                    if lam >= 0. {
                        let q = [cv[0] + lam * e[0] - c[0], cv[1] + lam * e[1] - c[1]];
                        push_angle(&mut out, r, lo, q[1].atan2(q[0]), range);
                    }
                }
            }
        }
        (
            Curve::Line { a, d },
            Curve::Circle {
                c: cv,
                r: rv,
                lo: lov,
            },
        ) => {
            let g = sub(a, cv);
            let (gd, gg) = (dot(g, d), dot(g, g));
            let mut push = |s: f64| {
                if s > range.0 && s < range.1 {
                    out.push(s);
                }
            };
            for rho in radius_levels(rv, pr.band) {
                quadratic(1., 2. * gd, gg - rho * rho)
                    .into_iter()
                    .for_each(&mut push);
            }
            if pr.cos_tol > 0. {
                let h = cross(d, g);
                let q_max = h * h / (pr.cos_tol * pr.cos_tol);
                quadratic(1., 2. * gd, gg - q_max)
                    .into_iter()
                    .for_each(&mut push);
            }
            for psi in foot_rays(lov, rv, kv) {
                let e = unit(psi);
                let den = cross(d, e);
                if den != 0. {
                    push(cross(sub(cv, a), e) / den);
                }
            }
        }
        (Curve::Line { .. }, Curve::Line { .. }) => {}
    }
    out
}

/// Polar angles where the foot point enters or leaves the partner piece `kv` of a circle,
/// plus the angle where the polar parameter wraps.
fn foot_rays(lov: f64, rv: f64, kv: (f64, f64)) -> [f64; 3] {
    [lov, lov + kv.0 / rv, lov + kv.1 / rv]
}

/// Sub-intervals of `range` on `u` where the relation with piece `kv` of `v` holds.
fn matched(u: Curve, range: (f64, f64), v: Curve, kv: (f64, f64), pr: Probe) -> Vec<(f64, f64)> {
    if range.1 - range.0 <= MIN_MATCH_LEN {
        return Vec::new();
    }
    let mut cuts = boundaries(u, range, v, kv, pr);
    cuts.extend([range.0, range.1]);
    cuts.sort_unstable_by(f64::total_cmp);
    cuts.dedup();
    let ivs = cuts
        .windows(2)
        .filter(|w| holds(u, 0.5 * (w[0] + w[1]), v, kv, pr))
        .map(|w| (w[0], w[1]))
        .collect();
    merge_intervals(ivs)
        .into_iter()
        .filter(|(a, b)| b - a > MIN_MATCH_LEN)
        .collect()
}

/// Maps piece `k_iv` (conic parameter offsets) of conic `k` into parameter offsets of conic
/// `s` when both lie on one ellipse within `tol` (every point of `k` is then within `tol`
/// of the same-parameter point of `s`). `None` for two different supports.
fn conic_cover(s: ProjectedArc, k: ProjectedArc, k_iv: (f64, f64), tol: f64) -> Vec<(f64, f64)> {
    let det = s.det();
    if det == 0. || k.det() == 0. {
        return Vec::new();
    }
    let (us, vs, uk, vk) = (
        [s.u.0, s.u.1],
        [s.v.0, s.v.1],
        [k.u.0, k.u.1],
        [k.v.0, k.v.1],
    );
    // k(t) = s(phi + dir * t) when k.u = s.u cos(phi) + s.v sin(phi).
    let phi = (cross(us, uk) / det).atan2(cross(uk, vs) / det);
    let dir = (k.det() / det).signum();
    let (sp, cp) = phi.sin_cos();
    let u_pred = [us[0] * cp + vs[0] * sp, us[1] * cp + vs[1] * sp];
    let v_pred = [
        dir * (vs[0] * cp - us[0] * sp),
        dir * (vs[1] * cp - us[1] * sp),
    ];
    let gap = (s.center.0 - k.center.0).hypot(s.center.1 - k.center.1)
        + sub(uk, u_pred)[0].hypot(sub(uk, u_pred)[1])
        + sub(vk, v_pred)[0].hypot(sub(vk, v_pred)[1]);
    if !(gap <= tol) {
        return Vec::new();
    }
    let a = phi + dir * (k.start + k_iv.0);
    let b = phi + dir * (k.start + k_iv.1);
    let (lo, width) = (a.min(b), (b - a).abs());
    let base = (lo - s.start).rem_euclid(TAU);
    [base - TAU, base, base + TAU]
        .into_iter()
        .filter_map(|x| {
            let (l, h) = (x.max(0.), (x + width).min(s.sweep));
            (h - l > 0.).then_some((l, h))
        })
        .collect()
}

/// Relation between a query span and one partner piece, both lines or circles.
#[derive(Clone, Copy)]
pub(super) enum Prim<'a> {
    Line(&'a SegVec),
    Arc(&'a ArcSpan),
}

impl<'a> Prim<'a> {
    fn curve(self) -> Option<Curve> {
        match self {
            Prim::Line(l) => Some(Curve::of_line(l)),
            Prim::Arc(a) => Curve::of_arc(a),
        }
    }

    pub(super) fn len(self) -> f64 {
        match self {
            Prim::Line(l) => l.len,
            Prim::Arc(a) => a.len,
        }
    }

    pub(super) fn layer(self) -> &'a str {
        match self {
            Prim::Line(l) => &l.layer,
            Prim::Arc(a) => &a.layer,
        }
    }

    pub(super) fn is_affine(self) -> bool {
        matches!(
            self,
            Prim::Arc(ArcSpan {
                geom: ArcGeom::Conic(_),
                ..
            })
        )
    }

    pub(super) fn layer_low(self) -> &'a str {
        match self {
            Prim::Line(l) => &l.layer_low,
            Prim::Arc(a) => &a.layer_low,
        }
    }

    fn envelope(self, pad: f64) -> AABB<[f64; 2]> {
        let b = match self {
            Prim::Line(l) => [
                l.a[0].min(l.b[0]),
                l.a[1].min(l.b[1]),
                l.a[0].max(l.b[0]),
                l.a[1].max(l.b[1]),
            ],
            Prim::Arc(a) => a.bbox,
        };
        AABB::from_corners([b[0] - pad, b[1] - pad], [b[2] + pad, b[3] + pad])
    }
}

/// Partner spans of a relation with their spatial indices.
pub(super) struct Partners<'a> {
    pub lines: &'a [SegVec],
    pub line_tree: &'a SpanTree,
    pub arcs: &'a [ArcSpan],
    pub arc_tree: &'a SpanTree,
}

/// Which partners a query may use.
#[derive(Clone, Copy)]
pub(super) struct Query<'a> {
    pub band: [f64; 2],
    pub cos_tol: f64,
    /// Only partners on this (lower-case) layer.
    pub layer: Option<&'a str>,
    /// The query itself inside `Partners`, which is never its own partner.
    pub skip_line: Option<usize>,
    pub skip_arc: Option<usize>,
}

/// Total length of `u` related to any partner under `q` (union, so overlapping partners
/// never count twice), capped by `u`'s own length.
pub(super) fn related_len(u: Prim, partners: &Partners, q: Query) -> f64 {
    let Some(uc) = u.curve() else {
        return 0.;
    };
    let range = (0., u.len());
    let env = u.envelope(q.band[1]);
    let pr = Probe {
        band: q.band,
        cos_tol: q.cos_tol,
    };
    let keep = |layer: &str| q.layer.is_none_or(|l| l == layer);
    let mut ivs = Vec::new();
    for e in partners.line_tree.locate_in_envelope_intersecting(env) {
        let v = &partners.lines[e.data];
        if Some(e.data) == q.skip_line || !keep(&v.layer_low) {
            continue;
        }
        ivs.extend(match u {
            Prim::Line(ul) => {
                super::interval_overlap_with_band(ul, v, q.band[0], q.band[1], q.cos_tol)
            }
            Prim::Arc(_) => matched(uc, range, Curve::of_line(v), (0., v.len), pr),
        });
    }
    for e in partners.arc_tree.locate_in_envelope_intersecting(env) {
        let v = &partners.arcs[e.data];
        if Some(e.data) == q.skip_arc || !keep(&v.layer_low) {
            continue;
        }
        if let Some(vc) = Curve::of_arc(v) {
            ivs.extend(matched(uc, range, vc, (0., v.len), pr));
        }
    }
    super::sum_intervals(ivs).min(u.len())
}

fn canonical_arc_cmp(x: &ArcSpan, y: &ArcSpan) -> Ordering {
    let key = |a: &ArcSpan| match a.geom {
        ArcGeom::Circle { c, r, lo, sweep } => [0., c[0], c[1], r, 0., 0., 0., lo, sweep],
        ArcGeom::Conic(p) => [
            1., p.center.0, p.center.1, p.u.0, p.u.1, p.v.0, p.v.1, p.start, p.sweep,
        ],
    };
    x.layer_low
        .cmp(&y.layer_low)
        .then_with(|| y.len.total_cmp(&x.len))
        .then_with(|| {
            key(x)
                .iter()
                .zip(key(y))
                .fold(Ordering::Equal, |o, (a, b)| o.then_with(|| a.total_cmp(&b)))
        })
        .then_with(|| x.layer.cmp(&y.layer))
}

/// Same-layer collinear deduplication of arc pieces, the curved counterpart of
/// `deduplicate_collinear` with the same guarantees: a greedy representative cover in a
/// canonical order (independent of input order and drawing direction), every removed point
/// within `collinear_tol` of a kept representative inside their actual overlap, no gap
/// filling, and kept pieces are sub-pieces of the originals. Straight spans are deduplicated
/// first and act as representatives for arcs lying along them, never the reverse, so the
/// straight-only result is unchanged.
pub(super) fn deduplicate(
    main: &[ArcSpan],
    lines: &[SegVec],
    line_tree: &SpanTree,
    cfg: &RelationsCfg,
) -> Vec<ArcSpan> {
    let mut arcs = main.to_vec();
    arcs.sort_by(canonical_arc_cmp);
    let tol = cfg.collinear_tol;
    let tree = build_tree(&arcs, tol);
    let pr = Probe {
        band: [0., tol],
        cos_tol: cfg.cos_tol,
    };
    let mut kept: Vec<Vec<(f64, f64)>> = vec![Vec::new(); arcs.len()];
    let mut unique = Vec::with_capacity(arcs.len());
    for (i, s) in arcs.iter().enumerate() {
        let domain = s.geom.domain();
        let sc = Curve::of_arc(s);
        let env = Prim::Arc(s).envelope(tol);
        let mut covered = Vec::new();
        if let Some(sc) = sc {
            for e in line_tree.locate_in_envelope_intersecting(env) {
                let l = &lines[e.data];
                if l.layer_low == s.layer_low {
                    covered.extend(matched(
                        sc,
                        (0., domain),
                        Curve::of_line(l),
                        (0., l.len),
                        pr,
                    ));
                }
            }
        }
        for e in tree.locate_in_envelope_intersecting(env) {
            let j = e.data;
            let k = &arcs[j];
            if j >= i || k.layer_low != s.layer_low {
                continue;
            }
            for &piece in &kept[j] {
                match (s.geom, k.geom, sc, Curve::of_arc(k)) {
                    (_, _, Some(sc), Some(kc)) => {
                        covered.extend(matched(sc, (0., domain), kc, piece, pr))
                    }
                    (ArcGeom::Conic(sp), ArcGeom::Conic(kp), ..) => {
                        covered.extend(conic_cover(sp, kp, piece, tol))
                    }
                    _ => {}
                }
            }
        }
        let pieces: Vec<(f64, f64)> = subtract_intervals(domain, &merge_intervals(covered))
            .into_iter()
            .filter(|&(t0, t1)| t1 - t0 > MIN_MATCH_LEN)
            .collect();
        unique.extend(pieces.iter().filter_map(|&(t0, t1)| s.piece(t0, t1)));
        kept[i] = pieces;
    }
    unique
}

/// Whether point `p` of a short cap, leaving along `dir`, lands within `tol` on arc `a`
/// across it (tangents not parallel within `cos_tol`).
fn touches_arc(a: &ArcSpan, p: [f64; 2], dir: [f64; 2], tol: f64, cos_tol: f64) -> bool {
    let crosses = |t: [f64; 2]| dot(dir, t).abs() < cos_tol;
    match a.geom {
        ArcGeom::Circle { c, r, lo, sweep } => {
            let curve = Curve::Circle { c, r, lo };
            let inside = curve
                .foot(p)
                .filter(|(s, d, _)| *s <= r * sweep && d.abs() <= tol)
                .map(|(_, _, t)| t);
            inside.is_some_and(crosses)
                || [0., r * sweep].into_iter().any(|s| {
                    let q = curve.point(s);
                    (p[0] - q[0]).hypot(p[1] - q[1]) <= tol && crosses(curve.tangent(s))
                })
        }
        ArcGeom::Conic(arc) => [arc.start, arc.start + arc.sweep].into_iter().any(|t| {
            let (x, y) = arc.point(t);
            let (st, ct) = t.sin_cos();
            let d = [arc.v.0 * ct - arc.u.0 * st, arc.v.1 * ct - arc.u.1 * st];
            let n = d[0].hypot(d[1]);
            (p[0] - x).hypot(p[1] - y) <= tol && n > 0. && crosses([d[0] / n, d[1] / n])
        }),
    }
}

/// Unclipped arcs indexed for short-cap topology.
pub(super) struct Strands<'a> {
    arcs: &'a [ArcSpan],
    tree: SpanTree,
    tol: f64,
}

impl<'a> Strands<'a> {
    pub(super) fn new(arcs: &'a [ArcSpan], tol: f64) -> Self {
        Self {
            arcs,
            tree: build_tree(arcs, tol),
            tol,
        }
    }

    /// A transverse same-layer arc (other than `skip`) passes within `tol` of `p`.
    pub(super) fn touches(
        &self,
        p: [f64; 2],
        dir: [f64; 2],
        layer: &str,
        skip: Option<usize>,
        cos_tol: f64,
    ) -> bool {
        let tol = self.tol;
        let env = AABB::from_corners([p[0] - tol, p[1] - tol], [p[0] + tol, p[1] + tol]);
        self.tree.locate_in_envelope_intersecting(env).any(|e| {
            let a = &self.arcs[e.data];
            Some(e.data) != skip
                && a.layer.eq_ignore_ascii_case(layer)
                && touches_arc(a, p, dir, tol, cos_tol)
        })
    }
}
