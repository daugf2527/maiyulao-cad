//! Resolve a saved unit in the same layout, visibility and region as the measurement.
use crate::error_classify::CadError;
use crate::scene_ir::{self, UNIT_CONTEXT_CONFLICT};

pub(crate) struct UnitScope<'a> {
    pub file: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub bounds: Option<[f64; 4]>,
    pub include_occluded: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct UnitDecision<'a> {
    pub unit: Option<&'a str>,
    pub from_context: bool,
    conflict: bool,
}

impl UnitScope<'_> {
    pub fn decide<'a>(
        &self,
        unit: Option<&'a str>,
        from_context: bool,
        lengths_only: bool,
    ) -> Result<UnitDecision<'a>, CadError> {
        let unchanged = UnitDecision::unchanged(unit, from_context);
        if !from_context {
            return Ok(unchanged);
        }
        let Some(saved) = cad_kernel::format_units::parse_explicit_unit_to_meters(unit)? else {
            return Ok(unchanged);
        };
        // Only model measurements use the model's unit vote. Viewport conversions
        // are local to their paper sheet and must not borrow another layout's vote.
        let (layout, _) = super::resolve_measure_norm_layout(self.file, self.layout)?;
        let scene =
            scene_ir::load_or_build_scene_with_rotate(self.file, &layout, self.auto_rotate)?;
        if !scene.is_model_space {
            return Ok(unchanged);
        }
        let visible = self.include_occluded;
        // CLI `--bbox`/`--norm` and MCP `bbox` pass a reversed box through as given.
        // The measurement normalizes it before gathering scale evidence, so the
        // decision must see the same region or it judges a different calibration.
        let bounds = self.bounds.map(cad_kernel::normalize_bbox);
        let calibrated = if lengths_only {
            crate::measure_search::resolve_length_units(
                &scene,
                bounds,
                None,
                Default::default(),
                visible,
            )
            .0
        } else {
            let mismatch = crate::detect_unit_mismatch_from_texts(
                scene.units.insunits_code,
                scene.unit_note_texts(visible),
            );
            let vote = crate::detect_declared_unit_vote_from_texts(
                scene.unit_note_texts(visible),
                bounds.is_some(),
            );
            crate::scale_consensus::resolve_m_per_cad_with_scene_evidence(
                None,
                None,
                scene.units.insunits_code,
                scene.units.to_meters,
                mismatch.as_ref(),
                &vote,
                &scene.dim_samples_view(bounds),
                scene.pdf_scale_provenance.as_ref(),
                &scene.host_scale_evidence(bounds, visible),
            )
            .0
        };
        if scene_ir::context_unit_conflicts(saved, calibrated) {
            // Leave the actual conversion, manual-scale guard and scale source
            // to the regular auto path, including per-loop areas and exports.
            Ok(UnitDecision {
                unit: None,
                from_context: false,
                conflict: true,
            })
        } else {
            Ok(unchanged)
        }
    }
}

impl<'a> UnitDecision<'a> {
    pub fn unchanged(unit: Option<&'a str>, from_context: bool) -> Self {
        Self {
            unit,
            from_context,
            conflict: false,
        }
    }

    pub fn conflict_reason(self) -> Option<&'static str> {
        self.conflict.then_some(UNIT_CONTEXT_CONFLICT)
    }

    pub fn report(self, degraded: &mut bool, reasons: &mut Vec<String>) {
        if self.conflict {
            *degraded = true;
            reasons.push(UNIT_CONTEXT_CONFLICT.into());
        }
    }
}
