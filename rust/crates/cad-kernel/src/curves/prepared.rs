//! Request-local spline preparation. Never translate a previously flattened
//! path: extrema, near-tangent intersections and projection parameters can change.
use super::*;
use std::collections::HashMap;

enum Plan {
    Knots(Vec<f64>),
    Fit {
        basis: SplineBasis,
        boundary: [FitBoundary; 2],
        spans: Vec<([Vector3; 4], [f64; 2])>,
    },
}

/// Complete bit keys work for temporary exploded entities and repeated XREF
/// handles. Knot fractions don't depend on the poles or rational weights.
#[derive(Default)]
pub struct SplinePlans {
    plans: HashMap<Vec<u64>, Plan>,
    remaining: usize,
    hits: usize,
}

impl SplinePlans {
    pub fn new(bytes: usize) -> Self {
        Self {
            remaining: bytes,
            ..Default::default()
        }
    }

    pub fn hits(&self) -> usize {
        self.hits
    }
    pub fn entries(&self) -> usize {
        self.plans.len()
    }

    pub fn placed(
        &mut self,
        sp: &Spline,
        world: crate::transform::Mat4,
    ) -> CurveResult<(SplineTrace, SplineControls)> {
        trace_placement(sp, world, |map, trace| self.evaluate(sp, map, trace))
    }

    pub fn trace(
        &mut self,
        sp: &Spline,
        map: impl Fn(Vector3) -> Vector3,
    ) -> CurveResult<SplineTrace> {
        self.evaluate(sp, &map, SplineTrace::default())
    }

    /// Same world-space vertices as trace(), without computing unused arclength
    /// or reverse-projecting every display vertex onto its source curve.
    /// `spans` keeps what [`SplinePart::cubics`] needs.
    pub fn display_parts(
        &mut self,
        sp: &Spline,
        spans: bool,
        map: impl Fn(Vector3) -> Vector3,
    ) -> CurveResult<Vec<SplinePart>> {
        let sink = SplineTrace {
            display_only: true,
            display_spans: spans,
            ..Default::default()
        };
        Ok(self.evaluate(sp, &map, sink)?.parts)
    }

    fn evaluate(
        &mut self,
        sp: &Spline,
        map: &dyn Fn(Vector3) -> Vector3,
        mut trace: SplineTrace,
    ) -> CurveResult<SplineTrace> {
        // Keep large or exceptional definitions on the original streaming path.
        const MAX_INPUT: usize = 2048;
        if (self.remaining == 0 && self.plans.is_empty())
            || sp
                .control_points
                .len()
                .max(sp.fit_points.len())
                .max(sp.knots.len())
                .max(sp.weights.len())
                > MAX_INPUT
        {
            return trace_spline_into(sp, map, trace);
        }
        if !sp.control_points.is_empty() {
            let clamped = sp
                .weights
                .iter()
                .all(|&w| w == 1.)
                .then(|| sp.periodic_to_clamped_cubic())
                .flatten();
            let (degree, knots, points, weights) = match &clamped {
                Some((points, knots)) => {
                    trace.basis = SplineBasis::PeriodicKnots;
                    (3, knots, points, &[][..])
                }
                None => (
                    sp.degree,
                    &sp.knots,
                    &sp.control_points,
                    sp.weights.as_slice(),
                ),
            };
            let d = validate_knots(degree, knots, points, weights)?;
            let mut key = Vec::with_capacity(1 + knots.len());
            key.push(d as u64);
            key.extend(knots.iter().map(|v| v.to_bits()));
            let fractions = if let Some(Plan::Knots(values)) = self.plans.get(&key) {
                self.hits += 1;
                Some(values.as_slice())
            } else {
                let spans = (d..points.len())
                    .filter(|&i| knots[i] != knots[i + 1])
                    .count();
                let count = spans * (d + 1).pow(2) * d / 2;
                let charge = 256 + (count + key.capacity()) * 8;
                if charge > self.remaining {
                    None
                } else {
                    let mut values = Vec::with_capacity(count);
                    for i in d..points.len() {
                        if knots[i] == knots[i + 1] {
                            continue;
                        }
                        for j in 0..=d {
                            for r in 1..=d {
                                let u = if r <= d - j { knots[i] } else { knots[i + 1] };
                                for k in (r..=d).rev() {
                                    values.push(knot_fraction(knots, d, i, r, k, u));
                                }
                            }
                        }
                    }
                    self.remaining -= charge;
                    let Plan::Knots(values) = self.plans.entry(key).or_insert(Plan::Knots(values))
                    else {
                        unreachable!()
                    };
                    Some(values.as_slice())
                }
            };
            return trace_knot_spans(degree, knots, points, weights, map, trace, fractions);
        }

        let closed = sp.flags.closed || sp.flags.periodic;
        let mut key = Vec::with_capacity(9 + 3 * sp.fit_points.len());
        key.extend([0, closed as u64, sp.knot_parameterization as u64]);
        for p in [sp.begin_tangent, sp.end_tangent]
            .iter()
            .chain(&sp.fit_points)
        {
            key.extend([p.x.to_bits(), p.y.to_bits(), p.z.to_bits()]);
        }
        let plan = if let Some(plan) = self.plans.get(&key) {
            self.hits += 1;
            plan
        } else {
            let start = nonzero_tangent(sp.begin_tangent);
            let end = nonzero_tangent(sp.end_tangent);
            let (pts, periodic) = fit_points(&sp.fit_points, closed, start, end)?;
            let charge =
                256 + key.capacity() * 8 + (pts.len() - 1) * size_of::<([Vector3; 4], [f64; 2])>();
            if pts.len() == 2 || charge > self.remaining {
                return trace_spline_into(sp, map, trace);
            }
            let mut spans = Vec::with_capacity(pts.len() - 1);
            let mut basis = SplineBasis::default();
            let boundary = fit_cubics(
                &pts,
                periodic,
                start,
                end,
                sp.knot_parameterization,
                |_, controls, domain, b| {
                    basis = b;
                    spans.push((controls, domain));
                    Ok(())
                },
            )?;
            self.remaining -= charge;
            self.plans.entry(key).or_insert(Plan::Fit {
                basis,
                boundary,
                spans,
            })
        };
        let Plan::Fit {
            basis,
            boundary,
            spans,
        } = plan
        else {
            unreachable!()
        };
        trace.basis = *basis;
        for (i, &(controls, domain)) in spans.iter().enumerate() {
            trace.bezier(
                &mut controls.map(|p| Weighted(map(p), 1.)),
                false,
                i,
                domain,
            )?;
        }
        if let Some(part) = trace.parts.first_mut() {
            part.parameters.fit_boundary = Some(*boundary);
        }
        Ok(trace)
    }
}

#[test]
fn repeated_placements_preserve_world_samples_controls_and_parameters() {
    use crate::transform::Mat4;
    let points = vec![
        Vector3::ZERO,
        Vector3::new(2., 1., 0.),
        Vector3::new(4., -1., 0.),
        Vector3::new(6., 3., 0.),
    ];
    let mut fit = Spline::from_fit_points(points.clone());
    fit.flags.closed = true;
    let mut knot = Spline::from_control_points(2, points);
    knot.weights = vec![1., 0.75, 1., 1.];
    let mut plans = SplinePlans::new(1 << 20);
    for sp in [&fit, &knot] {
        for world in [
            Mat4::IDENTITY,
            Mat4::translation(18., -37., 4.).mul(&Mat4::rotation_z(1.23)),
            Mat4::translation(1e10, 10., 2.).mul(&Mat4::scale(-2., 0.5, 3.)),
        ] {
            let reference = trace_placed_spline(sp, world).unwrap();
            let cached = plans.placed(sp, world).unwrap();
            assert_eq!(format!("{reference:?}"), format!("{cached:?}"));
            let expected = trace_spline(sp, |p| world.transform_point(p)).unwrap();
            let actual = plans.trace(sp, |p| world.transform_point(p)).unwrap();
            assert_eq!(format!("{expected:?}"), format!("{actual:?}"));
            for spans in [false, true] {
                let shown = plans
                    .display_parts(sp, spans, |p| world.transform_point(p))
                    .unwrap();
                assert!(shown.iter().map(|p| &p.points).eq(expected.parts.iter().map(|p| &p.points)));
            }
        }
    }
    assert_eq!(plans.entries(), 2);
    assert!(plans.hits() >= 10);
    fit.fit_points[1].x += 0.001;
    let cached = plans.placed(&fit, Mat4::IDENTITY).unwrap();
    assert_eq!(plans.entries(), 3);
    assert_eq!(
        cached.1,
        trace_placed_spline(&fit, Mat4::IDENTITY).unwrap().1
    );
    knot.weights[0] = -1.;
    assert_eq!(
        plans.placed(&knot, Mat4::IDENTITY).unwrap_err(),
        "spline_invalid_weights"
    );
    let mut tiny = SplinePlans::new(1);
    assert_eq!(tiny.placed(&fit, Mat4::IDENTITY).unwrap().1, cached.1);
    assert_eq!(tiny.entries(), 0);
}

#[test]
fn display_parts_give_the_spans_of_a_polynomial_spline() {
    let points = vec![
        Vector3::ZERO,
        Vector3::new(2., 1., 0.),
        Vector3::new(4., -1., 0.),
        Vector3::new(6., 3., 0.),
        Vector3::new(9., 0., 0.),
    ];
    let mut plans = SplinePlans::new(1 << 20);
    let mut cubics = |sp: &Spline, spans| plans.display_parts(sp, spans, |p| p).unwrap()[0].cubics();

    let fit = Spline::from_fit_points(points.clone());
    let curve = cubics(&fit, true).unwrap();
    assert_eq!(curve.len(), 4);
    for (part, ends) in curve.iter().zip(points.windows(2)) {
        assert_eq!([part.p0, part.p3], [xy(ends[0]), xy(ends[1])]);
    }
    assert_eq!(cubics(&fit, false).unwrap().len(), 0);

    // A parabola as a cubic is the same curve.
    let knot = Spline::from_control_points(2, points.clone());
    let trace = trace_spline(&knot, |p| p).unwrap();
    let length: f64 = cubics(&knot, true).unwrap().iter().map(|c| c.arclen(1e-9)).sum();
    assert!((length - trace.parts[0].length_xy).abs() < 1e-7);

    let mut rational = knot.clone();
    rational.weights = vec![1., 0.75, 1., 1., 1.];
    assert!(cubics(&rational, true).is_none());
    assert!(cubics(&Spline::from_control_points(1, points), true).is_none());
}
