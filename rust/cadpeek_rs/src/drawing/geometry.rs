//! Native XY geometry shared by path operations, construction and HATCH.
//! A finite crossing, an extended support and a verified HATCH corner have
//! different acceptance criteria. Keep these explicit at their callers.
mod offset;
pub(in crate::drawing) use crate::scene_ir::supported_cycle;
pub(in crate::drawing) mod spline;
use super::schema::Point;
use crate::CadError;
use acadrust::{EntityType, Vector3};
use cavalier_contours::core::math::{
    circle_circle_intr, line_circle_intr, vec2, CircleCircleIntr, LineCircleIntr,
};
use geo::line_intersection::{line_intersection, LineIntersection};
use geo::{kernels::RobustKernel, Kernel, Orientation};
use kurbo::{Arc, Line, ParamCurve, Point as P, Vec2};
pub(crate) use offset::sanitize_bulge_polyline;
pub(in crate::drawing) use offset::{offset_polyline, offset_polyline_sharp, translated};
use std::f64::consts::TAU;

pub(super) fn xy(p: Vector3) -> P {
    P::new(p.x, p.y)
}
pub(super) fn coords(p: P) -> Point {
    [p.x, p.y]
}
pub(super) fn line(e: &EntityType) -> Result<Line, String> {
    if let EntityType::Line(l) = e {
        if l.start.z == 0. && l.end.z == 0. && l.normal == Vector3::UNIT_Z {
            let segment = Line::new(xy(l.start), xy(l.end));
            if segment.length() > 0. && segment.length().is_finite() {
                return Ok(segment);
            }
        }
    }
    Err("expected a nondegenerate XY LINE".into())
}
pub(super) fn hit(a: Line, b: Line) -> Result<Option<P>, String> {
    let edge = |l: Line| geo::Line::new(coords(l.p0), coords(l.p1));
    match line_intersection(edge(a), edge(b)) {
        Some(LineIntersection::SinglePoint { intersection, .. }) => {
            Ok(Some(P::new(intersection.x, intersection.y)))
        }
        Some(LineIntersection::Collinear { .. }) => Err("AMBIGUOUS_SNAP: overlapping lines".into()),
        None => Ok(None),
    }
}

pub const EPS: f64 = 128. * f64::EPSILON;

#[derive(Clone, Copy)]
pub struct Span {
    pub chord: Line,
    pub arc: Option<Arc>,
}

/// Intersection of infinite supports. The caller decides which finite
/// endpoints or incidence certificates are required by this operation.
pub(in crate::drawing) fn crossing(a: Line, b: Line) -> Option<P> {
    a.crossing_point(b).filter(|p| p.is_finite())
}

// The saved intersection can be rounded to an adjacent floating-point
// coordinate. Test the support against the enclosure of that stored point.
// This tests the infinite support only. Check finite segment bounds separately.
pub(in crate::drawing) fn incident(l: Line, p: P) -> bool {
    let mut left = false;
    let mut right = false;
    for x in [p.x.next_down(), p.x.next_up()] {
        for y in [p.y.next_down(), p.y.next_up()] {
            match RobustKernel::orient2d(coords(l.p0).into(), coords(l.p1).into(), [x, y].into()) {
                Orientation::Collinear => return true,
                Orientation::Clockwise => right = true,
                Orientation::CounterClockwise => left = true,
            }
        }
    }
    left && right
}

pub(in crate::drawing) fn corner(moved: Line, adjacent: Line) -> Result<P, CadError> {
    // kurbo evaluates the intersection on its second argument. When a
    // component cancels near zero, evaluate on the other support as well.
    // Either candidate must pass the same two incidence predicates.
    let valid = |&p: &P| incident(moved, p) && incident(adjacent, p);
    crossing(moved, adjacent)
        .filter(valid)
        .or_else(|| crossing(adjacent, moved).filter(valid))
        .ok_or_else(|| CadError::invalid_args("no unique finite HATCH corner"))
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
    /// A full circle has its seam at both ends. An open segment must
    /// have two distinguishable endpoints even on a large world grid.
    pub(in crate::drawing) fn valid(self, closed: bool) -> bool {
        let length = self.length();
        self.chord.is_finite()
            && length.is_finite()
            && length > 0.
            && (closed || self.chord.p0 != self.chord.p1)
    }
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
        let pts = self.support_intersections(other, extend)?;
        Ok(pts
            .into_iter()
            .filter(|p| p.is_finite() && (extend || self.contains(*p)) && other.contains(*p))
            .collect())
    }
    pub(in crate::drawing) fn support_intersections(
        self, other: Self, extend: bool,
    ) -> Result<Vec<P>, String> {
        let pts = match (self.arc, other.arc) {
            (None, None) if !extend => hit(self.chord, other.chord)?.into_iter().collect(),
            (None, None) => crossing(self.chord, other.chord).into_iter().collect(),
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
        Ok(pts)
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
