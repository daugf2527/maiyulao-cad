//! Length contributions in scene units. Scale and round only after aggregation.
use super::{length_in_rect, LayerTable, SceneEntity};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LengthReason {
    Linear,
    Projected,
    Multiline,
    OtherGeometry,
    Occluded,
    Nonplot,
    ExcludedType,
    InvalidLength,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct LengthContribution {
    pub reason: LengthReason,
    pub length: f64,
}

/// Aggregated entity count and scaled length for one [`LengthReason`] bucket.
#[derive(Debug, Clone, Serialize)]
pub struct LengthReasonTotals {
    pub count: usize,
    pub length: f64,
}

/// Strongly-typed breakdown of Model-space linear length contributions.
#[derive(Debug, Clone, Serialize)]
pub struct LengthBasisReport {
    pub scope: &'static str,
    pub bbox: Option<[f64; 4]>,
    pub linear_scale: f64,
    pub by_reason: BTreeMap<LengthReason, LengthReasonTotals>,
}

/// Accumulate in the same pass and on the same rows as total_linear_length.
#[derive(Default)]
pub(crate) struct Breakdown(BTreeMap<LengthReason, (usize, f64)>);

impl Breakdown {
    pub fn add(&mut self, contribution: LengthContribution) {
        let (count, length) = self.0.entry(contribution.reason).or_default();
        *count += 1;
        *length += contribution.length;
    }

    pub fn report(self, factor: f64, bounds: Option<[f64; 4]>) -> LengthBasisReport {
        let by_reason: BTreeMap<_, _> = self
            .0
            .into_iter()
            .map(|(reason, (count, sum))| {
                (
                    reason,
                    LengthReasonTotals {
                        count,
                        length: cad_kernel::round_sig12(sum * factor),
                    },
                )
            })
            .collect();
        LengthBasisReport {
            scope: "selected_model_xy_before_xclip",
            bbox: bounds,
            linear_scale: factor,
            by_reason,
        }
    }
}

/// Caller selects space, layer and intersecting bounds before classification.
/// An explicitly selected layer overrides its plot flag, never its visibility.
#[derive(Default, Clone, Copy)]
pub struct LengthPolicy {
    pub include_nonplot: bool,
    pub explicit_layer: bool,
    pub include_occluded: bool,
    pub bounds: Option<[f64; 4]>,
}

impl LengthPolicy {
    pub fn contribution(&self, layers: &LayerTable, ent: &SceneEntity) -> LengthContribution {
        use LengthReason::*;
        let excluded = |reason| LengthContribution {
            reason,
            length: 0.0,
        };
        if ent.occluded_by_wipeout && !self.include_occluded {
            return excluded(Occluded);
        }
        if !layers.measure_entity(ent, self.include_nonplot, self.explicit_layer) {
            return excluded(Nonplot);
        }
        let reason = match ent.etype.as_str() {
            "DIMENSION" | "LEADER" | "MLEADER" | "MULTILEADER" | "ACAD_TABLE" | "HATCH"
            | "SOLID" | "3DFACE" | "WIPEOUT" | "RAY" | "XLINE" | "TEXT" | "MTEXT" | "ATTRIB"
            | "ATTDEF" | "POINT" | "STITCHED_TOKEN" => return excluded(ExcludedType),
            "3DSOLID" | "BODY" | "REGION" | "SURFACE" | "MESH" | "POLYFACE" | "POLYGONMESH" => {
                Projected
            }
            "MLINE" => Multiline,
            "LINE" | "ARC" | "CIRCLE" | "ELLIPSE" | "SPLINE" | "LWPOLYLINE" | "POLYLINE" => Linear,
            // Keep the pre-existing model-space contract for other IR types.
            _ => OtherGeometry,
        };
        let length = self.bounds.map_or(ent.length, |bb| length_in_rect(ent, bb));
        if !(0.0..=crate::MAX_SAFE_COORD * 4.0).contains(&length) {
            return excluded(InvalidLength);
        }
        LengthContribution { reason, length }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguish_contributions_and_exclusions() {
        let layers = LayerTable::from_layer_states(&Default::default());
        let mut policy = LengthPolicy::default();
        let mut e = SceneEntity {
            length: 7.5,
            ..Default::default()
        };
        use LengthReason::*;
        for (kind, reason, length) in [
            ("LINE", Linear, 7.5),
            ("MLINE", Multiline, 7.5),
            ("REGION", Projected, 7.5),
            ("3DSOLID", Projected, 7.5),
            ("BODY", Projected, 7.5),
            ("HATCH", ExcludedType, 0.0),
            ("DIMENSION", ExcludedType, 0.0),
            ("MULTILEADER", ExcludedType, 0.0),
            ("SOLID", ExcludedType, 0.0),
        ] {
            e.etype = kind.into();
            let c = policy.contribution(&layers, &e);
            assert_eq!((c.reason, c.length), (reason, length));
        }
        e.etype = "LINE".into();
        e.layer = "Defpoints".into();
        assert_eq!(policy.contribution(&layers, &e).reason, Nonplot);
        policy.explicit_layer = true;
        assert_eq!(policy.contribution(&layers, &e).length, 7.5);
        e.occluded_by_wipeout = true;
        assert_eq!(policy.contribution(&layers, &e).reason, Occluded);
        policy.include_occluded = true;
        assert_eq!(policy.contribution(&layers, &e).length, 7.5);
        for length in [f64::NAN, f64::INFINITY, -1.0, f64::MAX] {
            e.length = length;
            let c = policy.contribution(&layers, &e);
            assert_eq!((c.reason, c.length), (InvalidLength, 0.0));
        }
    }
}
