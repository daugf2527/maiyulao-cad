//! Recover a transverse crossing when a closest-point solver stops at an endpoint.
use super::{tangent_sine, Curve};
use kurbo::common::solve_itp;

struct Branch<'a> {
    curve: &'a Curve,
    axis: usize,
    domain: [f64; 2],
    extent: [f64; 2],
}

impl<'a> Branch<'a> {
    fn new(curve: &'a Curve, axis: usize) -> Option<Self> {
        let net = curve.control_points();
        if net.len() != curve.degree() + 1 || net.iter().any(|p| p.z <= 0.) {
            return None;
        }
        let (lo, hi) = curve.knots_domain();
        let mut domain = [lo, hi];
        let mut extent = domain.map(|t| curve.point_at(t)[axis]);
        if extent[0] > extent[1] {
            domain.reverse();
            extent.reverse();
        }
        // Positive weights and ordered controls imply monotonic projection.
        let direction = (domain[1] - domain[0]).signum();
        if extent[0] >= extent[1]
            || !net.windows(2).all(|w| {
                let [a, b] = [&w[0], &w[1]];
                direction * (b[axis] / b.z - a[axis] / a.z) >= 0.
            })
        {
            return None;
        }
        Some(Self {
            curve,
            axis,
            domain,
            extent,
        })
    }

    fn at(&self, x: f64) -> (f64, f64) {
        let [a, b] = self.domain;
        let param = |s: f64| (b - a).mul_add(s, a).clamp(a.min(b), a.max(b));
        let [left, right] = self.extent;
        let t = if x <= left {
            a
        } else if x >= right {
            b
        } else {
            param(solve_itp(
                |s| self.curve.point_at(param(s))[self.axis] - x,
                0.,
                1.,
                2. * f64::EPSILON,
                1,
                0.2,
                left - x,
                right - x,
            ))
        };
        (t, self.curve.point_at(t)[1 - self.axis])
    }
}

// Opposite signs are evidence of a crossing. An endpoint match or a
// tangency alone must never become an interior split.
pub(super) fn crossing(a: &Curve, b: &Curve) -> Option<[f64; 2]> {
    let span = |c: &Curve| {
        let (lo, hi) = c.knots_domain();
        (c.point_at(hi) - c.point_at(lo)).abs()
    };
    let (da, db) = (span(a), span(b));
    let axis = usize::from(da.y.min(db.y) > da.x.min(db.x));
    let (a, b) = (Branch::new(a, axis)?, Branch::new(b, axis)?);
    let lo = a.extent[0].max(b.extent[0]);
    let hi = a.extent[1].min(b.extent[1]);
    let scale = da.norm().max(db.norm());
    let noise = 64. * f64::EPSILON * scale;
    if !scale.is_finite() || hi - lo <= noise {
        return None;
    }
    let station = |s: f64| (hi - lo).mul_add(s, lo).clamp(lo, hi);
    let gap = |x| a.at(x).1 - b.at(x).1;
    let (l, r) = (gap(lo), gap(hi));
    let sign = r.signum();
    if !(l * sign < -noise && r * sign > noise) {
        return None;
    }
    let s = solve_itp(
        |s| gap(station(s)) * sign,
        0.,
        1.,
        4. * f64::EPSILON,
        1,
        0.2,
        l * sign,
        r * sign,
    );
    let x = station(s);
    let (u, v) = (a.at(x).0, b.at(x).0);
    let sine = tangent_sine(a.curve, u, b.curve, v);
    let residual = (a.curve.point_at(u) - b.curve.point_at(v)).norm();
    let inside = |c: &Curve, t| {
        let (lo, hi) = c.knots_domain();
        lo < t && t < hi
    };
    (inside(a.curve, u)
        && inside(b.curve, v)
        && sine.is_finite()
        && sine > 0.
        && residual <= noise
        && (x - lo).min(hi - x) * sine > noise)
        .then_some([u, v])
}

// A tangential endpoint returned by Curvo can mask two interior crossings.
// Commit both sides of the same junction together or leave it untouched.
#[derive(Clone, Copy)]
pub(super) struct Candidate {
    pub residual: f64,
    pub trunk: super::Chord,
    pub arm: super::Chord,
    pub junction: super::Point,
    pub contact: f64,
    pub parameters: [f64; 2],
    pub point: super::Point,
}

impl Candidate {
    pub fn paired(&self, all: &[Self], tol: f64) -> bool {
        let same = |other: &&Self| {
            self.trunk == other.trunk
                && (self.junction.0 - other.junction.0).hypot(self.junction.1 - other.junction.1)
                    <= tol
        };
        let mut neighbors = all.iter().filter(same).filter(|p| p.arm != self.arm);
        let Some(other) = neighbors.next() else {
            return false;
        };
        if neighbors.next().is_some() {
            return false;
        }
        // Mutual uniqueness prevents a chain of nearby contacts from admitting
        // just one member. Both intersections must straddle both contacts.
        let (a, b) = (self.parameters[0], other.parameters[0]);
        [self.contact, other.contact]
            .into_iter()
            .all(|t| a.min(b) < t && t < a.max(b))
            && (self.point.0 - other.point.0).hypot(self.point.1 - other.point.1) > tol
            && all
                .iter()
                .filter(|p| {
                    p.trunk == other.trunk
                        && (p.junction.0 - other.junction.0).hypot(p.junction.1 - other.junction.1)
                            <= tol
                })
                .count()
                == 2
    }
}

pub(super) fn recover(
    scene: &super::NormalizedScene,
    keys: [super::Chord; 2],
    pieces: [&super::Piece; 2],
    contact: [f64; 2],
    tol: f64,
) -> Option<Candidate> {
    let end = |i: usize| pieces[i].interval.contains(&contact[i]);
    let (trunk, arm) = match (end(0), end(1)) {
        (false, true) => (0, 1),
        (true, false) => (1, 0),
        _ => return None,
    };
    let a = pieces[trunk];
    let b = pieces[arm];
    super::super::polygonize::plane(
        keys.iter()
            .map(|key| scene.entities[key[0]].source_z_bounds()),
    )
    .inspect_err(|reason| {
        crate::cad_trace!("topo.spline_fallback","reason"=>reason,"chords"=>keys);
    })
    .ok()?;
    let junction = b.curve.point_at(contact[arm]);
    let source = |i: usize| super::span(scene, super::EdgeSource::whole(keys[i][0], keys[i][1]));
    let arm_span = source(arm)?;
    let origin = arm_span.with_controls_xyw(|net| {
        let p = if contact[arm] == 0. {
            net.first()
        } else if contact[arm] == 1. {
            net.last()
        } else {
            None
        }?;
        Some([p[0], p[1]])
    })??;
    // Recenter the source controls before trimming to preserve the small
    // normal separation. Recheck in the graph frame before accepting a cut.
    let local_a = super::curve(source(trunk)?, origin, a.interval)?;
    let local_b = super::curve(arm_span, origin, b.interval)?;
    let [u, v] = crossing(&local_a, &local_b)?;
    let (point, residual, sine) = super::checked_hit(a, b, u, v, tol)
        .inspect_err(|reason| {
            crate::cad_trace!("topo.spline_fallback","reason"=>reason,"chords"=>keys);
        })
        .ok()?;
    if !sine.is_finite() || sine <= 0. || (point.0 - junction.x).hypot(point.1 - junction.y) <= tol
    {
        return None;
    }
    Some(Candidate {
        trunk: keys[trunk],
        arm: keys[arm],
        residual,
        junction: (junction.x, junction.y),
        contact: contact[trunk],
        parameters: [u, v],
        point,
    })
}

#[cfg(test)]
mod tests {
    use super::super::curve_from_controls;
    use super::*;

    #[test]
    fn cuts_require_two_distinct_arms_straddling_the_same_contact() {
        let sample = |i, x| Candidate {
            trunk: [1, 0],
            arm: [i, 0],
            junction: (0., 0.),
            residual: 0.,
            contact: 0.5,
            parameters: [x, 0.2],
            point: (x, 0.),
        };
        let left = sample(2, 0.4);
        let right = sample(3, 0.6);
        let extra = sample(4, 0.7);
        for (group, count) in [
            (vec![left], 0),
            (vec![left, right], 2),
            (vec![left, right, extra], 0),
            (vec![right, extra], 0),
        ] {
            assert_eq!(
                group.iter().filter(|c| c.paired(&group, 1e-8)).count(),
                count
            );
        }
    }

    #[test]
    fn bracket_rejects_touch_overlap_and_fold() {
        let curve = |xy: [[f64; 2]; 3]| {
            curve_from_controls(&xy.map(|[x, y]| [x, y, 1.]), [0., 0.], [0., 1.]).unwrap()
        };
        let base = curve([[0., 0.], [0.5, 0.], [1., 0.]]);
        for other in [
            [[0., 0.], [0.5, 0.], [1., 0.]],
            [[0., 0.], [0.5, 1e-8], [1., 1e-8]],
            [[0., 1e-8], [0.5, -1e-8], [1., 1e-8]],
            [[0., -1e-8], [1.1, 0.], [1., 1e-8]],
        ] {
            assert!(crossing(&base, &curve(other)).is_none());
        }
        for scale in [1e-6, 1., 1e6] {
            let a = curve([[0., 0.], [0.5 * scale, 0.], [scale, 0.]]);
            let b = curve([
                [scale, scale * 1e-8],
                [0.5 * scale, 0.],
                [0., -scale * 1e-8],
            ]);
            for hit in [crossing(&a, &b), crossing(&b, &a)] {
                assert!(hit.unwrap().iter().all(|t| (t - 0.5).abs() < 1e-12));
            }
        }
    }
}
