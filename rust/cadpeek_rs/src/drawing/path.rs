//! Native XY path parameters: segment index + fraction of that segment's sweep/length.
use super::snap::{coords, hit, line, xy};
use acadrust::{EntityType, Vector3};
use cavalier_contours::core::math::{
    circle_circle_intr, line_circle_intr, vec2, CircleCircleIntr, LineCircleIntr,
};
use kurbo::{Arc, Line, ParamCurve, ParamCurveNearest, Point as P, Vec2};
use std::f64::consts::TAU;

pub const EPS: f64 = 128. * f64::EPSILON;

pub(super) fn check_pairs(a: usize, b: usize) -> Result<(), String> {
    if a.saturating_mul(b) > 1_000_000 {
        return Err("too many curve pairs".into());
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub struct Span {
    pub chord: Line,
    pub arc: Option<Arc>,
}

pub struct Path {
    pub spans: Vec<Span>,
    pub closed: bool,
}
pub struct Hit {
    pub point: P,
    pub first: f64,
    pub second: f64,
}

fn v(p: P) -> cavalier_contours::core::math::Vector2<f64> {
    vec2(p.x, p.y)
}

fn circles(a: P, r: f64, b: P, s: f64) -> Result<Vec<P>, String> {
    use CircleCircleIntr::*;
    Ok(match circle_circle_intr(r, v(a), s, v(b), EPS * r.min(s)) {
        NoIntersect => vec![],
        Overlapping => return Err("AMBIGUOUS_SNAP: coincident supporting circles".into()),
        TangentIntersect { point: p } => vec![P::new(p.x, p.y)],
        TwoIntersects {
            point1: p,
            point2: q,
        } => vec![P::new(p.x, p.y), P::new(q.x, q.y)],
    })
}

impl Span {
    pub fn at(self, t: f64) -> P {
        if t == 0. {
            return self.chord.p0;
        }
        if t == 1. {
            return self.chord.p1;
        }
        match self.arc {
            Some(a) => a.center + Vec2::from_angle(a.start_angle + t * a.sweep_angle) * a.radii.x,
            None => self.chord.eval(t),
        }
    }
    pub fn length(self) -> f64 {
        self.arc
            .map_or_else(|| self.chord.length(), |a| a.radii.x * a.sweep_angle.abs())
    }
    pub fn parameter(self, p: P) -> f64 {
        if p == self.chord.p0 {
            return 0.;
        }
        if p == self.chord.p1 {
            return 1.;
        }
        let d = self.chord.p1 - self.chord.p0;
        let t = match self.arc {
            None => (p - self.chord.p0).dot(d) / d.hypot2(),
            Some(a) => {
                let delta = ((p - a.center).angle() - a.start_angle) * a.sweep_angle.signum();
                if delta.rem_euclid(TAU) >= TAU - EPS {
                    return 0.;
                }
                delta.rem_euclid(TAU) / a.sweep_angle.abs()
            }
        };
        if t.abs() < EPS {
            0.
        } else if (t - 1.).abs() < EPS {
            1.
        } else {
            t
        }
    }
    fn contains(self, p: P) -> bool {
        (0. ..=1.).contains(&self.parameter(p))
    }
    pub fn intersections(self, other: Self, extend: bool) -> Result<Vec<P>, String> {
        let pts = match (self.arc, other.arc) {
            (None, None) if !extend => hit(self.chord, other.chord)?.into_iter().collect(),
            (None, None) => self.chord.crossing_point(other.chord).into_iter().collect(),
            (Some(a), Some(b)) => circles(a.center, a.radii.x, b.center, b.radii.x)?,
            (Some(a), None) | (None, Some(a)) => {
                let l = if self.arc.is_some() {
                    other.chord
                } else {
                    self.chord
                };
                use LineCircleIntr::*;
                // Cavalier uses an absolute vertical-line threshold internally.
                // Work on the unit X segment to avoid changing the slope of
                // near-vertical supports or cancelling large WCS coordinates.
                let length = l.length();
                let axis = (l.p1 - l.p0) / length;
                let center = (a.center - l.p0) / length;
                let radius = a.radii.x / length;
                if !axis.is_finite() || !center.is_finite() || !radius.is_finite() || radius <= 0. {
                    return Err("invalid circle intersection frame".into());
                }
                match line_circle_intr(
                    vec2(0., 0.),
                    vec2(1., 0.),
                    radius,
                    vec2(axis.dot(center), axis.cross(center)),
                    EPS * radius.min(1.),
                ) {
                    NoIntersect => vec![],
                    TangentIntersect { t0 } => vec![l.eval(t0)],
                    TwoIntersects { t0, t1 } => vec![l.eval(t0), l.eval(t1)],
                }
            }
        };
        Ok(pts
            .into_iter()
            .filter(|p| p.is_finite() && (extend || self.contains(*p)) && other.contains(*p))
            .collect())
    }
    pub fn feet(self, base: P, tangent: bool) -> Result<Vec<P>, String> {
        let Some(a) = self.arc else {
            if tangent {
                return Ok(vec![]);
            }
            let t = self.parameter(base);
            return Ok(if (0. ..=1.).contains(&t) {
                vec![self.at(t)]
            } else {
                vec![]
            });
        };
        let d = base - a.center;
        if d.hypot() == 0. {
            return Err("AMBIGUOUS_SNAP: base is the center".into());
        }
        let pts = if tangent {
            if d.hypot() <= a.radii.x {
                return Ok(vec![]);
            }
            // Thales circle: the radius and tangent meet at a right angle.
            circles(
                a.center,
                a.radii.x,
                a.center.midpoint(base),
                d.hypot() * 0.5,
            )?
        } else {
            let delta = d.normalize() * a.radii.x;
            vec![a.center + delta, a.center - delta]
        };
        Ok(pts.into_iter().filter(|p| self.contains(*p)).collect())
    }
}

pub fn select(mut pts: Vec<P>, near: Option<P>) -> Result<P, String> {
    if let Some(q) = near {
        pts.sort_by(|a, b| a.distance(q).total_cmp(&b.distance(q)))
    }
    let p = *pts.first().ok_or("no matching point on finite curves")?;
    for b in &pts[1..] {
        if *b == p {
            continue;
        }
        if near.is_none_or(|q| (q.distance(p) - q.distance(*b)).abs() <= EPS * q.distance(*b)) {
            return Err("AMBIGUOUS_SNAP: specify near to select a unique solution".into());
        }
        break;
    }
    Ok(p)
}

impl Path {
    pub fn new(e: &EntityType) -> Result<Self, String> {
        use EntityType::*;
        let mut spans = vec![];
        let mut closed = false;
        match e {
            Line(_) => spans.push(Span {
                chord: line(e)?,
                arc: None,
            }),
            LwPolyline(p)
                if p.elevation == 0. && p.normal == Vector3::UNIT_Z && p.vertices.len() >= 2 =>
            {
                closed = p.is_closed;
                let n = p.vertices.len();
                let point = |i: usize| {
                    let v = p.vertices[i % n].location;
                    P::new(v.x, v.y)
                };
                for i in 0..n - 1 + usize::from(closed) {
                    let (a, b) = (point(i), point(i + 1));
                    let bulge = p.vertices[i].bulge;
                    let arc = if bulge == 0. {
                        None
                    } else {
                        Some(
                            cad_kernel::curves::bulge_arc(coords(a), coords(b), bulge)
                                .ok_or("invalid bulge arc")?,
                        )
                    };
                    spans.push(Span {
                        chord: kurbo::Line::new(a, b),
                        arc,
                    });
                }
            }
            _ => {
                let (center, r, start, sweep) = match e {
                    Circle(c) if c.normal == Vector3::UNIT_Z && c.center.z == 0. => {
                        closed = true;
                        (xy(c.center), c.radius, 0., TAU)
                    }
                    Arc(a) if a.normal == Vector3::UNIT_Z && a.center.z == 0. => (
                        xy(a.center),
                        a.radius,
                        a.start_angle,
                        (a.end_angle - a.start_angle).rem_euclid(TAU),
                    ),
                    _ => return Err("expected XY LINE, CIRCLE, ARC or LWPOLYLINE".into()),
                };
                if r <= 0. {
                    return Err("invalid radius".into());
                }
                let arc = kurbo::Arc::new(center, (r, r), start, sweep, 0.);
                let a = center + Vec2::from_angle(start) * r;
                let b = if closed {
                    a
                } else {
                    center + Vec2::from_angle(start + sweep) * r
                };
                spans.push(Span {
                    chord: kurbo::Line::new(a, b),
                    arc: Some(arc),
                });
            }
        }
        if spans.iter().any(|s| {
            !s.chord.is_finite()
                || !s.length().is_finite()
                || s.length() <= 0.
                || (!closed && s.chord.p0 == s.chord.p1)
        }) {
            return Err("degenerate curve segment".into());
        }
        Ok(Self { spans, closed })
    }
    pub fn hits(&self, b: &Self) -> Result<Vec<Hit>, String> {
        check_pairs(self.spans.len(), b.spans.len())?;
        let mut out = vec![];
        for (i, s) in self.spans.iter().enumerate() {
            if i % 256 == 0 {
                crate::cache_version::check_cancelled()?;
            }
            for (j, edge) in b.spans.iter().enumerate() {
                for p in s.intersections(*edge, false)? {
                    let t = s.parameter(p);
                    out.push(Hit {
                        first: self.index(i, t),
                        second: b.index(j, edge.parameter(p)),
                        point: s.at(t),
                    });
                }
            }
        }
        Ok(out)
    }
    fn index(&self, i: usize, t: f64) -> f64 {
        if self.closed && i + 1 == self.spans.len() && t == 1. {
            0.
        } else {
            i as f64 + t
        }
    }
    pub fn nearest(&self, q: P) -> Result<(f64, P), String> {
        let mut candidates = vec![];
        for (i, s) in self.spans.iter().enumerate() {
            let mut push = |t: f64| candidates.push((self.index(i, t), s.at(t)));
            if s.arc.is_some() {
                push(0.);
                push(1.);
                for p in s.feet(q, false)? {
                    push(s.parameter(p))
                }
            } else {
                push(s.chord.nearest(q, 0.).t)
            }
        }
        candidates.sort_by(|a, b| a.1.distance(q).total_cmp(&b.1.distance(q)));
        let (t, p) = candidates[0];
        if candidates
            .iter()
            .skip(1)
            .any(|(u, b)| *u != t && (p.distance(q) - b.distance(q)).abs() <= EPS * b.distance(q))
        {
            return Err("AMBIGUOUS_SNAP: multiple nearest curve parameters".into());
        }
        Ok((t, p))
    }
}
