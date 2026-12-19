//! Evaluate a small circular segment relative to its chord. Its centre can
//! be many orders of magnitude farther away than the feature being measured.

use crate::transform::ProjectedArc;
use kurbo::common::solve_quadratic;

/// Threshold below which chord-frame rational evaluation replaces center-based
/// trigonometry to prevent catastrophic cancellation (`|sweep| < 1e-3`).
/// Only switches numerical coordinates, never whether an arc exists.
#[inline]
pub fn use_chord(sweep: f64) -> bool {
    sweep != 0.0 && sweep.abs() < 1e-3
}

/// Signed circular-segment area `0.5 * det * (sweep - sin(sweep))` with a
/// cancellation-free Taylor expansion for shallow sweeps.
#[inline]
pub fn segment_area(det: f64, sweep: f64) -> f64 {
    if use_chord(sweep) {
        det * sweep * sweep * sweep / 12.0 * (1.0 - sweep * sweep / 20.0)
    } else {
        0.5 * det * (sweep - sweep.sin())
    }
}

/// Exact tight XY bounding box of `arc` with explicit endpoints `ends`, using
/// [`ChordArc`] when `use_chord(arc.sweep)` holds.
#[inline]
pub fn bounds(arc: ProjectedArc, ends: [[f64; 2]; 2]) -> Option<[f64; 4]> {
    if use_chord(arc.sweep) {
        Some(ChordArc::new(arc, ends).bbox(ends))
    } else {
        arc.bbox().map(Into::into)
    }
}

/// Rational chord-frame parameterization of a shallow projected conic segment.
#[derive(Clone, Copy, Debug)]
pub struct ChordArc {
    arc: ProjectedArc,
    midpoint: [f64; 2],
    tangent: [f64; 2],
    sag: [f64; 2],
    b: f64,
}

impl ChordArc {
    /// Construct a chord-frame evaluator for `arc` anchored at exact world endpoints `[p, q]`.
    pub fn new(arc: ProjectedArc, [p, q]: [[f64; 2]; 2]) -> Self {
        let b = (arc.sweep / 4.0).tan();
        let (s, c) = (arc.start + arc.sweep / 2.0).sin_cos();
        let k = 2.0 * (arc.sweep / 4.0).sin().powi(2);
        Self {
            arc,
            b,
            midpoint: std::array::from_fn(|i| p[i].midpoint(q[i])),
            tangent: std::array::from_fn(|i| (q[i] - p[i]) * (0.5 * (1.0 + b * b))),
            sag: [
                k * (c * arc.u.0 + s * arc.v.0),
                k * (c * arc.u.1 + s * arc.v.1),
            ],
        }
    }

    // t = tan((angle - mid_angle)/2) / b. This rational form survives
    // affine placement, including a shear or negative determinant.
    #[inline]
    fn point(self, t: f64) -> [f64; 2] {
        std::array::from_fn(|i| {
            self.midpoint[i]
                + (t * self.tangent[i] + (1.0 - t * t) * self.sag[i])
                    / (1.0 + (self.b * t).powi(2))
        })
    }

    /// Evaluate the arc at normalized parameter `fraction` in `[0.0, 1.0]`.
    #[inline]
    pub fn sample(self, fraction: f64) -> [f64; 2] {
        self.point(((fraction - 0.5) * self.arc.sweep / 2.0).tan() / self.b)
    }

    /// Exact tight XY bounding box `[xmin, ymin, xmax, ymax]` including interior extrema.
    pub fn bbox(self, [p, q]: [[f64; 2]; 2]) -> [f64; 4] {
        let mut bb = [
            p[0].min(q[0]),
            p[1].min(q[1]),
            p[0].max(q[0]),
            p[1].max(q[1]),
        ];
        for i in 0..2 {
            let b2 = self.b * self.b;
            for t in solve_quadratic(
                self.tangent[i],
                -2.0 * (1.0 + b2) * self.sag[i],
                -b2 * self.tangent[i],
            ) {
                if t.abs() < 1.0 {
                    let v = self.point(t)[i];
                    bb[i] = bb[i].min(v);
                    bb[i + 2] = bb[i + 2].max(v);
                }
            }
        }
        bb
    }

    /// Return `(start_angle, sweep)` sub-intervals of this shallow arc lying inside `bb`.
    pub fn intervals_in_rect(self, bb: [f64; 4]) -> Vec<(f64, f64)> {
        let mut cuts = vec![-1.0, 1.0];
        for i in 0..2 {
            for edge in [bb[i], bb[i + 2]] {
                let d = self.midpoint[i] - edge;
                cuts.extend(
                    solve_quadratic(
                        d + self.sag[i],
                        self.tangent[i],
                        d * self.b * self.b - self.sag[i],
                    )
                    .into_iter()
                    .filter(|t| t.abs() < 1.0),
                );
            }
        }
        cuts.sort_unstable_by(f64::total_cmp);
        cuts.dedup();
        cuts.windows(2)
            .filter_map(|pair| {
                let [x, y] = self.point(pair[0].midpoint(pair[1]));
                if x < bb[0] || y < bb[1] || x > bb[2] || y > bb[3] {
                    return None;
                }
                let lo = 2.0 * (self.b * pair[0]).atan();
                let hi = 2.0 * (self.b * pair[1]).atan();
                Some((self.arc.start + self.arc.sweep / 2.0 + lo, hi - lo))
            })
            .collect()
    }

    /// Integrate length inside `bb` using a caller-supplied arc-length evaluator `measure(start, sweep)`.
    pub fn length_in_rect_with(
        self,
        bb: [f64; 4],
        mut measure: impl FnMut(f64, f64) -> f64,
    ) -> f64 {
        self.intervals_in_rect(bb)
            .into_iter()
            .map(|(start, sweep)| measure(start, sweep))
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::curves::bulge_arc;

    #[test]
    fn chord_arc_preserves_sub_nanometer_sagitta_at_1e_8_bulge() {
        let p0 = [1_000_000.0, 2_000_000.0];
        let p1 = [1_000_200.0, 2_000_000.0];
        let bulge = 1e-8;
        let arc = bulge_arc(p0, p1, bulge).expect("valid shallow bulge");
        assert!(use_chord(arc.sweep_angle));
        let projected = ProjectedArc {
            center: (arc.center.x, arc.center.y),
            u: (arc.radii.x, 0.0),
            v: (0.0, arc.radii.x),
            start: arc.start_angle,
            sweep: arc.sweep_angle,
        };
        let chord = ChordArc::new(projected, [p0, p1]);
        let mid = chord.sample(0.5);
        let expected_sagitta = bulge * 200.0 * 0.5; // 1e-6
        assert!((mid[0] - 1_000_100.0).abs() < 1e-9, "mid={mid:?}");
        assert!(
            ((mid[1] - 2_000_000.0) - (-expected_sagitta)).abs() < 1e-11,
            "mid={mid:?}, expected sagitta=-{expected_sagitta}"
        );
        let bb = chord.bbox([p0, p1]);
        assert!((bb[1] - (2_000_000.0 - expected_sagitta)).abs() < 1e-11);
    }

    #[test]
    fn segment_area_matches_exact_across_threshold() {
        let sweep = 9.999e-4;
        let taylor = segment_area(100.0, sweep);
        let exact = 0.5 * 100.0 * (sweep - sweep.sin());
        assert!((taylor - exact).abs() < 1e-12);
    }
}
