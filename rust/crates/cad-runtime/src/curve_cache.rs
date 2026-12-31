//! One optional cache per scene/render build, released before publication.
use crate::memory_budget;
use cad_kernel::{curves::SplinePlans, transform::ProjectedArc};
use std::collections::HashMap;

type ArcMetrics = (f64, f64, Vec<(f64, f64)>);

#[derive(Default)]
pub struct CurveCache {
    plans: Option<SplinePlans>,
    reservation: Option<memory_budget::Reservation<'static>>,
    attempted: bool,
    angles: HashMap<(u64, u64, usize), Vec<(f64, f64)>>,
    remaining: usize,
    arc_hits: usize,
    metrics: HashMap<([u64; 6], usize), ArcMetrics>,
    metric_hits: usize,
}

impl CurveCache {
    fn prepare(&mut self) {
        if self.attempted {
            return;
        }
        self.attempted = true;
        const BYTES: usize = 2 << 20;
        if let Some(room) = memory_budget::try_scratch(BYTES) {
            self.reservation = Some(room);
            self.remaining = BYTES / 2;
            self.plans = Some(SplinePlans::new(BYTES / 2));
        }
    }

    pub fn splines(&mut self) -> &mut SplinePlans {
        self.prepare();
        self.plans.get_or_insert_with(SplinePlans::default)
    }

    /// Translation changes the world vertices but never the integral or the
    /// per-chord correction. Keep exact axes, handedness and traversal in the key.
    pub fn metrics(
        &mut self,
        arc: ProjectedArc,
        steps: usize,
        compute: impl FnOnce() -> ArcMetrics,
    ) -> ArcMetrics {
        self.prepare();
        let key = (
            [arc.u.0, arc.u.1, arc.v.0, arc.v.1, arc.start, arc.sweep].map(f64::to_bits),
            steps,
        );
        if let Some(hit) = self.metrics.get(&key) {
            self.metric_hits += 1;
            return hit.clone();
        }
        let result = compute();
        let bytes = result.2.len().saturating_mul(16).saturating_add(320);
        if bytes <= self.remaining {
            self.remaining -= bytes;
            self.metrics.insert(key, result.clone());
        }
        result
    }

    pub fn samples(&mut self, arc: ProjectedArc, steps: usize, end: bool) -> Vec<[f64; 2]> {
        self.prepare();
        let n = steps.max(1);
        let key = (arc.start.to_bits(), arc.sweep.to_bits(), n);
        let angles = if let Some(angles) = self.angles.get(&key) {
            self.arc_hits += 1;
            angles
        } else {
            let charge = n.saturating_mul(16).saturating_add(256);
            if charge > self.remaining {
                return arc.samples(steps, end).map(Into::into).collect();
            }
            self.remaining -= charge;
            self.angles.entry(key).or_insert_with(|| {
                (0..=n)
                    .map(|i| (arc.start + arc.sweep * i as f64 / n as f64).sin_cos())
                    .collect()
            })
        };
        // Keep ProjectedArc::point's exact order of additions.
        angles[..n + usize::from(end)]
            .iter()
            .map(|&(s, c)| {
                [
                    arc.center.0 + arc.u.0 * c + arc.v.0 * s,
                    arc.center.1 + arc.u.1 * c + arc.v.1 * s,
                ]
            })
            .collect()
    }
}

impl Drop for CurveCache {
    fn drop(&mut self) {
        if let Some(plans) = &self.plans {
            crate::cad_trace!("curves.reuse", "spline_plans"=>plans.entries(),
                "spline_hits"=>plans.hits(), "angle_plans"=>self.angles.len(), "angle_hits"=>self.arc_hits,
                "metric_plans"=>self.metrics.len(), "metric_hits"=>self.metric_hits);
        }
    }
}

#[test]
fn sampled_axes_and_endpoints_match_without_room() {
    let mut cache = CurveCache::default();
    let mut denied = CurveCache::default();
    memory_budget::with_test_limit(0, || denied.prepare());
    assert!(denied.reservation.is_none());
    for dx in [0., -1e10, 7.] {
        let arc = ProjectedArc {
            center: (dx, 123.),
            u: (dx.signum() * 2., -3.),
            v: (5., 1.),
            start: 0.232,
            sweep: -3.1,
        };
        for end in [false, true] {
            let expected: Vec<[f64; 2]> = arc.samples(65, end).map(Into::into).collect();
            assert_eq!(cache.samples(arc, 65, end), expected);
            assert_eq!(denied.samples(arc, 65, end), expected);
        }
    }
    assert_eq!(cache.arc_hits, 5);
    assert_eq!(denied.arc_hits, 0);
}

#[test]
fn metric_keys_ignore_only_translation() {
    let mut cache = CurveCache::default();
    let mut arc = ProjectedArc {
        center: (0., 0.),
        u: (5., 1.),
        v: (2., 3.),
        start: 0.,
        sweep: 1.,
    };
    let first = cache.metrics(arc, 8, || (3., 2., vec![(0., 3.)]));
    arc.center = (1e9, -1e9);
    assert_eq!(
        first,
        cache.metrics(arc, 8, || panic!("translation recomputed"))
    );
    arc.v.1 = -3.;
    assert_eq!(cache.metrics(arc, 8, || (5., 0., vec![])).0, 5.);
    assert_eq!(cache.metrics(arc, 9, || (6., 0., vec![])).0, 6.);
    arc.sweep = -1.;
    assert_eq!(cache.metrics(arc, 9, || (7., 0., vec![])).0, 7.);
}
