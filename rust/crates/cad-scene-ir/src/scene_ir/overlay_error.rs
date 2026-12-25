//! Precision of the same-depth Boolean groups that contribute to net area.
//! The grid step is a length. Neither it nor the pre-grid sampling estimate
//! covers intersection rounding, nesting changes or placement loss.
use i_overlay::i_float::adapter::FloatPointAdapter;
use serde::Serialize;

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct OverlayError {
    #[serde(skip)]
    pub(super) unresolved_containment: bool,
    pub(super) union_calls: usize,
    max_grid_step: f64,
    curved_groups: usize,
    covered_groups: usize,
    sampling_area_bound_before_quantization: Option<f64>,
    first_unavailable_reason: Option<&'static str>,
}

impl OverlayError {
    /// How far curve sampling can move the united areas, zero when nothing was sampled.
    pub(super) fn sampling_area(&self) -> f64 {
        self.sampling_area_bound_before_quantization.unwrap_or_default()
    }

    pub(super) fn grid(&mut self, step: f64) {
        self.union_calls += 1;
        self.max_grid_step = self.max_grid_step.max(step);
    }

    pub(super) fn local_grid(&mut self, [x, y, xx, yy]: [f64; 4]) {
        // solve_components translates these exact extrema before reinitializing
        // the solver. Reuse that box without scanning all vertices again.
        let corners = [[0., 0.], [xx - x, yy - y]];
        self.grid(FloatPointAdapter::<_, i64>::with_iter_conservative(corners.iter()).inv_scale());
    }

    pub(super) fn sample(&mut self, bound: Result<f64, &'static str>) {
        self.curved_groups += 1;
        match bound {
            Ok(value) => {
                self.covered_groups += 1;
                self.add_bound(value);
            }
            Err(reason) => {
                self.first_unavailable_reason.get_or_insert(reason);
                self.sampling_area_bound_before_quantization = None;
            }
        }
    }

    fn add_bound(&mut self, value: f64) {
        if self.first_unavailable_reason.is_some() {
            return;
        }
        let sum = self.sampling_area_bound_before_quantization.unwrap_or(0.) + value;
        if !sum.is_finite() {
            self.first_unavailable_reason = Some("nonfinite_sampling_bound");
        }
        self.sampling_area_bound_before_quantization = sum.is_finite().then_some(sum);
    }

    pub(super) fn merge(&mut self, other: Self, length_scale: f64) {
        self.unresolved_containment |= other.unresolved_containment;
        if other.union_calls == 0 {
            return;
        }
        self.union_calls += other.union_calls;
        self.max_grid_step = self.max_grid_step.max(other.max_grid_step * length_scale);
        self.curved_groups += other.curved_groups;
        self.covered_groups += other.covered_groups;
        if let Some(reason) = other.first_unavailable_reason {
            self.first_unavailable_reason.get_or_insert(reason);
            self.sampling_area_bound_before_quantization = None;
        } else if let Some(bound) = other.sampling_area_bound_before_quantization {
            self.add_bound(bound * length_scale * length_scale);
        }
    }
}

pub(super) fn batch_union(
    pending: &[Vec<[f64; 2]>],
    stats: &mut OverlayError,
) -> Vec<Vec<Vec<[f64; 2]>>> {
    use i_overlay::core::overlay::ShapeType;
    use super::{FillRule, FloatOverlay, OverlayRule};
    let adapter = FloatPointAdapter::<_, i64>::with_iter_conservative(pending.iter().flatten());
    stats.grid(adapter.inv_scale());
    // As in FloatOverlay::from_subj, the adapter covers this exact input.
    FloatOverlay::with_adapter(adapter, pending.iter().map(Vec::len).sum())
        .unsafe_add_source(pending, ShapeType::Subject)
        .overlay(OverlayRule::Subject, FillRule::NonZero)
}
