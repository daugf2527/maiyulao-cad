//! Physical quantities shared by measure and the paginated loop report.
//! The caller owns visibility of unit notes and final PaperSpace overrides.
use super::{CachedAllLoops, NormalizedScene};
use crate::{CalibratedScale, ScaleZoneRow, UnitMismatchWarning};
use cad_kernel::round_sig12;

pub struct AreaScaleOptions {
    pub bbox: Option<[f64; 4]>,
    pub include_occluded: bool,
    pub explicit_to_m: Option<f64>,
    pub scale_arg: Option<f64>,
    pub unit_mismatch: Option<UnitMismatchWarning>,
}

pub struct AreaCalibration {
    pub resolved_to_m: Option<f64>,
    pub calibrated_scale: Option<CalibratedScale>,
    pub scale_source: String,
    pub area_m2_unavailable_reason: Option<String>,
    pub total_net_area_m2: Option<f64>,
    pub header_insunits_area_m2: Option<f64>,
    pub total_net_area_m2_declared: Option<f64>,
    pub area_m2_confidence: String,
    pub scale_zones: Vec<ScaleZoneRow>,
    pub unit_mismatch_warning: Option<UnitMismatchWarning>,
}

/// Missing source content takes precedence over a local loop budget.
pub fn loop_area_unavailable_reason(reasons: &[String], existing: Option<String>) -> String {
    if !crate::has_doc_completeness_degradation(reasons)
        && reasons.iter().any(|r| r.starts_with("loop_budget_exceeded"))
    {
        "loop_budget_exceeded".into()
    } else {
        crate::derive_area_m2_unavailable_reason(reasons, existing)
    }
}

pub const UNIT_CONTEXT_CONFLICT: &str = "unit_context_conflicts_with_calibration";

/// Compare linear conversions with the scale consensus' shared same-value band
/// (inclusive, relative to the calibration).
/// Only an independently resolved scale is evidence against a saved unit.
pub fn context_unit_conflicts(saved: f64, calibrated: Option<f64>) -> bool {
    use crate::scale_consensus::SAME_VALUE_REL_BAND as BAND;
    calibrated.is_some_and(|m| {
        m.is_finite() && m > 0.0 && !(m * (1.0 - BAND)..=m * (1.0 + BAND)).contains(&saved)
    })
}

/// Keep caller-specified units authoritative. A project default is only a prior:
/// test the unscaled drawing first, before applying a manual scale guard.
///
/// `scale` is applied on top of the unit, so the saved prior is `context × scale`
/// metres per CAD unit. A scale saved with that unit (`scale_from_context`) belongs
/// to the same prior and is set aside with it; a caller's own scale still meets the
/// manual-scale guard. Returns the resolution, the scale it applies to the geometry
/// and whether the saved unit conflicted.
///
/// The saved unit describes Model geometry. On a paper layout (`model_space` false)
/// the sheet's own calibration is no evidence against it, so it applies unchanged,
/// as `UnitScope::decide` does for the other measurements.
pub fn resolve_with_unit_context(
    explicit: Option<f64>,
    context: Option<f64>,
    scale: Option<f64>,
    scale_from_context: bool,
    model_space: bool,
    resolve: impl Fn(Option<f64>, Option<f64>) -> crate::scale_metrics::ScaleResolution,
) -> (crate::scale_metrics::ScaleResolution, Option<f64>, bool) {
    if let (true, None, Some(saved)) = (model_space, explicit, context) {
        let baseline = resolve(None, None);
        if context_unit_conflicts(saved * scale.unwrap_or(1.0), baseline.0) {
            return match scale.filter(|_| !scale_from_context) {
                None => (baseline, None, true),
                given => (resolve(None, given), given, true),
            };
        }
    }
    (resolve(explicit.or(context), scale), scale, false)
}

impl NormalizedScene {
    /// A drawing-wide unit note may be outside the selected layer or window.
    /// Only a note from the host can describe the host's insertion units.
    /// Including occluded text never changes which drawing owns a note.
    pub fn unit_note_texts(&self, include_occluded: bool) -> impl Iterator<Item = &str> {
        self.entities
            .iter()
            .filter(move |e| e.source_document_id == 0 && (include_occluded || !e.occluded_by_wipeout))
            .filter_map(|e| e.text.as_deref())
    }

    /// Keep scale bars, area labels and other witnesses scoped like the unit notes.
    pub fn host_scale_evidence(
        &self,
        bbox: Option<[f64; 4]>,
        include_occluded: bool,
    ) -> crate::scale_consensus::SceneScaleEvidence {
        crate::scale_consensus::SceneScaleEvidence::extract_with_space_scale(
            &self.entities, bbox, include_occluded, true, |space| self.space_scale(space),
        )
    }

    /// Dimension samples that may speak for the host's unit. A sample does not know which entity
    /// it came from, so once a host dimension sits under a `WIPEOUT` the set cannot be scoped to
    /// what is visible, and none of it is used (the flag says so). Measure and exports both take
    /// the unit from here, so the unit rules see the same evidence on both sides (#1358).
    pub fn unit_dim_samples(
        &self,
        bbox: Option<[f64; 4]>,
        include_occluded: bool,
    ) -> (std::borrow::Cow<'_, [crate::DimScaleSample]>, bool) {
        let samples = self.dim_samples_view(bbox);
        let unscoped = !include_occluded && !samples.is_empty()
            && self.entities.iter().any(|e| {
                e.representation == super::spatial::Representation::Dimension
                    && e.source_document_id == 0 && e.occluded_by_wipeout
            });
        if unscoped {
            let none: &[crate::DimScaleSample] = &[];
            (std::borrow::Cow::Borrowed(none), true)
        } else {
            (samples, false)
        }
    }

    /// Millimetres per host unit for outputs that carry the drawing unit itself, such as a PDF
    /// `/Measure`. `$INSUNITS` holds unless measure's physical-sanity rule reads it as a template
    /// header on a millimetre drawing, so an export never contradicts measure (#1358).
    /// A drawing scale found from dimensions is not a unit, so it stays with the reader.
    pub fn model_unit_mm(&self) -> Option<f64> {
        let units = &self.units;
        let header_mm = units.to_mm;
        if !crate::scale_consensus::header_may_be_fake_mm(units.insunits_code) {
            return header_mm;
        }
        let vote = crate::detect_declared_unit_vote_from_texts(self.unit_note_texts(false), false);
        // Measure's default scope: visible text and dimensions only.
        let (samples, _) = self.unit_dim_samples(None, false);
        let evidence = self.host_scale_evidence(None, false);
        let (resolved, _, source, _, _) = crate::scale_consensus::resolve_m_per_cad_with_scene_evidence(
            None, None, units.insunits_code, units.to_meters, None, &vote, &samples,
            self.pdf_scale_provenance.as_ref(), &evidence,
        );
        match resolved {
            Some(m) if crate::scale_consensus::is_fake_header_mm_source(&source) => Some(m * 1000.),
            _ => header_mm,
        }
    }
}

impl CachedAllLoops {
    pub fn calibrate_area(&self, scene: &NormalizedScene, opts: AreaScaleOptions) -> AreaCalibration {
        let AreaScaleOptions { bbox, include_occluded, explicit_to_m, scale_arg, unit_mismatch } = opts;
        let vote = crate::detect_declared_unit_vote_from_texts(
            scene.unit_note_texts(include_occluded),
            bbox.is_some(),
        );
        let samples = scene.dim_samples_view(bbox);
        let evidence = scene.host_scale_evidence(bbox, include_occluded);
        let units = &scene.units;
        let (resolved_to_m, calibrated_scale, scale_source, mut reason, warn) =
            crate::scale_consensus::resolve_m_per_cad_with_scene_evidence(
                explicit_to_m, scale_arg, units.insunits_code, units.to_meters,
                unit_mismatch.as_ref(), &vote, &samples, scene.pdf_scale_provenance.as_ref(), &evidence,
            );
        let scale = scale_arg.unwrap_or(1.);
        let area_scale = scale * scale;
        let net = self.total_net_area.map(|a| a * area_scale);
        let to_m2 = |meters: Option<f64>| net.zip(meters).map(|(a, m)| round_sig12(a * m * m));
        let total_net_area_m2 = to_m2(resolved_to_m);
        if net.is_none() {
            reason = Some(loop_area_unavailable_reason(&self.degraded_reasons, reason));
        }
        let model = scene.is_model_space;
        let scale_zones = if model && reason.as_deref() == Some("multi_scale_modelspace") {
            crate::compute_scale_zones_for_loops(
                &samples, &self.rows, units.insunits_code, units.to_meters, &vote, scale_arg,
            )
        } else {
            Vec::new()
        };
        let header_insunits_area_m2 = if model && total_net_area_m2.is_none()
            && explicit_to_m.is_none() && scale_arg.is_none_or(|f| f == 1.0) && units.insunits_code != 0
            && unit_mismatch.is_none() && reason.as_deref() == Some("no_calibrating_dimensions")
        {
            to_m2(units.to_meters)
        } else {
            None
        };
        let unit_mismatch_warning = unit_mismatch.filter(|_| warn);
        let total_net_area_m2_declared = net.zip(unit_mismatch_warning.as_ref())
            .map(|(a, w)| round_sig12(a * w.suggested_area_scale_to_m2));
        AreaCalibration {
            resolved_to_m, calibrated_scale, scale_source: scale_source.clone(),
            area_m2_unavailable_reason: reason,
            total_net_area_m2, header_insunits_area_m2, total_net_area_m2_declared,
            area_m2_confidence: crate::scale_metrics::area_m2_confidence_for_source(
                total_net_area_m2, header_insunits_area_m2, &scale_source,
            ),
            scale_zones, unit_mismatch_warning,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_area_keeps_the_most_specific_cause() {
        let budget = "loop_budget_exceeded".to_owned();
        let mut reasons = vec![budget.clone()];
        assert_eq!(loop_area_unavailable_reason(&reasons, Some("uncalibrated".into())), budget);
        reasons.push("missing_xrefs(1)".into());
        assert_eq!(loop_area_unavailable_reason(&reasons, None), "missing_xrefs");
        assert_eq!(loop_area_unavailable_reason(&[], Some("uncalibrated".into())), "uncalibrated");
    }

    /// The drawing calibrates itself to 0.01 m per CAD unit; a manual scale needs a unit.
    fn calibrated(unit: Option<f64>, scale: Option<f64>) -> crate::scale_metrics::ScaleResolution {
        match (unit, scale) {
            (Some(u), _) => (Some(u), None, "explicit_override".into(), None, false),
            (None, None) => (Some(0.01), None, "dimlfac".into(), None, false),
            (None, Some(_)) => (
                None, None, "uncalibrated".into(),
                Some("manual_scale_requires_explicit_unit".into()), false,
            ),
        }
    }

    #[test]
    fn saved_unit_is_compared_after_its_scale() {
        // mm x 10 is the drawing's own 0.01 m, so the saved pair applies unchanged.
        let (r, s, conflict) = resolve_with_unit_context(None, Some(0.001), Some(10.0), true, true, calibrated);
        assert_eq!((r.0, s, conflict), (Some(0.001), Some(10.0), false));
        // A disagreeing saved pair is set aside together: the drawing's calibration applies.
        let (r, s, conflict) = resolve_with_unit_context(None, Some(0.0254), Some(2.0), true, true, calibrated);
        assert_eq!((r.0, r.3, s, conflict), (Some(0.01), None, None, true));
        // A scale the caller gave stays with the call and still meets the manual-scale guard.
        let (r, s, conflict) = resolve_with_unit_context(None, Some(0.0254), Some(2.0), false, true, calibrated);
        assert_eq!((r.0, s, conflict), (None, Some(2.0), true));
        assert_eq!(r.3.as_deref(), Some("manual_scale_requires_explicit_unit"));
        // Even a caller's scale that makes the saved unit agree keeps the saved unit.
        let (r, s, conflict) = resolve_with_unit_context(None, Some(0.001), Some(10.0), false, true, calibrated);
        assert_eq!((r.0, s, conflict), (Some(0.001), Some(10.0), false));
        // An explicit unit is never second-guessed, and keeps the saved scale.
        let (r, s, conflict) = resolve_with_unit_context(Some(0.0254), Some(0.001), Some(2.0), true, true, calibrated);
        assert_eq!((r.0, s, conflict), (Some(0.0254), Some(2.0), false));
        // Without a scale the saved unit is compared as is.
        let (r, s, conflict) = resolve_with_unit_context(None, Some(0.001), None, false, true, calibrated);
        assert_eq!((r.0, s, conflict), (Some(0.01), None, true));
    }

    #[test]
    fn saved_unit_band_is_the_scale_consensus_band() {
        use crate::scale_consensus::SAME_VALUE_REL_BAND as BAND;
        // Both band edges agree; one step past either edge conflicts. 0 and -0.0 are never a
        // calibration, and a non-finite one is not evidence either.
        for m in [1.0, 0.0254, 1e-300, 1e300] {
            for saved in [m * (1.0 - BAND), m, m * (1.0 + BAND)] {
                assert!(!context_unit_conflicts(saved, Some(m)), "{saved} vs {m}");
            }
            assert!(context_unit_conflicts(m * (1.0 - 1.01 * BAND), Some(m)));
            assert!(context_unit_conflicts(m * (1.0 + 1.01 * BAND), Some(m)));
        }
        for m in [0.0, -0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(!context_unit_conflicts(1.0, Some(m)), "{m}");
        }
    }

    #[test]
    fn paper_sheet_calibration_never_overrides_a_saved_model_unit() {
        // The same disagreeing pair on a paper layout keeps the saved unit and scale.
        let (r, s, conflict) = resolve_with_unit_context(None, Some(0.0254), Some(2.0), true, false, calibrated);
        assert_eq!((r.0, s, conflict), (Some(0.0254), Some(2.0), false));
        let (r, s, conflict) = resolve_with_unit_context(None, Some(0.001), None, false, false, calibrated);
        assert_eq!((r.0, s, conflict), (Some(0.001), None, false));
        // Without a saved unit a paper layout resolves exactly as Model does.
        let paper = resolve_with_unit_context(None, None, None, false, false, calibrated);
        let model = resolve_with_unit_context(None, None, None, false, true, calibrated);
        assert_eq!((paper.0 .0, paper.1, paper.2), (model.0 .0, model.1, model.2));
    }
}
