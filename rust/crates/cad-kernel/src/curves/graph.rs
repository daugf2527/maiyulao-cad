//! Intersections of two piecewise rational graphs. Work in the placed
//! plane; neither the chord samples nor a parameter shared by A and B
//! are assumed to be points of intersection.
use super::{SplineMap, SplineSpan};
use kurbo::{common::solve_itp, CubicBez, ParamCurve, ParamCurveDeriv, Point, Vec2};

#[derive(Clone, Copy, Debug)]
pub struct SplineContact {
    pub spans: [usize; 2],
    pub local: [f64; 2],
    pub xy: [f64; 2],
}

impl SplineSpan {
    /// A shallow crossing can amplify a few coordinate ulps into many
    /// parameter ulps. Reproject a proposed common node on the local tangent,
    /// then require the actual rational curve to pass through it.
    pub fn parameter_at_contact(&self, near: f64, node: [f64; 2]) -> Option<f64> {
        let point = Point::new(node[0], node[1]);
        let (num, den) = self.homogeneous(|p| (p - point).to_point()).ok()?;
        let scale = [num.p0, num.p1, num.p2, num.p3]
            .iter()
            .map(|p| p.to_vec2().hypot())
            .fold(point.to_vec2().hypot(), f64::max);
        let v = num.deriv().eval(near).to_vec2();
        let dt = num.eval(near).to_vec2().dot(v) / v.hypot2();
        let t = near - dt;
        if !(dt.abs() < f64::EPSILON.sqrt() && t > 0. && t < 1.) {
            return None;
        }
        let residual = num.eval(t).to_vec2().hypot() / den.eval(t).x;
        (residual <= 32. * f64::EPSILON * scale).then_some(t)
    }
}

struct Graph {
    num: CubicBez,
    den: CubicBez,
    range: [f64; 2],
    reversed: bool,
    bend: f64,
}

fn root(f: impl FnMut(f64) -> f64, l: f64, r: f64) -> f64 {
    solve_itp(f, 0., 1., 4. * f64::EPSILON, 1, 0.2, l, r)
}

impl Graph {
    fn new(span: &SplineSpan, origin: Point, axis: Vec2, eps: f64) -> Option<Self> {
        let (mut num, mut den) = span
            .homogeneous(|p| Point::new(axis.dot(p - origin), axis.cross(p - origin)))
            .ok()?;
        let reversed = num.p0.x / den.p0.x > num.p3.x / den.p3.x;
        if reversed {
            let reverse = |c: CubicBez| CubicBez::new(c.p3, c.p2, c.p1, c.p0);
            num = reverse(num);
            den = reverse(den);
        }
        if !num.is_finite()
            || !den.is_finite()
            || [den.p0, den.p1, den.p2, den.p3].iter().any(|w| w.x < 1e-6)
        {
            return None;
        }
        let p = [num.p0, num.p1, num.p2, num.p3];
        let w = [den.p0, den.p1, den.p2, den.p3];
        let p: [Vec2; 4] = std::array::from_fn(|i| p[i].to_vec2() / w[i].x);
        // Ordered controls with positive weights give a monotone projection.
        // A convex control polygon stays convex under rational subdivision.
        let mut bend = 0.;
        for edge in p.windows(2) {
            if edge[1].x - edge[0].x <= eps {
                return None;
            }
        }
        for triple in p.windows(3) {
            let a = triple[1] - triple[0];
            let b = triple[2] - triple[1];
            let turn = a.cross(b);
            if turn.abs() > eps * (a.hypot() + b.hypot()) {
                if turn * bend < 0. {
                    return None;
                }
                bend = turn.signum();
            }
        }
        Some(Self {
            num,
            den,
            range: [p[0].x, p[3].x],
            reversed,
            bend,
        })
    }

    fn at(&self, x: f64) -> (f64, Point, f64) {
        let [lo, hi] = self.range;
        let t = if x <= lo {
            0.
        } else if x >= hi {
            1.
        } else {
            root(
                |t| self.num.eval(t).x / self.den.eval(t).x - x,
                lo - x,
                hi - x,
            )
        };
        let p = self.num.eval(t).to_vec2() / self.den.eval(t).x;
        let d = self.num.deriv().eval(t).to_vec2() - p * self.den.deriv().eval(t).x;
        (
            if self.reversed { 1. - t } else { t },
            p.to_point(),
            d.y / d.x,
        )
    }
}

impl SplineMap {
    /// Refuse folds, ambiguous contacts and unverified station intervals.
    /// A failed test is not evidence of disjointness.
    pub fn graph_contacts(&self, other: &Self) -> Option<Vec<SplineContact>> {
        let endpoints = |map: &Self| {
            let start = map
                .spans
                .first()?
                .with_controls_xyw(|p| p.first().map(|q| Point::new(q[0], q[1])))??;
            let end = map
                .spans
                .last()?
                .with_controls_xyw(|p| p.last().map(|q| Point::new(q[0], q[1])))??;
            Some([start, end])
        };
        let [origin, end] = endpoints(self)?;
        let [c, d] = endpoints(other)?;
        let forward = end - origin;
        let start = if forward.dot(d - c) > 0. { c } else { d };
        let axis = (start - origin).turn_90().normalize();
        let scale = forward.hypot().max(c.distance(d));
        let eps = 256.
            * f64::EPSILON
            * [origin, end, c, d]
                .iter()
                .map(|p| p.to_vec2().hypot())
                .fold(scale, f64::max);
        // Translation affects coordinate resolution, not the local shape.
        // Check each projected step and each gap against that resolution
        // below, rather than rejecting on the drawing offset alone.
        if !(scale.is_finite() && scale > eps && origin.distance(start) > eps) {
            return None;
        }
        let graphs = |map: &Self| {
            let spans = map
                .spans
                .iter()
                .map(|s| Graph::new(s, origin, axis, eps))
                .collect::<Option<Vec<_>>>()?;
            spans
                .iter()
                .all(|s| s.reversed == spans[0].reversed)
                .then_some(spans)
        };
        let (a, b) = (graphs(self)?, graphs(other)?);
        let mut hits = Vec::new();
        for (i, a) in a.iter().enumerate() {
            for (j, b) in b.iter().enumerate() {
                let lo = a.range[0].max(b.range[0]);
                let hi = a.range[1].min(b.range[1]);
                if hi <= lo {
                    continue;
                }
                if a.bend * b.bend > 0. {
                    return None;
                }
                // Opposite curvatures make the gap derivative monotone.
                // Its one possible zero separates two monotone root brackets.
                let slope = |x| a.at(x).2 - b.at(x).2;
                let gap = |x| a.at(x).1.y - b.at(x).1.y;
                let (l, r) = (slope(lo), slope(hi));
                if !l.is_finite() || !r.is_finite() {
                    return None;
                }
                let mut stations = vec![lo];
                if l * r < 0. {
                    let x = |t: f64| (hi - lo).mul_add(t, lo);
                    stations.push(x(root(
                        |t| slope(x(t)) * r.signum(),
                        l * r.signum(),
                        r.abs(),
                    )));
                }
                stations.push(hi);
                for bounds in stations.windows(2) {
                    let (left, right) = (bounds[0], bounds[1]);
                    let (u, v) = (gap(left), gap(right));
                    if !u.is_finite() || !v.is_finite() || u.abs().min(v.abs()) <= eps {
                        return None;
                    }
                    if u.signum() == v.signum() {
                        continue;
                    }
                    let x = |t: f64| (right - left).mul_add(t, left);
                    let hit = x(root(|t| gap(x(t)) * v.signum(), u * v.signum(), v.abs()));
                    let (t, p, m) = a.at(hit);
                    let (s, q, n) = b.at(hit);
                    let sine = (m - n).abs() / (m.hypot(1.) * n.hypot(1.));
                    if !(p.distance(q) <= eps && sine > 1e-7 && t.min(s) > 0. && t.max(s) < 1.) {
                        return None;
                    }
                    let world = origin + axis * p.x + axis.turn_90() * p.y;
                    hits.push(SplineContact {
                        spans: [i, j],
                        local: [t, s],
                        xy: [world.x, world.y],
                    });
                }
            }
        }
        Some(hits)
    }
}
