//! Polynomial branch contacts in local coordinates, before flattening.
use super::{bezier_power, SplineContact, SplineSpan};
use kurbo::{common::solve_itp, CubicBez, ParamCurve, ParamCurveDeriv, PathSeg, Point, Vec2};
use polycool::Poly;

const PARAM_EPS: f64 = 64. * f64::EPSILON;

fn coefficients(c: CubicBez) -> [Vec2; 3] {
    let (a, b, d) = (c.p1 - c.p0, c.p2 - c.p1, c.p3 - c.p2);
    [a * 3., (b - a) * 3., d - b - (b - a)]
}

fn noise(c: CubicBez) -> f64 {
    [c.p0, c.p1, c.p2, c.p3]
        .iter()
        .map(|p| p.to_vec2().hypot())
        .fold(0., f64::max)
        * PARAM_EPS
}

fn transverse(a: CubicBez, b: CubicBez, t: f64, u: f64) -> Option<SplineContact> {
    let (p, q) = (a.eval(t), b.eval(u));
    let (v, w) = (a.deriv().eval(t).to_vec2(), b.deriv().eval(u).to_vec2());
    let eps = noise(a).max(noise(b));
    if !(p.distance(q) <= eps
        && v.cross(w).abs() > 1e-7 * v.hypot() * w.hypot()
        && t.min(1. - t) * v.hypot() > eps
        && u.min(1. - u) * w.hypot() > eps)
    {
        return None;
    }
    let p = p.midpoint(q);
    Some(SplineContact {
        spans: [0, 0],
        local: [t, u],
        xy: [p.x, p.y],
    })
}

pub struct CommonProjection {
    pub reversed: bool,
    pub contacts: Vec<SplineContact>,
}

impl SplineSpan {
    /// For C(t)=A t^3+B t^2+C t+D, divide C(t)-C(u) by t-u.
    /// The remaining vector equation is linear in t+u and (t+u)^2-tu.
    pub fn cubic_loop(&self) -> Option<SplineContact> {
        let PathSeg::Cubic(c) = self.polynomial()? else {
            return None;
        };
        let [linear, quad, cubic] = coefficients(c);
        let det = cubic.cross(quad);
        if det.abs() <= noise(c) * (cubic.hypot() + quad.hypot()) {
            return None;
        }
        let sum = linear.cross(cubic) / det;
        let product = sum * sum + linear.cross(quad) / det;
        let mut roots = Poly::new([product, -sum, 1.]).roots();
        roots.sort_by(f64::total_cmp);
        let &[a, b] = roots.as_slice() else {
            return None;
        };
        if !(0. < a && a < b && b < 1. && c.eval(a).distance(c.eval(a.midpoint(b))) > noise(c)) {
            return None;
        }
        transverse(c, c, a, b)
    }

    /// Implicitize the quadratic in its own affine frame. Substituting
    /// a cubic gives a sextic even when its projection turns back.
    pub fn cubic_quad_contacts(&self, other: &Self) -> Option<Vec<SplineContact>> {
        let (PathSeg::Cubic(a), PathSeg::Quad(b)) = (self.polynomial()?, other.polynomial()?)
        else {
            return None;
        };
        let x = (b.p1 - b.p0) * 2.;
        let y = (b.p2 - b.p1) - (b.p1 - b.p0);
        let det = x.cross(y);
        let eps = noise(a).max(noise(b.raise()));
        let error = eps * x.hypot().max(y.hypot()) / det.abs();
        if error.is_nan() || error >= 1e-7 || self.cubic_loop().is_some() {
            return None;
        }
        let [v, w, z] = coefficients(a);
        let basis = [a.p0 - b.p0, v, w, z];
        let u = Poly::new(basis.map(|p| p.cross(y) / det));
        let mut residual = [0.; 7];
        for (i, &coefficient) in u.coeffs().iter().enumerate() {
            residual[i] -= x.cross(basis[i]) / det;
            for (j, &other) in u.coeffs().iter().enumerate() {
                residual[i + j] += coefficient * other;
            }
        }
        let poly = Poly::new(residual);
        if !poly.is_finite() {
            return None;
        }
        // Use the expanded sextic only for its stationary points. Its
        // alternating coefficients can cancel near the far end of the span.
        let local = CubicBez::new(
            (a.p0 - b.p0).to_point(),
            (a.p1 - b.p0).to_point(),
            (a.p2 - b.p0).to_point(),
            (a.p3 - b.p0).to_point(),
        );
        let at = |t| {
            let p = local.eval(t).to_vec2();
            let s = p.cross(y) / det;
            (s, s * s - x.cross(p) / det)
        };
        let mut stations = vec![0.];
        stations.extend(poly.deriv().roots_between(0., 1., PARAM_EPS));
        stations.push(1.);
        let mut hits = Vec::new();
        for interval in stations.windows(2) {
            let (l, r) = (interval[0], interval[1]);
            let (f, g) = (at(l).1, at(r).1);
            if !f.is_finite() || !g.is_finite() || f.abs().min(g.abs()) <= error {
                return None;
            }
            if f.signum() == g.signum() {
                continue;
            }
            let t = solve_itp(
                |t| at(t).1 * g.signum(),
                l,
                r,
                2. * f64::EPSILON,
                1,
                0.2 / (r - l),
                f * g.signum(),
                g.abs(),
            );
            let s = at(t).0;
            if s < -error || s > 1. + error {
                continue;
            }
            hits.push(transverse(a, b.raise(), t, s)?);
        }
        (hits.len() >= 2).then_some(hits)
    }

    /// If all control differences are parallel and the perpendicular
    /// projection is strictly ordered, equal stations imply equal parameters.
    /// The signed gap is then a single cubic, even for two inflected curves.
    pub fn common_projection(&self, other: &Self) -> Option<CommonProjection> {
        let (a, b) = (self.polynomial()?.to_cubic(), other.polynomial()?.to_cubic());
        let reversed = (a.p3 - a.p0).dot(b.p3 - b.p0) < 0.;
        let b = if reversed {
            CubicBez::new(b.p3, b.p2, b.p1, b.p0)
        } else {
            b
        };
        let p = [a.p0, a.p1, a.p2, a.p3];
        let q = [b.p0, b.p1, b.p2, b.p3];
        let diff: [Vec2; 4] = std::array::from_fn(|i| p[i] - q[i]);
        let eps = noise(a).max(noise(b));
        let normal = diff
            .into_iter()
            .max_by(|x, y| x.hypot().total_cmp(&y.hypot()))?;
        if normal.hypot() <= eps {
            return None;
        }
        let normal = normal.normalize();
        let axis = normal.turn_90();
        let sign = axis.dot(a.p3 - a.p0).signum();
        if diff.iter().any(|d| axis.dot(*d).abs() > eps)
            || [p, q]
                .iter()
                .any(|net| net.windows(2).any(|w| sign * axis.dot(w[1] - w[0]) <= eps))
        {
            return None;
        }
        let gap = Poly::new(bezier_power(4, |i| normal.dot(diff[i])));
        if !gap.is_finite() {
            return None;
        }
        let mut stations = vec![0., 1.];
        stations.extend(
            gap.deriv()
                .roots()
                .into_iter()
                .filter(|&t| t > 0. && t < 1.),
        );
        stations.sort_by(f64::total_cmp);
        let mut roots = Vec::new();
        for pair in stations.windows(2) {
            let (l, r) = (pair[0], pair[1]);
            let (u, v) = (gap.eval(l), gap.eval(r));
            if u.abs() <= eps {
                roots.push(l);
            } else if v.abs() > eps && u.signum() != v.signum() {
                roots.push(solve_itp(
                    |t| gap.eval(t) * v.signum(),
                    l,
                    r,
                    PARAM_EPS,
                    1,
                    0.2 / (r - l),
                    u * v.signum(),
                    v.abs(),
                ));
            }
        }
        if gap.eval(1.).abs() <= eps {
            roots.push(1.);
        }
        let mut contacts = Vec::new();
        for t in roots {
            if !(t > PARAM_EPS && t < 1. - PARAM_EPS) {
                return None;
            }
            let (p, q) = (a.eval(t), b.eval(t));
            if p.distance(q) > 2. * eps {
                return None;
            }
            let Point { x, y } = p.midpoint(q);
            contacts.push(SplineContact {
                spans: [0, 0],
                local: [t, if reversed { 1. - t } else { t }],
                xy: [x, y],
            });
        }
        Some(CommonProjection { reversed, contacts })
    }
}
