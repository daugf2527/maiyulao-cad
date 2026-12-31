//! Typed coordinate/unit primitives (`CadUnits`, `PhysicalMm`) and scale-adaptive
//! tolerance policy (`ScalePolicy`).
//!
//! Prevents accidental mixing of dimensionless drawing-space CAD coordinates with
//! physical millimeters and centralizes scale-adaptive tolerance formulas so geometry,
//! topology, table, and text pipelines never hardcode mm/px floors.

use serde::{Deserialize, Serialize};

/// A length expressed in raw drawing-space CAD units (meters, inches, mm, km, etc.).
#[derive(Debug, Clone, Copy, Default, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct CadUnits(pub f64);

impl CadUnits {
    #[inline]
    pub fn value(self) -> f64 {
        self.0
    }

    #[inline]
    pub fn abs(self) -> Self {
        Self(self.0.abs())
    }

    #[inline]
    pub fn scale(self, factor: f64) -> Self {
        Self(self.0 * factor)
    }

    #[inline]
    pub fn max_with(self, other: Self) -> Self {
        Self(self.0.max(other.0))
    }
}

/// A physical length strictly expressed in millimeters (mm).
#[derive(Debug, Clone, Copy, Default, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct PhysicalMm(pub f64);

impl PhysicalMm {
    #[inline]
    pub fn value(self) -> f64 {
        self.0
    }
}

/// Scale-adaptive sheet & unit context shared across geometry, table, text, and diff engines.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScaleContext {
    pub sheet_w: f64,
    pub sheet_h: f64,
    pub sheet_diag: f64,
    pub median_text_h: f64,
    pub insunits_code: i16,
    pub insunits_to_mm: Option<f64>,
}

impl ScaleContext {
    /// Construct a normalized [`ScaleContext`] from sheet span, observed text heights,
    /// and optional verified `insunits_to_mm` conversion factor.
    pub fn new(
        span_w: f64,
        span_h: f64,
        text_heights: &[f64],
        insunits_code: i16,
        insunits_to_mm: Option<f64>,
    ) -> Self {
        let floor = f64::MIN_POSITIVE * 1e16;
        let w = span_w.abs().max(floor);
        let h = span_h.abs().max(floor);
        let diag = w.hypot(h).max(floor);
        let max_reasonable_th = (diag * 2.0).max(1e7);
        let mut hs: Vec<f64> = text_heights
            .iter()
            .copied()
            .filter(|v| v.is_finite() && *v > floor && *v <= max_reasonable_th)
            .collect();
        let median_text_h = if !hs.is_empty() {
            hs.sort_by(|a, b| a.total_cmp(b));
            hs[hs.len() / 2]
        } else if diag.is_finite() && diag > floor {
            (diag * 0.004).max(floor)
        } else {
            insunits_to_mm.map(|s| 3.5 / s).unwrap_or(1e-3)
        };
        Self {
            sheet_w: w,
            sheet_h: h,
            sheet_diag: diag,
            median_text_h,
            insunits_code,
            insunits_to_mm,
        }
    }

    /// Construct a [`ScaleContext`] directly from precomputed sheet span and median text height.
    #[inline]
    pub fn from_span_and_text_h(span_w: f64, span_h: f64, median_text_h: f64) -> Self {
        if median_text_h.is_finite() && median_text_h > 0.0 {
            Self::new(span_w, span_h, &[median_text_h], 0, None)
        } else {
            Self::new(span_w, span_h, &[], 0, None)
        }
    }

    /// Positive homogeneous characteristic feature scale in CAD drawing units (`#43`).
    #[inline]
    pub fn characteristic_scale(&self) -> f64 {
        let floor = f64::MIN_POSITIVE * 1e16;
        let by_unit = self
            .insunits_to_mm
            .filter(|&f| f.is_finite() && f > floor)
            .map(|f| 1.0 / f)
            .unwrap_or(0.0);
        self.median_text_h
            .max(self.sheet_diag * 1e-3)
            .max(by_unit * 1e-3)
            .max(floor)
    }

    /// Scale-adaptive degenerate-geometry threshold (`#43`): minimum non-zero segment length,
    /// circle/arc radius, arrowhead barb length, or table dimension in CAD units.
    #[inline]
    pub fn geom_eps(&self) -> f64 {
        let floor = f64::MIN_POSITIVE * 1e16;
        (self.median_text_h * 1e-6)
            .max(self.sheet_diag * 1e-8)
            .max(64.0 * f64::EPSILON * self.sheet_diag)
            .max(floor)
    }

    /// Scale-adaptive point coincidence / vertex deduplication / distance tie-break tolerance (`#43`).
    #[inline]
    pub fn coincident_tol(&self) -> f64 {
        (self.median_text_h * 1e-4)
            .max(self.sheet_diag * 1e-7)
            .max(self.geom_eps())
    }

    /// Scale-adaptive collinearity / perpendicular offset / bbox containment margin tolerance (`#43`).
    #[inline]
    pub fn collinear_tol(&self) -> f64 {
        (self.median_text_h * 1e-3)
            .max(self.sheet_diag * 1e-6)
            .max(self.coincident_tol())
    }

    /// Scale-adaptive endpoint junction / anchor snapping radius (`#43`).
    #[inline]
    pub fn snap_tol(&self) -> f64 {
        let lo = self.collinear_tol();
        let hi = (self.median_text_h * 0.6)
            .max(self.sheet_diag * 2.5e-3)
            .max(lo);
        (self.sheet_diag * 2.5e-4)
            .max(self.median_text_h * 0.05)
            .clamp(lo, hi)
    }

    /// Convert a physical millimeter tolerance into CAD units when a verified unit factor exists.
    #[inline]
    pub fn mm_to_cad(&self, mm: PhysicalMm) -> Option<CadUnits> {
        self.insunits_to_mm
            .filter(|&f| f.is_finite() && f > 1e-12)
            .map(|f| CadUnits(mm.0 / f))
    }

    /// Convert a CAD-space length into physical millimeters when a verified unit factor exists.
    #[inline]
    pub fn cad_to_mm(&self, cad: CadUnits) -> Option<PhysicalMm> {
        self.insunits_to_mm
            .filter(|&f| f.is_finite() && f > 1e-12)
            .map(|f| PhysicalMm(cad.0 * f))
    }

    /// Convert physical mm to CAD units if unit-known; otherwise fall back to `sheet_diag * diag_frac`.
    #[inline]
    pub fn mm_or_rel_diag(&self, mm: PhysicalMm, diag_frac: f64) -> CadUnits {
        self.mm_to_cad(mm)
            .unwrap_or_else(|| CadUnits((self.sheet_diag * diag_frac).max(1e-12)))
    }

    /// Round a CAD measurement/coordinate to 12 significant digits (scale-invariant, avoids
    /// destroying sub-centimeter values on meter/kilometer drawings).
    #[inline]
    pub fn round_sig12(v: f64) -> f64 {
        if !v.is_finite() || v == 0.0 {
            return 0.0;
        }
        let mag = v.abs().log10().floor();
        let scale = 10f64.powf(11.0 - mag);
        if scale.is_finite() && scale > 0.0 {
            (v * scale).round() / scale
        } else {
            v
        }
    }

    /// Near-identity translation threshold for similarity alignment (`#9.6`).
    /// Strictly tied to the unchanged comparison threshold rather than the wide diff search radius.
    #[inline]
    pub fn near_identity_trans_tol(&self, unchanged_tol: f64) -> CadUnits {
        CadUnits(
            (self.sheet_diag * 1e-6)
                .max(unchanged_tol * 0.25)
                .max(1e-12),
        )
    }

    /// Scale-adaptive text deduplication grid cell size (`#9.15`).
    #[inline]
    pub fn text_dedup_grid(&self) -> CadUnits {
        CadUnits((self.median_text_h * 0.25).max(1e-12))
    }

    /// Scale-adaptive text row clustering vertical tolerance (`#9.10`).
    #[inline]
    pub fn text_row_y_tol(&self) -> CadUnits {
        CadUnits((self.median_text_h * 0.6).max(1e-12))
    }

    /// Scale-adaptive table cell boundary padding (`#9.12`).
    #[inline]
    pub fn table_cell_pad(&self, cell_min_dim: f64) -> CadUnits {
        CadUnits((cell_min_dim * 0.04).max(self.median_text_h * 0.1).max(1e-12))
    }

    /// Scale-adaptive WIPEOUT occlusion margin (`#9.9`).
    #[inline]
    pub fn wipeout_pad(&self) -> CadUnits {
        CadUnits((self.median_text_h * 0.05).max(self.sheet_diag * 1e-5).max(1e-12))
    }

    /// Upper cap for recovered proxy/annotation text heights (`#9.7`, `#9.14`).
    #[inline]
    pub fn proxy_text_height_cap(&self) -> CadUnits {
        CadUnits((self.sheet_diag * 0.08).max(self.median_text_h * 10.0).max(1e-12))
    }

    #[inline]
    pub fn leader_text_max_dist(&self) -> f64 {
        (self.median_text_h * 8.0)
            .max(self.sheet_diag * 0.03)
            .max(1e-9)
    }

    #[inline]
    pub fn leader_geom_max_dist(&self) -> f64 {
        (self.median_text_h * 25.0)
            .max(self.sheet_diag * 0.08)
            .max(1e-9)
    }

    #[inline]
    pub fn default_diff_tol(&self) -> f64 {
        (self.sheet_diag * 0.002)
            .max(self.median_text_h * 0.5)
            .max(1e-9)
    }

    #[inline]
    pub fn default_gap_tol(&self) -> f64 {
        let hi = (self.median_text_h * 0.25).max(1e-9);
        (self.sheet_diag * 2e-4).clamp(1e-9, hi)
    }

    #[inline]
    pub fn min_area_eps(&self) -> f64 {
        (self.sheet_diag * 1e-4).powi(2).max(1e-16)
    }

    #[inline]
    pub fn text_search_radius(&self) -> f64 {
        (self.median_text_h * 20.0)
            .max(self.sheet_diag * 0.06)
            .max(1e-9)
    }

    /// Compute a local scale-relative tolerance `span * frac`, floored only at machine-safe
    /// round-off (`span * 16 * EPSILON`), preserving linear homogeneity across micro (`1e-4`)
    /// through GIS (`1e7`) coordinates without absolute CAD-unit floors (`#43`, `#75`).
    #[inline]
    pub fn relative_span_eps(span: f64, frac: f64) -> f64 {
        let s = span.abs();
        if !s.is_finite() || s == 0.0 {
            f64::EPSILON * 16.0
        } else {
            (s * frac).max(s * f64::EPSILON * 16.0)
        }
    }

    /// Extent `max(width, height)` of a finite 2D point sequence.
    #[inline]
    pub fn points_span(pts: &[[f64; 2]]) -> f64 {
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

    /// Scale-relative boundary-inclusive tolerance for `point_in_polygon`, derived from `poly`'s
    /// extent (`span * 1e-5`) and capped at `1e-6` so astronomical edges (`span >> 1`) preserve
    /// fine local offsets while micro-scale polygons (`span << 1`) scale proportionally.
    #[inline]
    pub fn polygon_boundary_eps(poly: &[[f64; 2]]) -> f64 {
        const DISPLAY_BOUNDARY_CAP: f64 = 1e-6;
        let s = Self::points_span(poly);
        if !s.is_finite() || s <= 0.0 {
            f64::EPSILON * 16.0
        } else {
            (s * 1e-5).min(DISPLAY_BOUNDARY_CAP).max(f64::MIN_POSITIVE)
        }
    }

    /// Scale-relative ring closure / duplicate closing-vertex tolerance (`span * 1e-9`).
    #[inline]
    pub fn ring_close_eps(pts: &[[f64; 2]]) -> f64 {
        Self::relative_span_eps(Self::points_span(pts), 1e-9)
    }

    /// Scale-relative coordinate equality tolerance (`max(|a|, |b|) * 1e-9`).
    #[inline]
    pub fn coord_eq_eps(a: f64, b: f64) -> f64 {
        let mag = a.abs().max(b.abs());
        if !mag.is_finite() || mag == 0.0 {
            f64::EPSILON * 16.0
        } else {
            (mag * 1e-9).max(mag * f64::EPSILON * 16.0)
        }
    }

    /// Scale-relative bounding-box expansion pad for connected-component spatial partitioning.
    #[inline]
    pub fn bbox_pad_rel(b: [f64; 4], pad_rel: f64) -> f64 {
        let diag = (b[2] - b[0]).hypot(b[3] - b[1]);
        let coord_mag = b[0].abs().max(b[1].abs()).max(b[2].abs()).max(b[3].abs());
        let floor = (coord_mag.max(diag) * f64::EPSILON * 16.0).max(f64::MIN_POSITIVE);
        if pad_rel <= 0.0 {
            floor
        } else {
            (diag * pad_rel).max(floor)
        }
    }

    /// Minimum non-degenerate area threshold scaled to an entity's bounding-box area.
    #[inline]
    pub fn area_zero_eps(bbox: [f64; 4]) -> f64 {
        let w = (bbox[2] - bbox[0]).abs();
        let h = (bbox[3] - bbox[1]).abs();
        let box_area = w * h;
        if box_area.is_finite() && box_area > 0.0 {
            (box_area * 1e-12).max(f64::MIN_POSITIVE)
        } else {
            f64::MIN_POSITIVE
        }
    }

    /// Minimum non-degenerate segment length scaled to endpoint coordinate magnitude.
    #[inline]
    pub fn segment_zero_eps(p0: [f64; 2], p1: [f64; 2]) -> f64 {
        let mag = p0[0]
            .abs()
            .max(p0[1].abs())
            .max(p1[0].abs())
            .max(p1[1].abs());
        if mag.is_finite() && mag > 0.0 {
            (mag * 1e-12).max(f64::MIN_POSITIVE)
        } else {
            f64::MIN_POSITIVE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_context_is_linearly_invariant_across_mm_m_km() {
        let ctx_mm = ScaleContext::new(18_000.0, 12_000.0, &[250.0], 4, Some(1.0));
        let ctx_m = ScaleContext::new(18.0, 12.0, &[0.25], 6, Some(1000.0));
        let ctx_km = ScaleContext::new(0.018, 0.012, &[0.00025], 7, Some(1_000_000.0));

        assert!((ctx_mm.text_dedup_grid().value() / ctx_m.text_dedup_grid().value() - 1000.0).abs() < 1e-6);
        assert!((ctx_m.text_dedup_grid().value() / ctx_km.text_dedup_grid().value() - 1000.0).abs() < 1e-6);
        assert!((ctx_mm.default_diff_tol() / ctx_m.default_diff_tol() - 1000.0).abs() < 1e-6);
        assert!((ctx_m.mm_to_cad(PhysicalMm(200.0)).unwrap().value() - 0.2).abs() < 1e-9);
        assert_eq!(ScaleContext::round_sig12(0.0125), 0.0125);
    }

    #[test]
    fn scale_context_geom_tolerances_are_linearly_invariant_from_micro_to_gis() {
        // Base unit drawing: 18 x 12 span, text height 0.25
        let base = ScaleContext::new(18.0, 12.0, &[0.25], 6, Some(1000.0));
        // Sweep across micro-precision (1e-4, 1e-3), meter (1.0), mm (1e3), and civil/GIS (1e6, 1e7)
        for &k in &[1e-4_f64, 1e-3, 1.0, 1e3, 1e6, 1e7] {
            let ctx = ScaleContext::new(18.0 * k, 12.0 * k, &[0.25 * k], 0, Some(1000.0 / k));
            let rel_err = |a: f64, b: f64| ((a - b) / b).abs();
            assert!(
                rel_err(ctx.characteristic_scale(), base.characteristic_scale() * k) < 1e-9,
                "characteristic_scale drift at k={k}"
            );
            assert!(
                rel_err(ctx.geom_eps(), base.geom_eps() * k) < 1e-9,
                "geom_eps drift at k={k}: got {}, expected {}",
                ctx.geom_eps(),
                base.geom_eps() * k
            );
            assert!(
                rel_err(ctx.coincident_tol(), base.coincident_tol() * k) < 1e-9,
                "coincident_tol drift at k={k}"
            );
            assert!(
                rel_err(ctx.collinear_tol(), base.collinear_tol() * k) < 1e-9,
                "collinear_tol drift at k={k}"
            );
            assert!(
                rel_err(ctx.snap_tol(), base.snap_tol() * k) < 1e-9,
                "snap_tol drift at k={k}"
            );
            // Monotonic tolerance hierarchy: geom_eps <= coincident_tol <= collinear_tol <= snap_tol
            assert!(ctx.geom_eps() <= ctx.coincident_tol());
            assert!(ctx.coincident_tol() <= ctx.collinear_tol());
            assert!(ctx.collinear_tol() <= ctx.snap_tol());

            // Local Class (b) helpers preserve exact linear homogeneity across 11 orders of magnitude
            let sq = [[0.0, 0.0], [10.0 * k, 0.0], [10.0 * k, 10.0 * k], [0.0, 10.0 * k]];
            assert!(rel_err(ScaleContext::ring_close_eps(&sq), 10.0 * k * 1e-9) < 1e-9);
            assert!(rel_err(ScaleContext::bbox_pad_rel([0.0, 0.0, 3.0 * k, 4.0 * k], 1e-4), 5.0 * k * 1e-4) < 1e-9);
            assert!(rel_err(ScaleContext::area_zero_eps([0.0, 0.0, 10.0 * k, 10.0 * k]), 100.0 * k * k * 1e-12) < 1e-9);
        }
    }
}
