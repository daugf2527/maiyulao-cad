//! A translated circle and a fixed chain of lines. Only accept a unique
//! simple face with the original pick points, orientation and source edges.
//! The chain can reverse when the opposite circular sector becomes a major arc.
use super::super::{
    geometry,
    path::{check_pairs, Path, Span, EPS},
};
use super::{lines, Batch};
use crate::CadError;
use acadrust::{
    entities::hatch::{BoundaryEdge, BoundaryPath, BoundaryPathFlags},
    CadDocument, EntityType, Handle, Vector2, Vector3,
};
use cad_kernel::curves::{biarc::arc_sweep_to_bulge, bulge_arc};
use cavalier_contours::{
    core::math::vec2,
    polyline::{PlineSelfIntersectOptions, PlineSource, PlineSourceMut, Polyline},
};
use kurbo::{Line, Point as P, Vec2};
use std::f64::consts::{PI, TAU};

type Check<T> = Result<T, CadError>;
fn invalid(reason: &'static str) -> CadError {
    CadError::invalid_args(reason)
}

struct Circle {
    span: Span,
    center: P,
    radius: f64,
}

fn circle(doc: &CadDocument, h: Handle) -> Check<Circle> {
    let Some(e @ EntityType::Circle(_)) = doc.get_entity(h) else {
        return Err(invalid("expected a circular support"));
    };
    let path = Path::new(e).map_err(CadError::invalid_args)?;
    let &[span] = path.spans.as_slice() else {
        return Err(invalid("invalid circle path"));
    };
    let a = span.arc.ok_or_else(|| invalid("missing circle arc"))?;
    Ok(Circle {
        span,
        center: a.center,
        radius: a.radii.x,
    })
}

impl Circle {
    fn tolerance(&self) -> f64 {
        EPS * self
            .radius
            .max(self.center.x.abs())
            .max(self.center.y.abs())
    }

    fn hits(&self, chord: Line) -> Check<Vec<P>> {
        let points = self
            .span
            .intersections(Span { chord, arc: None }, false)
            .map_err(CadError::invalid_args)?;
        for &p in &points {
            let tangent = (chord.p1 - chord.p0).normalize().dot(p - self.center);
            if tangent.abs() <= self.tolerance() {
                return Err(invalid("ambiguous tangent to hatch circle"));
            }
        }
        Ok(points)
    }

    fn angle(&self, p: P) -> f64 {
        (p - self.center).atan2()
    }

    fn arc(&self, start: P, end: P, direction: f64) -> Option<Vec<Vector3>> {
        let sweep = ((self.angle(end) - self.angle(start)) * direction).rem_euclid(TAU);
        if !sweep.is_finite() || sweep == 0. || start.distance(end) <= self.tolerance() {
            return None;
        }
        let mut result = Vec::new();
        // Native circular spans only. Cavalier requires |bulge| <= 1.
        let parts = if sweep > PI { 2 } else { 1 };
        let step = direction * sweep / f64::from(parts);
        for i in 0..parts {
            let p = if i == 0 {
                start
            } else {
                self.center + Vec2::from_angle(self.angle(start) + step) * self.radius
            };
            result.push(Vector3::new(p.x, p.y, arc_sweep_to_bulge(step)));
        }
        Some(result)
    }
}

// Signed winding at each stored seed distinguishes two regions with exactly
// the same set of source handles. Work in local coordinates for large plans.
fn signature(v: &[Vector3], c: &Circle, seeds: &[Vector2]) -> Option<Vec<i32>> {
    let mut pl = Polyline::new_closed();
    for (&a, &b) in lines::pairs(v) {
        let p = geometry::xy(a);
        let q = geometry::xy(b);
        if !(p.is_finite() && q.is_finite() && a.z.is_finite()) || p.distance(q) <= c.tolerance() {
            return None;
        }
        if a.z == 0. {
            pl.add(p.x - c.center.x, p.y - c.center.y, 0.);
        } else {
            let arc = bulge_arc(geometry::coords(p), geometry::coords(q), a.z)?;
            let mid = p.midpoint(q) - Vec2::new(-(q.y - p.y), q.x - p.x) * (a.z * 0.5);
            if [p, mid, q]
                .iter()
                .any(|x| (x.distance(c.center) - c.radius).abs() > c.tolerance())
            {
                return None;
            }
            for s in c.arc(p, q, arc.sweep_angle.signum())? {
                pl.add(s.x - c.center.x, s.y - c.center.y, s.z);
            }
        }
    }
    if pl.scan_for_self_intersect_opt(&PlineSelfIntersectOptions {
        pos_equal_eps: c.tolerance(),
        ..Default::default()
    }) {
        return None;
    }
    let mut result = Vec::new();
    for s in seeds {
        let point = vec2(s.x - c.center.x, s.y - c.center.y);
        if pl.closest_point(point, c.tolerance())?.distance <= c.tolerance() {
            return None;
        }
        result.push(pl.winding_number(point));
    }
    (result.iter().filter(|&&i| i != 0).count() == 1).then_some(result)
}

fn chain(vertices: &[Vector3]) -> Check<(Vec<P>, f64)> {
    let start = lines::pairs(vertices)
        .position(|(a, b)| a.z != 0. && b.z == 0.)
        .ok_or_else(|| invalid("missing arc to line transition"))?;
    let sign = vertices[start].z.signum();
    let mut corners = Vec::new();
    let mut arc = false;
    for &v in vertices.iter().cycle().skip(start + 1).take(vertices.len()) {
        if !arc {
            corners.push(geometry::xy(v));
        }
        arc |= v.z != 0.;
        if arc && (v.z == 0. || v.z.signum() != sign) {
            return Err(invalid("expected one continuous circular interval"));
        }
    }
    if corners.len() < 3 {
        return Err(invalid("expected at least two straight supports"));
    }
    Ok((corners, sign))
}

fn solve(
    c: &Circle,
    supports: &[Line],
    chain: &[P],
    direction: f64,
    accept: impl Fn(&[Vector3]) -> bool,
) -> Check<Vec<Vector3>> {
    let hits = supports
        .iter()
        .map(|&l| c.hits(l))
        .collect::<Check<Vec<_>>>()?;
    let (Some(first), Some(last)) = (hits.first(), hits.last()) else {
        return Err(invalid("missing terminal supports"));
    };
    let mut selected = None;
    for &a in first {
        for &b in last {
            let mut path = chain.to_vec();
            path[0] = a;
            let Some(end) = path.last_mut() else {
                return Err(invalid("empty chain"));
            };
            *end = b;
            // An unselected hit inside a line or the chosen arc would divide
            // the face. No extension to recover a missing intersection.
            if path.windows(2).zip(&hits).any(|(s, pts)| {
                pts.iter()
                    .any(|&p| p != s[0] && p != s[1] && (p - s[0]).dot(p - s[1]) < 0.)
            }) {
                continue;
            }
            for reverse in [false, true] {
                let (start, end) = if reverse { (a, b) } else { (b, a) };
                let angle = |p| ((c.angle(p) - c.angle(start)) * direction).rem_euclid(TAU);
                if hits
                    .iter()
                    .flatten()
                    .any(|&p| p != start && p != end && angle(p) < angle(end))
                {
                    continue;
                }
                let Some(mut v) = c.arc(start, end, direction) else {
                    continue;
                };
                let mut line = path.clone();
                if reverse {
                    line.reverse();
                }
                line.pop();
                v.extend(line.iter().map(|p| Vector3::new(p.x, p.y, 0.)));
                if !accept(&v) {
                    continue;
                }
                if selected.replace(v).is_some() {
                    return Err(invalid("ambiguous mixed hatch face"));
                }
            }
        }
    }
    selected.ok_or_else(|| invalid("no unique closed mixed hatch face for pick"))
}

pub(super) fn update(
    original: &CadDocument,
    doc: &CadDocument,
    batch: &Batch,
    paths: &mut [BoundaryPath],
    seeds: &[Vector2],
) -> Check<()> {
    let mut moved = paths
        .iter()
        .flat_map(|p| &p.boundary_handles)
        .filter(|h| batch.modified.contains(h));
    let &h = moved.next().ok_or_else(|| invalid("no driven circle"))?;
    if moved.any(|&x| x != h) || seeds.len() != paths.len() {
        return Err(invalid(
            "expected one translated circle and one pick per face",
        ));
    }
    let (old, new) = (circle(original, h)?, circle(doc, h)?);
    if old.radius != new.radius || seeds.iter().any(|p| !p.x.is_finite() || !p.y.is_finite()) {
        return Err(invalid("invalid circle translation or pick"));
    }
    let allowed = BoundaryPathFlags::EXTERNAL.bits()
        | BoundaryPathFlags::DERIVED.bits()
        | BoundaryPathFlags::POLYLINE.bits()
        | BoundaryPathFlags::OUTERMOST.bits();
    let mut used = std::collections::BTreeSet::new();
    let mut total = 0usize;
    for p in paths {
        crate::cache_version::check_cancelled().map_err(CadError::runtime)?;
        if !p.flags.is_derived()
            || !p.flags.is_polyline()
            || p.flags.bits() & !allowed != 0
            || !p.flags.is_external()
            || p.boundary_handles.iter().filter(|&&x| x == h).count() != 1
        {
            return Err(invalid("expected derived regions of the same circle"));
        }
        let [BoundaryEdge::Polyline(poly)] = p.edges.as_mut_slice() else {
            return Err(invalid("expected mixed polyline boundary"));
        };
        let count = poly.vertices.len();
        total = total.saturating_add(count);
        check_pairs(total, seeds.len()).map_err(CadError::invalid_args)?;
        check_pairs(count, p.boundary_handles.len()).map_err(CadError::invalid_args)?;
        if !poly.is_closed || count < 3 {
            return Err(invalid("open mixed hatch"));
        }
        let sig = signature(&poly.vertices, &old, seeds)
            .ok_or_else(|| invalid("invalid original mixed pick or arc"))?;
        if !used.insert(sig.iter().position(|&x| x != 0)) {
            return Err(invalid("repeated mixed pick"));
        }
        let (chain, direction) = chain(&poly.vertices)?;
        let lines = p
            .boundary_handles
            .iter()
            .filter(|&&x| x != h)
            .map(|&id| {
                let e = original
                    .get_entity(id)
                    .ok_or_else(|| invalid("missing mixed support"))?;
                Ok((id, geometry::line(e).map_err(CadError::invalid_args)?))
            })
            .collect::<Check<Vec<_>>>()?;
        let supports =
            super::identity::match_chain(doc, &lines, chain.windows(2).map(|s| (s[0], s[1])))?;
        poly.vertices = solve(&new, &supports, &chain, direction, |v| {
            signature(v, &new, seeds).as_ref() == Some(&sig)
        })?;
    }
    Ok(())
}
