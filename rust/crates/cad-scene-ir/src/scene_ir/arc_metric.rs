//! Arc length of c + u cos(t) + v sin(t), independent of translation.
use kurbo::common::GAUSS_LEGENDRE_COEFFS_16;
use std::f64::consts::PI;

pub(super) struct ArcMetric {
    u: [f64; 3],
    v: [f64; 3],
    scale: f64,
    minimum: f64,
    pub(super) circle: Option<f64>,
}

impl ArcMetric {
    pub(super) fn xy(u: (f64, f64), v: (f64, f64)) -> Self {
        Self::new([u.0, u.1, 0.], [v.0, v.1, 0.])
    }

    pub(super) fn new(u: [f64; 3], v: [f64; 3]) -> Self {
        let scale = u.iter().chain(&v).map(|x| x.abs()).fold(0., f64::max);
        let normalize = |x| if scale == 0. { 0. } else { x / scale };
        let u = u.map(normalize);
        let v = v.map(normalize);
        let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let (uu, vv, uv) = (dot(u, u), dot(v, v), dot(u, v));
        let tol = 16. * f64::EPSILON * uu.max(vv);
        let circle = (uu > 0. && vv > 0. && (uu - vv).abs() <= tol && uv.abs() <= tol)
            .then(|| uu.sqrt() * scale);
        let minimum = if circle.is_some() {
            0.
        } else {
            0.5 * (2. * uv).atan2(uu - vv)
        };
        Self {
            u,
            v,
            scale,
            minimum,
            circle,
        }
    }

    fn speed(&self, t: f64) -> f64 {
        let (s, c) = t.sin_cos();
        let d = |i: usize| self.v[i] * c - self.u[i] * s;
        (d(0).powi(2) + d(1).powi(2) + d(2).powi(2)).sqrt()
    }

    // A flat ellipse can turn almost discontinuously at a speed minimum.
    // Limit panel width there even when all quadrature nodes miss the turn.
    fn panel(&self, a: f64, width: f64, left: f64, right: f64, depth: u8) -> f64 {
        let half = 0.5 * width;
        let middle = a + half;
        // At a speed minimum even a sub-ulp interval can exceed both
        // endpoint speeds. Never recurse if the midpoint rounds to an end.
        if depth > 0 && width > left.min(right) && a < middle && middle < a + width {
            let mid = self.speed(middle);
            return self.panel(a, half, left, mid, depth - 1)
                + self.panel(middle, half, mid, right, depth - 1);
        }
        half * GAUSS_LEGENDRE_COEFFS_16.iter()
            .map(|&(weight, node)| weight * self.speed(a + half * (1. + node)))
            .sum::<f64>()
    }

    pub(super) fn length(&self, start: f64, sweep: f64) -> f64 {
        if let Some(radius) = self.circle {
            return radius * sweep.abs();
        }
        let start = (start + sweep.min(0.)).rem_euclid(2. * PI);
        let span = sweep.abs();
        if !start.is_finite() || !span.is_finite() {
            return f64::NAN;
        }
        // Speed repeats every half turn. Place panel boundaries at its minima.
        let first = (self.minimum - start).rem_euclid(PI).min(span);
        let integrate = |a, w| {
            if w == 0. {
                return 0.;
            }
            self.panel(a, w, self.speed(a), self.speed(a + w), 26)
        };
        let mut length = integrate(start, first);
        let rest = span - first;
        if rest >= PI {
            length += (rest / PI).floor() * integrate(self.minimum, PI);
        }
        length += integrate(self.minimum, rest % PI);
        self.scale * length
    }

    // For each circular subarc shorter than pi, the endpoint chord and
    // the two endpoint tangents bound its length after any linear map.
    // Evaluate their vectors directly to avoid subtracting world positions.
    pub(super) fn bounds(&self, start: f64, sweep: f64) -> Option<[f64; 2]> {
        if !start.is_finite() || !sweep.is_finite() || sweep.abs() > 2. * PI {
            return None;
        }
        let n = super::adaptive_arc_steps(sweep.abs(), self.scale);
        let step = sweep / n as f64;
        let half = step.abs() * 0.5;
        let mut chords = 0.;
        let mut tangents = 0.;
        let mut left = self.speed(start);
        for i in 0..n {
            let right = self.speed(start + (i + 1) as f64 * step);
            chords += self.speed(start + (i as f64 + 0.5) * step);
            tangents += left + right;
            left = right;
        }
        Some([
            2. * half.sin() * chords * self.scale,
            half.tan() * tangents * self.scale,
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapsed_midpoint_does_not_duplicate_panels() {
        let metric = ArcMetric::xy((0.9999999999999675, 0.), (1., 0.));
        let a = metric.minimum;
        let width = a.next_up() - a;
        assert!(metric.speed(a) < width);
        // The recursive depth must not affect the result when no interior
        // parameter is representable, even with a large remaining budget.
        for w in [width, width * 0.25] {
            let panel = |depth| metric.panel(a, w, metric.speed(a), metric.speed(a + w), depth);
            assert_eq!(panel(26), panel(0));
        }
        let amplitude = 0.9999999999999675_f64.hypot(1.);
        for sweep in [PI, -PI, 2. * PI, -2. * PI] {
            let expected = 2. * amplitude * (sweep.abs() / PI);
            let length = metric.length(a.next_down(), sweep);
            assert!((length - expected).abs() <= 2e-14 * expected);
        }
    }

    #[test]
    fn tiny_sweep_away_from_turn_still_contributes_length() {
        let metric = ArcMetric::new([3., 0., 0.], [0., 0., 4.]);
        let start = 1.0_f64;
        let width = f64::EPSILON / 4.;
        assert_eq!(start + width, start);
        let expected = (3. * start.sin()).hypot(4. * start.cos()) * width;
        for sweep in [width, -width] {
            let length = metric.length(start, sweep);
            assert!((length - expected).abs() < expected * 1e-14);
        }
    }
}
