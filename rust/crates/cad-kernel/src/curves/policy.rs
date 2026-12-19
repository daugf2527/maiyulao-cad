//! Explicit arc-subdivision policies preserving distinct downstream accuracy contracts.

use std::f64::consts::{PI, TAU};

/// Explicit tessellation step-count contract for circular/elliptic arcs and bulge segments.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ArcStepPolicy {
    /// Deterministic scene sampling (`PI / 32`, floating-point `ceil()` stability guard, `[4, 128]`).
    SceneDeterministic,
    /// Pixel-density adaptive sampling:
    /// `((radius * sweep_abs * px_scale / px_per_seg).ceil() as usize).clamp(min, max)`.
    PixelAdaptive {
        px_scale: f64,
        px_per_seg: f64,
        min: usize,
        max: usize,
    },
    /// Maximum angle per segment: `((sweep_abs / rad).ceil() as usize).clamp(min, max)`.
    MaxAngle {
        rad: f64,
        min: usize,
        max: usize,
    },
    /// Proportional subdivisions per full circle:
    /// `((sweep_abs / TAU) * per_turn as f64).ceil().max(min as f64) as usize`.
    FullCircleDivisions { per_turn: usize, min: usize },
    /// Combined max-angle & minimum-chord cap (keeps short chords above snapping tolerance).
    AngleAndMinChord {
        max_rad: f64,
        min_chord: f64,
        scale: f64,
        min: usize,
        max: usize,
    },
    /// Exact fixed segment count (`n.max(1)`).
    Fixed(usize),
}

impl ArcStepPolicy {
    /// Standard display polyline bulge step contract (`PI / 18`, `[4, 32]`).
    pub const DISPLAY: Self = Self::MaxAngle {
        rad: PI / 18.0,
        min: 4,
        max: 32,
    };

    /// Standard viewport clip bulge step contract (`PI / 18`, `[4, 36]`).
    pub const VIEWPORT: Self = Self::MaxAngle {
        rad: PI / 18.0,
        min: 4,
        max: 36,
    };

    /// Compute the deterministic segment count (`>= 1`) for an arc with angular magnitude
    /// `sweep_abs` (radians) and characteristic radius `radius`.
    #[inline]
    pub fn steps(&self, sweep_abs: f64, radius: f64) -> usize {
        match *self {
            Self::SceneDeterministic => {
                const DTHETA: f64 = PI / 32.0;
                if !sweep_abs.is_finite() || sweep_abs <= 0.0 {
                    return 4;
                }
                // Angle conversion and subtracting two endpoints near a full turn can put
                // identical arcs on opposite sides of ceil(). Stabilize only the count.
                let steps = sweep_abs / DTHETA;
                let nearest = steps.round();
                let roundoff = 8.0 * f64::EPSILON * (TAU / DTHETA);
                let count = if (steps - nearest).abs() <= roundoff {
                    nearest
                } else {
                    steps.ceil()
                };
                (count as usize).clamp(4, 128)
            }
            Self::PixelAdaptive {
                px_scale,
                px_per_seg,
                min,
                max,
            } => {
                let lo = min.max(1);
                let hi = max.max(lo);
                if !sweep_abs.is_finite()
                    || sweep_abs <= 0.0
                    || !radius.is_finite()
                    || radius < 0.0
                    || !px_scale.is_finite()
                    || px_scale <= 0.0
                    || !px_per_seg.is_finite()
                    || px_per_seg <= 0.0
                {
                    return lo;
                }
                let raw = (radius * sweep_abs * px_scale / px_per_seg).ceil();
                if raw.is_nan() || raw <= 0.0 {
                    lo
                } else if raw.is_infinite() {
                    hi
                } else {
                    (raw as usize).clamp(lo, hi)
                }
            }
            Self::MaxAngle { rad, min, max } => {
                let lo = min.max(1);
                let hi = max.max(lo);
                if !sweep_abs.is_finite() || sweep_abs <= 0.0 || !rad.is_finite() || rad <= 0.0 {
                    return lo;
                }
                let raw = (sweep_abs / rad).ceil();
                if raw.is_nan() || raw <= 0.0 {
                    lo
                } else if raw.is_infinite() {
                    hi
                } else {
                    (raw as usize).clamp(lo, hi)
                }
            }
            Self::FullCircleDivisions { per_turn, min } => {
                let lo = min.max(1);
                if !sweep_abs.is_finite() || sweep_abs <= 0.0 || per_turn == 0 {
                    return lo;
                }
                let raw = ((sweep_abs / TAU) * (per_turn as f64)).ceil();
                if !raw.is_finite() || raw <= 0.0 {
                    lo
                } else {
                    (raw as usize).max(lo)
                }
            }
            Self::AngleAndMinChord {
                max_rad,
                min_chord,
                scale,
                min,
                max,
            } => {
                let lo = min.max(1);
                let hi = max.max(lo);
                if !sweep_abs.is_finite()
                    || sweep_abs <= 0.0
                    || !max_rad.is_finite()
                    || max_rad <= 0.0
                {
                    return lo;
                }
                let by_angle = Self::MaxAngle {
                    rad: max_rad,
                    min: lo,
                    max: hi,
                }
                .steps(sweep_abs, radius);
                if radius.is_finite()
                    && radius >= 0.0
                    && scale.is_finite()
                    && scale > 0.0
                    && min_chord.is_finite()
                    && min_chord > 0.0
                {
                    let chord_cap_raw =
                        (radius * sweep_abs * scale / min_chord).floor().max(lo as f64);
                    let chord_cap = if chord_cap_raw.is_finite() {
                        (chord_cap_raw as usize).max(lo)
                    } else {
                        hi
                    };
                    by_angle.min(chord_cap).max(lo)
                } else {
                    by_angle
                }
            }
            Self::Fixed(n) => n.max(1),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scene_deterministic_stabilizes_ceil_near_tau() {
        assert_eq!(ArcStepPolicy::SceneDeterministic.steps(TAU, 10.0), 64);
        assert_eq!(
            ArcStepPolicy::SceneDeterministic.steps(TAU + 4.0 * f64::EPSILON * TAU, 10.0),
            64
        );
        assert_eq!(ArcStepPolicy::SceneDeterministic.steps(1e-9, 10.0), 4);
        assert_eq!(ArcStepPolicy::SceneDeterministic.steps(f64::NAN, 10.0), 4);
    }

    #[test]
    fn all_policies_match_expected_contracts() {
        assert_eq!(
            ArcStepPolicy::PixelAdaptive {
                px_scale: 1.0,
                px_per_seg: 3.0,
                min: 4,
                max: 48,
            }
            .steps(PI, 10.0),
            11
        );
        assert_eq!(ArcStepPolicy::DISPLAY.steps(TAU, 1.0), 32);
        assert_eq!(ArcStepPolicy::VIEWPORT.steps(TAU, 1.0), 36);
        assert_eq!(
            ArcStepPolicy::FullCircleDivisions {
                per_turn: 32,
                min: 2,
            }
            .steps(PI, 100.0),
            16
        );
        assert_eq!(
            ArcStepPolicy::FullCircleDivisions {
                per_turn: 64,
                min: 2,
            }
            .steps(4e-8, 5e9),
            2
        );
        assert_eq!(
            ArcStepPolicy::AngleAndMinChord {
                max_rad: 0.02,
                min_chord: 50.0,
                scale: 1.0,
                min: 1,
                max: 320,
            }
            .steps(PI, 100.0),
            6
        );
        assert_eq!(ArcStepPolicy::Fixed(0).steps(PI, 10.0), 1);
        assert_eq!(ArcStepPolicy::Fixed(128).steps(PI, 10.0), 128);
    }
}
