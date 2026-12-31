//! Native XY path parameters: segment index + fraction of that segment's sweep/length.
pub(super) use super::geometry::{Span, EPS};
use super::geometry::{coords, line, xy};
use acadrust::{EntityType, Vector3};
use kurbo::{ParamCurveNearest, Point as P, Vec2};
use std::f64::consts::TAU;

pub(super) fn check_pairs(a: usize, b: usize) -> Result<(), String> {
    if a.saturating_mul(b) > 1_000_000 {
        return Err("too many curve pairs".into());
    }
    Ok(())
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
        if spans.iter().any(|s| !s.valid(closed)) {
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
    /// The span a path parameter lies on. An open path's end point has parameter
    /// `spans.len()`, which belongs to the last span rather than wrapping to the first.
    pub fn segment(&self, t: f64) -> usize {
        (t.floor() as usize).min(self.spans.len() - 1)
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
