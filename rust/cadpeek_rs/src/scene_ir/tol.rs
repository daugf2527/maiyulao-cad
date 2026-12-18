//! Centralized scale-adaptive geometry tolerances & named numerical stability constants
//! for `scene_ir` (#75).
//!
//! Triage policy:
//! 1. **Geometry comparisons** (point-in-polygon, ring closure, bbox component expansion,
//!    degenerate-edge/area checks, coordinate equality) MUST scale with entity/sheet extent
//!    via the helper functions below — never hardcode absolute world-unit thresholds.
//! 2. **Numerical stability & dimensionless ratios** (divide-by-zero guards, unit-vector
//!    normalization, dimensionless relative area errors, radian angle thresholds, parameter
//!    `t ∈ [0, 1]` clamps) live here as explicitly named & documented constants.
//! 3. **Display / formatting thresholds** (snapping near-integers when formatting labels)
//!    are isolated as named constants.

// ---------------------------------------------------------------------------
// 1. Numerical stability & dimensionless constants (explicitly non-world-unit)
// ---------------------------------------------------------------------------

/// Guard against division by zero / degenerate vector length / NaN underflow.
pub(super) const NUM_ZERO_EPS: f64 = 1e-12;

/// Minimum non-zero magnitude for affine scale factors and viewport divisors.
pub(super) const SCALE_FLOOR_EPS: f64 = 1e-9;

/// Dimensionless affine matrix identity check tolerance.
pub(super) const MATRIX_IDENTITY_EPS: f64 = 1e-12;

/// Dimensionless relative coordinate / span comparison factor (`span * REL_GEOM_EPS`).
pub(super) const REL_GEOM_EPS: f64 = 1e-9;

/// Dimensionless relative tolerance between exact analytic area and polygonized area.
pub(super) const REL_AREA_PARITY_TOL: f64 = 1e-7;

/// Relative boundary tolerance fraction for WIPEOUT / polygon containment (`span * 1e-5`).
pub(super) const REL_MASK_BOUNDARY_FRAC: f64 = 1e-5;

/// Relative bounding-box diagonal pad for connected-component spatial partitioning.
pub(super) const REL_BBOX_COMPONENT_PAD: f64 = 1e-4;

/// Tight relative diagonal pad for mixed-face connected-component partitioning.
pub(super) const REL_BBOX_TIGHT_PAD: f64 = 1e-10;

/// Relative diagonal pad for per-loop containment checks in `area_engine`.
pub(super) const REL_LOOP_CONTAINMENT_FRAC: f64 = 1e-6;

/// Relative median-segment margin fraction for open-segment stitch clustering.
pub(super) const REL_MEDIAN_MARGIN_FRAC: f64 = 1e-3;

/// Relative text-height fraction for stitch spatial partition margin.
pub(super) const REL_TEXT_HEIGHT_MARGIN_FRAC: f64 = 1e-2;

/// Relative step fraction for open-segment stitch snapping.
pub(super) const REL_OPEN_STITCH_SNAP_FRAC: f64 = 1e-5;

/// Dimensionless relative tolerance for recognizing common PaperSpace viewport integer ratios.
pub(super) const REL_SCALE_RATIO_SNAP: f64 = 1e-3;

/// Dimensionless `tan(theta / 4)` bulge threshold below which an arc is treated as a chord.
pub(super) const MIN_BULGE_ARC_THRESHOLD: f64 = 1e-3;

/// Dimensionless angular sweep threshold (radians) classifying shallow arcs.
pub(super) const MIN_SHALLOW_SWEEP_RAD: f64 = 1e-3;

/// Dimensionless angular tolerance cap (radians) for spline-arc radial alignment.
pub(super) const MAX_RADIAL_ANGLE_TOL_RAD: f64 = 1e-6;

/// Dimensionless parameter `t ∈ [0, 1]` endpoint trimming tolerance for segment splitting.
pub(super) const PARAM_ENDPOINT_EPS: f64 = 1e-6;

/// Tight dimensionless parameter `t` tolerance for curve-curve intersection endpoints & dedup.
pub(super) const REL_PARAM_T_EPS: f64 = 1e-10;

/// Minimum non-tangent crossing sine (`|sin θ|`) for curve-curve intersections.
pub(super) const MIN_CROSSING_SINE_EPS: f64 = 1e-6;

/// Tight relative span tolerance for separating collinear/parallel projection axes.
pub(super) const REL_AXIS_SPAN_EPS: f64 = 1e-11;

/// Display formatting tolerance for snapping near-integer numeric labels.
pub(super) const INT_DISPLAY_SNAP_EPS: f64 = 1e-6;

/// Fallback characteristic tolerance when a scene contains zero finite text heights.
pub(super) const FALLBACK_EMPTY_TEXT_H_EPS: f64 = 1e-9;

// ---------------------------------------------------------------------------
// 2. Scale-relative geometric comparison helpers
// ---------------------------------------------------------------------------

/// Compute a scale-relative tolerance `span * frac`, floored only at machine-safe underflow
/// (`f64::EPSILON * 16.0`) so micro-scale (1e-4 m) and macro-scale (1e7 m) drawings stay
/// strictly scale-invariant.
#[inline]
pub(super) fn relative_span_eps(span: f64, frac: f64) -> f64 {
    let s = span.abs();
    if !s.is_finite() || s == 0.0 {
        f64::EPSILON * 16.0
    } else {
        (s * frac).max(s * f64::EPSILON * 16.0)
    }
}

/// Compute the extent `max(width, height)` of a 2D point sequence.
#[inline]
pub(super) fn points_span(pts: &[[f64; 2]]) -> f64 {
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    for &[x, y] in pts {
        if x.is_finite() && y.is_finite() {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
    }
    if x0 <= x1 && y0 <= y1 {
        (x1 - x0).max(y1 - y0)
    } else {
        0.0
    }
}

/// Upper cap on the boundary-inclusive display tolerance for `point_in_polygon` so
/// long-edge polygons (`span >> 1`) still preserve fine local offsets (e.g. `1e-5`),
/// while micro-scale polygons (`span << 1`) scale proportionally via `span * REL_MASK_BOUNDARY_FRAC`.
pub(super) const DISPLAY_BOUNDARY_CAP: f64 = 1e-6;

/// Scale-relative boundary tolerance for `point_in_or_on_polygon` derived from `poly`'s extent,
/// capped at `DISPLAY_BOUNDARY_CAP` so astronomical edges never swallow local offsets.
#[inline]
pub(super) fn polygon_boundary_eps(poly: &[[f64; 2]]) -> f64 {
    let s = points_span(poly);
    if !s.is_finite() || s <= 0.0 {
        f64::EPSILON * 16.0
    } else {
        (s * REL_MASK_BOUNDARY_FRAC)
            .min(DISPLAY_BOUNDARY_CAP)
            .max(f64::MIN_POSITIVE)
    }
}

/// Scale-relative ring closure / duplicate closing-endpoint tolerance derived from ring extent.
#[inline]
pub(super) fn ring_close_eps(pts: &[[f64; 2]]) -> f64 {
    relative_span_eps(points_span(pts), REL_GEOM_EPS)
}

/// Scale-relative coordinate equality tolerance for two scalar world coordinates.
#[inline]
pub(super) fn coord_eq_eps(a: f64, b: f64) -> f64 {
    let mag = a.abs().max(b.abs());
    if !mag.is_finite() || mag == 0.0 {
        f64::EPSILON * 16.0
    } else {
        (mag * REL_GEOM_EPS).max(mag * f64::EPSILON * 16.0)
    }
}

/// Scale-relative bounding-box expansion pad for connected-component partitioning.
#[inline]
pub(super) fn bbox_pad_rel(b: [f64; 4], pad_rel: f64) -> f64 {
    let diag = (b[2] - b[0]).hypot(b[3] - b[1]);
    let coord_mag = b[0].abs().max(b[1].abs()).max(b[2].abs()).max(b[3].abs());
    let floor = (coord_mag.max(diag) * f64::EPSILON * 16.0).max(f64::MIN_POSITIVE);
    if pad_rel <= 0.0 {
        // Preserve exact zero-pad behavior for point/touching components while avoiding
        // any absolute world-unit inflation on micro-scale inputs.
        floor
    } else {
        (diag * pad_rel).max(floor)
    }
}

/// Minimum non-degenerate area threshold scaled to the entity's bounding-box area.
#[inline]
pub(super) fn area_zero_eps(bbox: [f64; 4]) -> f64 {
    let w = (bbox[2] - bbox[0]).abs();
    let h = (bbox[3] - bbox[1]).abs();
    let box_area = w * h;
    if box_area.is_finite() && box_area > 0.0 {
        (box_area * NUM_ZERO_EPS).max(f64::MIN_POSITIVE)
    } else {
        f64::MIN_POSITIVE
    }
}

/// Minimum non-degenerate length threshold scaled to the coordinate magnitude of endpoints.
#[inline]
pub(super) fn segment_zero_eps(p0: [f64; 2], p1: [f64; 2]) -> f64 {
    let mag = p0[0]
        .abs()
        .max(p0[1].abs())
        .max(p1[0].abs())
        .max(p1[1].abs());
    if mag.is_finite() && mag > 0.0 {
        (mag * NUM_ZERO_EPS).max(f64::MIN_POSITIVE)
    } else {
        f64::MIN_POSITIVE
    }
}
