//! Evaluate a small circular segment relative to its chord. Its centre can
//! be many orders of magnitude farther away than the feature being measured.
use super::ArcMetric;
use crate::transform::ProjectedArc;
use kurbo::common::solve_quadratic;

// Only switches numerical coordinates, never whether an arc exists.
pub(crate) fn use_chord(sweep: f64) -> bool {
    sweep != 0. && sweep.abs() < super::tol::MIN_SHALLOW_SWEEP_RAD
}

pub(super) fn segment_area(det: f64, sweep: f64) -> f64 {
    if use_chord(sweep) {
        det * sweep * sweep * sweep / 12. * (1. - sweep * sweep / 20.)
    } else {
        0.5 * det * (sweep - sweep.sin())
    }
}

pub(crate) fn bounds(arc: ProjectedArc, ends: [[f64; 2]; 2]) -> Option<[f64; 4]> {
    if use_chord(arc.sweep) {
        Some(ChordArc::new(arc, ends).bbox(ends))
    } else {
        arc.bbox().map(Into::into)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ChordArc {
    arc: ProjectedArc,
    midpoint: [f64; 2],
    tangent: [f64; 2],
    sag: [f64; 2],
    b: f64,
}

impl ChordArc {
    pub(crate) fn new(arc: ProjectedArc, [p, q]: [[f64; 2]; 2]) -> Self {
        let b = (arc.sweep / 4.).tan();
        let (s, c) = (arc.start + arc.sweep / 2.).sin_cos();
        let k = 2. * (arc.sweep / 4.).sin().powi(2);
        Self {
            arc,
            b,
            midpoint: std::array::from_fn(|i| p[i].midpoint(q[i])),
            tangent: std::array::from_fn(|i| (q[i] - p[i]) * (0.5 * (1. + b * b))),
            sag: [
                k * (c * arc.u.0 + s * arc.v.0),
                k * (c * arc.u.1 + s * arc.v.1),
            ],
        }
    }

    // t = tan((angle - mid_angle)/2) / b. This rational form survives
    // affine placement, including a shear or negative determinant.
    fn point(self, t: f64) -> [f64; 2] {
        std::array::from_fn(|i| {
            self.midpoint[i]
                + (t * self.tangent[i] + (1. - t * t) * self.sag[i]) / (1. + (self.b * t).powi(2))
        })
    }

    pub(super) fn sample(self, fraction: f64) -> [f64; 2] {
        self.point(((fraction - 0.5) * self.arc.sweep / 2.).tan() / self.b)
    }

    pub(crate) fn bbox(self, [p, q]: [[f64; 2]; 2]) -> [f64; 4] {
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
                -2. * (1. + b2) * self.sag[i],
                -b2 * self.tangent[i],
            ) {
                if t.abs() < 1. {
                    let v = self.point(t)[i];
                    bb[i] = bb[i].min(v);
                    bb[i + 2] = bb[i + 2].max(v);
                }
            }
        }
        bb
    }

    pub(super) fn length_in_rect(self, bb: [f64; 4]) -> f64 {
        let mut cuts = vec![-1., 1.];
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
                    .filter(|t| t.abs() < 1.),
                );
            }
        }
        cuts.sort_unstable_by(f64::total_cmp);
        cuts.dedup();
        let metric = ArcMetric::xy(self.arc.u, self.arc.v);
        cuts.windows(2)
            .filter_map(|pair| {
                let [x, y] = self.point(pair[0].midpoint(pair[1]));
                if x < bb[0] || y < bb[1] || x > bb[2] || y > bb[3] {
                    return None;
                }
                let lo = 2. * (self.b * pair[0]).atan();
                let hi = 2. * (self.b * pair[1]).atan();
                Some(metric.length(self.arc.start + self.arc.sweep / 2. + lo, hi - lo))
            })
            .sum()
    }
}
