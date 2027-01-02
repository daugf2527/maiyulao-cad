//! Kernel-level CAD protocol decoders for proprietary proxy DXF group codes and
//! AutoCAD `TOLERANCE` (GD&T Feature Control Frame) formatting strings.
//!
//! Kept strictly inside the kernel layer so `lib.rs`, `scene_ir.rs`, and `rich_ir/`
//! never import back into vertical `domains/*` modules (preserving one-way dependency flow).

use crate::decode_ctx::DocDecodeCtx;
use acadrust::entities::ExtendedEntityData;
use acadrust::EntityType;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

// ===========================================================================
// 1. Custom Proxy DXF Group-Code Geometry Decoder (TCH_* / TDb*)
// ===========================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CustomEntityKind {
    Axis,
    Wall,
    Opening,
    Column,
    Elevation,
    Text,
    Pipe,
    PipeFitting,
    Equipment,
    Dimension,
    Symbol,
    Other,
}

/// Backward-compatible alias for [`CustomEntityKind`].
pub type TarchEntityKind = CustomEntityKind;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecodedCustomEntity {
    pub handle: String,
    pub dxf_class: String,
    pub kind: CustomEntityKind,
    pub layer: String,
    pub has_proxy_graphics: bool,
    #[serde(skip_deserializing, default)]
    pub decoded_from: &'static str,
    pub experimental_heuristic: bool,
    pub start: Option<[f64; 2]>,
    pub end: Option<[f64; 2]>,
    pub center: Option<[f64; 2]>,
    pub width: Option<f64>,
    pub height: Option<f64>,
    pub thickness: Option<f64>,
    pub rotation_deg: Option<f64>,
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub properties: BTreeMap<String, Option<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub text_items: Vec<String>,
    /// Ordered polyline vertices for linear objects (pipes). Populated only after the
    /// class layout and point ordering have been validated against network connectivity.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub points: Vec<[f64; 2]>,
    /// Dimension-run direction in radians (TCH_DIMENSION2). Together with the
    /// anchor in `start` and `measurements`, this fully describes the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction_rad: Option<f64>,
    /// Signed distance from the measured line to the dimension line; positive is
    /// to the left of the direction the run advances (the format's own convention).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dimline_offset: Option<f64>,
    /// Ordered measured segment lengths of a dimension run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub measurements: Vec<f64>,
    /// Candidate per-segment display texts overriding the formatted measurements.
    /// `dimension_chain` uses them only when their count equals `measurements.len()`
    /// and every entry is non-empty after trimming; measurements themselves stay numeric.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub measurement_labels: Vec<String>,
    /// Object-level drawing scale decoded from the entity itself, when resolved
    /// (dimensionless).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object_scale: Option<f64>,
    /// Producer-defined token naming how `object_scale` was encoded (for example
    /// raw or compressed); `None` when the scale is unresolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object_scale_source: Option<String>,
    /// Why `dimline_offset` is `None` for a decoded run, as a stable snake_case
    /// token; `None` when the offset is present or not applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dimline_offset_unavailable_reason: Option<String>,
    /// Optional multi-polyline detail strokes (e.g. stair treads and wells)
    /// emitted verbatim by renderers and folded into `bbox_2d_scaled`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub detail_polylines: Vec<CustomPolyline>,
    /// Optional positioned extra texts (e.g. table cells, multi-bubble axis labels)
    /// emitted by shared `renderable()` across `inspect`, `query`, `render`, and `TarchEnabler`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_texts: Vec<CustomTextSpan>,
    /// Why no dimension run (anchor, direction, measurements) was decoded, as a
    /// stable snake_case token; `None` when a run was decoded or not applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dimension_run_unavailable_reason: Option<String>,
}

/// Normalize a text rotation angle (radians) into the upright readable range
/// `(-FRAC_PI_2, FRAC_PI_2]` by flipping upside-down angles by `±PI`.
pub fn upright_rotation_rad(rad: f64) -> f64 {
    if !rad.is_finite() {
        return 0.0;
    }
    let tau = std::f64::consts::TAU;
    let mut a = (rad + std::f64::consts::PI).rem_euclid(tau) - std::f64::consts::PI;
    if a > std::f64::consts::FRAC_PI_2 {
        a -= std::f64::consts::PI;
    } else if a <= -std::f64::consts::FRAC_PI_2 {
        a += std::f64::consts::PI;
    }
    a
}

/// Fully converted geometry of a decoded dimension run: the measured chain,
/// the dimension line parallel to it at the signed offset, and one formatted
/// label per segment positioned at its dimension-line midpoint. Single source
/// of truth shared by every consumer (enabler primitive synthesis, rich-IR
/// normalization, bounding boxes) so the conversion semantics live exactly
/// once, next to the fields they interpret.
#[derive(Debug, Clone)]
pub struct DimensionChainGeometry {
    /// Measured points, advancing from the anchor along the run direction.
    pub measured: Vec<[f64; 2]>,
    /// Dimension-line points, one per measured point, offset across the
    /// direction (positive offset to the left of the run direction).
    pub dimline: Vec<[f64; 2]>,
    /// (midpoint on the dimension line, label text) per segment, in order.
    pub labels: Vec<([f64; 2], String)>,
    /// True when the dimension-line offset was unavailable and the dimension
    /// line was drawn on the measured line (`dimline == measured`).
    pub degraded: bool,
    /// The entity's decoded label text height in drawing units, present only
    /// when finite and > 0; consumers fall back to their own default otherwise.
    pub label_height: Option<f64>,
}

/// Format a measured segment length the way dimension text reads: integral
/// values without decimals, fractional values with their significant digits
/// (trailing zeros trimmed) so no precision is silently rounded away.
pub fn format_dimension_label(value: f64) -> String {
    if (value - value.round()).abs() < 1e-6 && value.abs() < 9.0e15 {
        return format!("{}", value.round() as i64);
    }
    let mut s = format!("{value:.2}");
    while s.contains('.') && s.ends_with('0') {
        s.pop();
    }
    if s.ends_with('.') {
        s.pop();
    }
    s
}

/// Backward-compatible alias for [`DecodedCustomEntity`].
pub type TarchDecodedEntity = DecodedCustomEntity;

impl DecodedCustomEntity {
    pub fn outline(&self) -> Option<CustomOutline> {
        crate::ensure_domain_hooks_bootstrapped();
        CUSTOM_OUTLINE.get()?(self)
    }

    /// Convert a decoded dimension run into its display geometry, following the
    /// format's documented semantics: measured points advance from the anchor
    /// along the direction by each segment, and the dimension line parallels
    /// the measured line at the signed offset (positive left of the run).
    ///
    /// A missing offset does not drop the run: the dimension line is drawn on
    /// the measured line and the result is flagged `degraded`. A present but
    /// non-finite offset (or direction) is corrupt data and yields `None`.
    /// Any non-finite measured, dimension-line or label-midpoint coordinate
    /// (overflow of finite inputs) yields `None`.
    /// Per-segment `measurement_labels` replace the formatted measurements only
    /// when their count matches `measurements` and
    /// every entry is non-empty after trimming; otherwise all are ignored.
    pub fn dimension_chain(&self) -> Option<DimensionChainGeometry> {
        if self.measurements.is_empty() {
            return None;
        }
        let anchor = self.start?;
        let dir = self.direction_rad?;
        let (offset, degraded) = match self.dimline_offset {
            Some(o) if o.is_finite() => (o, false),
            Some(_) => return None,
            None => (0.0, true),
        };
        if !dir.is_finite() {
            return None;
        }
        let (cos, sin) = (dir.cos(), dir.sin());
        let mut measured: Vec<[f64; 2]> = vec![anchor];
        let mut cur = anchor;
        for seg in &self.measurements {
            if !seg.is_finite() {
                return None;
            }
            cur = [cur[0] + seg * cos, cur[1] + seg * sin];
            measured.push(cur);
            if !cur[0].is_finite() || !cur[1].is_finite() {
                return None;
            }
        }
        let dimline: Vec<[f64; 2]> = measured
            .iter()
            .map(|m| [m[0] - offset * sin, m[1] + offset * cos])
            .collect();
        if dimline.iter().any(|p| !p[0].is_finite() || !p[1].is_finite()) {
            return None;
        }
        let use_overrides = self.measurement_labels.len() == self.measurements.len()
            && self.measurement_labels.iter().all(|t| !t.trim().is_empty());
        let labels: Vec<([f64; 2], String)> = self
            .measurements
            .iter()
            .enumerate()
            .map(|(i, seg)| {
                let mid = [
                    (dimline[i][0] + dimline[i + 1][0]) / 2.0,
                    (dimline[i][1] + dimline[i + 1][1]) / 2.0,
                ];
                let text = if use_overrides {
                    self.measurement_labels[i].clone()
                } else {
                    format_dimension_label(*seg)
                };
                (mid, text)
            })
            .collect();
        if labels.iter().any(|(m, _)| !m[0].is_finite() || !m[1].is_finite()) {
            return None;
        }
        Some(DimensionChainGeometry {
            measured,
            dimline,
            labels,
            degraded,
            label_height: self.height.filter(|h| h.is_finite() && *h > 0.0),
        })
    }

    /// Parameters and anchors decoded from DXF are already in drawing units.
    pub fn bbox_2d_scaled(&self, _unit_scale: f64) -> Option<(f64, f64, f64, f64)> {
        let mut acc: Option<(f64, f64, f64, f64)> = None;
        let mut fold = |pts: &[[f64; 2]]| {
            for &[px, py] in pts {
                acc = Some(match acc {
                    Some((x0, y0, x1, y1)) => (x0.min(px), y0.min(py), x1.max(px), y1.max(py)),
                    None => (px, py, px, py),
                });
            }
        };
        if let Some(outline) = self.outline() {
            fold(&outline.points);
        }
        // Decoded point sequences (pipe runs, multileader leader paths) contribute
        // to the frame even when the entity has no proxy graphics or outline;
        // otherwise auto-framing crops leader lines that reach past the text box.
        fold(&self.points);
        // Dimension runs draw their dimension line parallel to the measured
        // chain at the signed offset — both extents feed the frame, otherwise
        // auto-framing crops any dimension line reaching past other content.
        if let Some(chain) = self.dimension_chain() {
            fold(&chain.measured);
            fold(&chain.dimline);
        }
        for poly in &self.detail_polylines {
            fold(&poly.points);
        }
        for span in &self.extra_texts {
            if span.anchor[0].is_finite() && span.anchor[1].is_finite() {
                fold(&[span.anchor]);
            }
        }
        acc
    }

    /// Compute the single-source-of-truth strokes and positioned texts for this
    /// decoded custom entity across `entity_extract`, `normalize`, `leaf_visit`,
    /// and `TarchEnabler`.
    pub fn renderable(&self, doc_dim_scale: f64, is_paper_space: bool) -> DecodedCustomRenderable {
        crate::ensure_domain_hooks_bootstrapped();
        if let Some(f) = CUSTOM_RENDERABLE.get() {
            return f(self, doc_dim_scale, is_paper_space);
        }
        DecodedCustomRenderable::default()
    }

    /// Compute a conservative 2D world bounding box for this decoded custom entity.
    pub fn bbox_2d(&self) -> Option<(f64, f64, f64, f64)> {
        self.bbox_2d_scaled(1.0)
    }
}

/// Domain-agnostic 2D polyline stroke attached to a [`DecodedCustomEntity`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CustomPolyline {
    pub points: Vec<[f64; 2]>,
    pub closed: bool,
}

/// Styled stroke emitted by a registered custom-entity renderable hook.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CustomStroke {
    pub points: Vec<[f64; 2]>,
    pub closed: bool,
    pub width_mul: f32,
    pub constant_width_world: f64,
    pub force_solid: bool,
}

/// Positioned text span emitted by a [`DecodedCustomEntity`] or its renderable hook.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CustomTextSpan {
    pub text: String,
    pub anchor: [f64; 2],
    pub height: f64,
    pub rotation_rad: f64,
    pub align_x: f32,
    pub align_y: f32,
    /// Optional world-unit wrapping width; when set, `rich_ir` wraps lines using
    /// the real loaded font metrics (`LazyFont::advance_width`) instead of pre-splitting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrap_width: Option<f64>,
    /// Optional world-unit enclosing box height used to compress line pitch when wrapped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub box_height: Option<f64>,
    /// Optional explicit baseline-to-baseline pitch (entity units, multiplied by transform scale).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_step: Option<f64>,
    /// Optional horizontal width factor for layout and rendering (defaults to `0.85` when unset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width_factor: Option<f64>,
}

/// Unified renderable expansion (strokes + positioned texts) of a decoded custom entity.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DecodedCustomRenderable {
    pub strokes: Vec<CustomStroke>,
    pub texts: Vec<CustomTextSpan>,
}

pub struct CustomOutline {
    pub points: Vec<[f64; 2]>,
    pub closed: bool,
    pub width_mul: f32,
}
pub type OutlineFn = fn(&DecodedCustomEntity) -> Option<CustomOutline>;
static CUSTOM_OUTLINE: std::sync::OnceLock<OutlineFn> = std::sync::OnceLock::new();
pub fn register_custom_outline(f: OutlineFn) {
    let _ = CUSTOM_OUTLINE.set(f);
}

pub type RenderableFn = fn(&DecodedCustomEntity, f64, bool) -> DecodedCustomRenderable;
static CUSTOM_RENDERABLE: std::sync::OnceLock<RenderableFn> = std::sync::OnceLock::new();
pub fn register_custom_renderable(f: RenderableFn) {
    let _ = CUSTOM_RENDERABLE.set(f);
}

/// The custom-object enabler registry through which every production decode
/// dispatches. Kernel modules treat it as an opaque plugin-api facade; the
/// concrete enabler set is registered once by the domain layer, so there is a
/// single dispatch path and no parallel hook wiring.
static ENABLER_REGISTRY: std::sync::OnceLock<cad_plugin_api::EnablerRegistry> =
    std::sync::OnceLock::new();

pub fn register_enabler_registry(reg: cad_plugin_api::EnablerRegistry) {
    let _ = ENABLER_REGISTRY.set(reg);
}

fn enabler_registry() -> Option<&'static cad_plugin_api::EnablerRegistry> {
    crate::ensure_domain_hooks_bootstrapped();
    ENABLER_REGISTRY.get()
}

/// Hydrate the rich kernel decode record an enabler embeds in its output under
/// the domain-agnostic [`cad_plugin_api::ENABLER_RICH_RECORD_KEY`] semantic key.
fn hydrate_rich_decode(out: &cad_plugin_api::EnablerOutput) -> Option<DecodedCustomEntity> {
    let v = out.semantic_props.get(cad_plugin_api::ENABLER_RICH_RECORD_KEY)?;
    serde_json::from_value(v.clone()).ok()
}

fn intern_legacy_tarch_annot(s: &str) -> Option<&'static str> {
    Some(match s {
        "tch_ac1015_t8_rupture" => "tch_ac1015_t8_rupture",
        "tch_ac1018_t5_rupture" => "tch_ac1018_t5_rupture",
        "tch_ac1018_t6_rupture" => "tch_ac1018_t6_rupture",
        "tch_ac1018_t8_rupture" => "tch_ac1018_t8_rupture",
        "tch_ac1018_tag06_rupture" => "tch_ac1018_tag06_rupture",
        "tch_ac1018_tag08_rupture" => "tch_ac1018_tag08_rupture",
        "tch_ac1021_t8_rupture" => "tch_ac1021_t8_rupture",
        "tch_ac1015_t8_indexpointer" => "tch_ac1015_t8_indexpointer",
        "tch_ac1018_t5_indexpointer" => "tch_ac1018_t5_indexpointer",
        "tch_ac1018_t6_indexpointer" => "tch_ac1018_t6_indexpointer",
        "tch_ac1018_t8_indexpointer" => "tch_ac1018_t8_indexpointer",
        "tch_ac1018_tag06_indexpointer" => "tch_ac1018_tag06_indexpointer",
        "tch_ac1018_t5_coord" => "tch_ac1018_t5_coord",
        "tch_ac1018_t8_coord" => "tch_ac1018_t8_coord",
        "tch_ac1018_tag06_coord" => "tch_ac1018_tag06_coord",
        "tch_ac1018_tag08_coord" => "tch_ac1018_tag08_coord",
        "tch_ac1021_t8_coord" => "tch_ac1021_t8_coord",
        "tch_ac1015_t8_arrow" => "tch_ac1015_t8_arrow",
        "tch_ac1018_t5_arrow" => "tch_ac1018_t5_arrow",
        "tch_ac1018_t6_arrow" => "tch_ac1018_t6_arrow",
        "tch_ac1018_t8_arrow" => "tch_ac1018_t8_arrow",
        "tch_ac1018_tag06_arrow" => "tch_ac1018_tag06_arrow",
        "tch_ac1018_t4_arrow" => "tch_ac1018_t4_arrow",
        "tch_ac1021_t8_arrow" => "tch_ac1021_t8_arrow",
        "tch_ac1021_t8_text" => "tch_ac1021_t8_text",
        "tch_ac1021_tag06_text" => "tch_ac1021_tag06_text",
        "tch_ac1021_t8_mtext" => "tch_ac1021_t8_mtext",
        "tch_ac1021_t8_pipetext" => "tch_ac1021_t8_pipetext",
        "tch_ac1021_t8_drawingname" => "tch_ac1021_t8_drawingname",
        "tch_ac1021_tag06_drawingname" => "tch_ac1021_tag06_drawingname",
        "tch_ac1021_t8_drawingindex" => "tch_ac1021_t8_drawingindex",
        "tch_ac1015_t8_drawingindex" => "tch_ac1015_t8_drawingindex",
        "tch_ac1018_t5_drawingindex" => "tch_ac1018_t5_drawingindex",
        "tch_ac1018_t6_drawingindex" => "tch_ac1018_t6_drawingindex",
        "tch_ac1018_t8_drawingindex" => "tch_ac1018_t8_drawingindex",
        "tch_ac1018_tag06_drawingindex" => "tch_ac1018_tag06_drawingindex",
        "tch_ac1018_tag08_drawingindex" => "tch_ac1018_tag08_drawingindex",
        "tch_ac1015_t8_drawingname" => "tch_ac1015_t8_drawingname",
        "tch_ac1018_t8_drawingname" => "tch_ac1018_t8_drawingname",
        "tch_ac1018_tag06_drawingname" => "tch_ac1018_tag06_drawingname",
        "tch_ac1018_tag08_drawingname" => "tch_ac1018_tag08_drawingname",
        "tch_ac1015_t8_multileader" => "tch_ac1015_t8_multileader",
        "tch_ac1018_t5_multileader" => "tch_ac1018_t5_multileader",
        "tch_ac1018_t6_multileader" => "tch_ac1018_t6_multileader",
        "tch_ac1018_t8_multileader" => "tch_ac1018_t8_multileader",
        "tch_ac1018_tag06_multileader" => "tch_ac1018_tag06_multileader",
        "tch_ac1018_tag08_multileader" => "tch_ac1018_tag08_multileader",
        "tch_ac1021_t8_multileader" => "tch_ac1021_t8_multileader",
        "tch_ac1021_tag06_multileader" => "tch_ac1021_tag06_multileader",
        "tch_ac1015_t8_axis_label" => "tch_ac1015_t8_axis_label",
        "tch_ac1018_t5_axis_label" => "tch_ac1018_t5_axis_label",
        "tch_ac1018_t6_axis_label" => "tch_ac1018_t6_axis_label",
        "tch_ac1018_t8_axis_label" => "tch_ac1018_t8_axis_label",
        "tch_ac1018_tag06_axis_label" => "tch_ac1018_tag06_axis_label",
        "tch_ac1021_t8_axis_label" => "tch_ac1021_t8_axis_label",
        _ => return None,
    })
}

fn intern_legacy_tarch_mep_eq(s: &str) -> Option<&'static str> {
    Some(match s {
        "tch_ac1015_t8_pipe" => "tch_ac1015_t8_pipe",
        "tch_ac1018_t6_pipe" => "tch_ac1018_t6_pipe",
        "tch_ac1018_t8_pipe" => "tch_ac1018_t8_pipe",
        "tch_ac1018_tag06_pipe" => "tch_ac1018_tag06_pipe",
        "tch_ac1021_t8_pipe" => "tch_ac1021_t8_pipe",
        "tch_ac1021_tag06_pipe" => "tch_ac1021_tag06_pipe",
        "tch_ac1015_t8_pipefitting" => "tch_ac1015_t8_pipefitting",
        "tch_ac1018_t6_pipefitting" => "tch_ac1018_t6_pipefitting",
        "tch_ac1018_t8_pipefitting" => "tch_ac1018_t8_pipefitting",
        "tch_ac1018_tag06_pipefitting" => "tch_ac1018_tag06_pipefitting",
        "tch_ac1021_t8_pipefitting" => "tch_ac1021_t8_pipefitting",
        "tch_ac1021_tag06_pipefitting" => "tch_ac1021_tag06_pipefitting",
        "tch_ac1015_t8_pipevalve" => "tch_ac1015_t8_pipevalve",
        "tch_ac1018_t6_pipevalve" => "tch_ac1018_t6_pipevalve",
        "tch_ac1018_t8_pipevalve" => "tch_ac1018_t8_pipevalve",
        "tch_ac1018_tag06_pipevalve" => "tch_ac1018_tag06_pipevalve",
        "tch_ac1021_t8_pipevalve" => "tch_ac1021_t8_pipevalve",
        "tch_ac1021_tag06_pipevalve" => "tch_ac1021_tag06_pipevalve",
        "tch_ac1015_t8_vpipedim" => "tch_ac1015_t8_vpipedim",
        "tch_ac1018_t8_vpipedim" => "tch_ac1018_t8_vpipedim",
        "tch_ac1018_tag06_vpipedim" => "tch_ac1018_tag06_vpipedim",
        "tch_ac1021_t8_vpipedim" => "tch_ac1021_t8_vpipedim",
        "tch_ac1018_t8_hvacduct" => "tch_ac1018_t8_hvacduct",
        "tch_ac1018_tag06_hvacduct" => "tch_ac1018_tag06_hvacduct",
        "tch_ac1018_t8_hvacfitting" => "tch_ac1018_t8_hvacfitting",
        "tch_ac1018_tag06_hvacfitting" => "tch_ac1018_tag06_hvacfitting",
        "tch_ac1018_t8_hvacdim" => "tch_ac1018_t8_hvacdim",
        "tch_ac1018_tag06_hvacdim" => "tch_ac1018_tag06_hvacdim",
        "tch_ac1015_t8_equipment" => "tch_ac1015_t8_equipment",
        "tch_ac1018_t6_equipment" => "tch_ac1018_t6_equipment",
        "tch_ac1018_t8_equipment" => "tch_ac1018_t8_equipment",
        "tch_ac1018_tag06_equipment" => "tch_ac1018_tag06_equipment",
        "tch_ac1021_t8_equipment" => "tch_ac1021_t8_equipment",
        "tch_ac1021_tag06_equipment" => "tch_ac1021_tag06_equipment",
        "tch_legacy_block_insert" => "tch_legacy_block_insert",
        "tch_legacy_rectstair" => "tch_legacy_rectstair",
        "tch_legacy_curtain_wall" => "tch_legacy_curtain_wall",
        "tch_legacy_rect" => "tch_legacy_rect",
        "tch_legacy_linestair" => "tch_legacy_linestair",
        "tch_legacy_radiusdim" => "tch_legacy_radiusdim",
        "tch_ac1021_balcony" => "tch_ac1021_balcony",
        "tch_legacy_composing" => "tch_legacy_composing",
        "tch_ac1015_t8_pipetext" => "tch_ac1015_t8_pipetext",
        "tch_ac1021_wiredim2" => "tch_ac1021_wiredim2",
        _ => return None,
    })
}

fn intern_legacy_tarch_tail(s: &str) -> Option<&'static str> {
    Some(match s {
        "tch_ac1018_t4_drawingname" => "tch_ac1018_t4_drawingname",
        "tch_ac1021_t8_curved_wall" => "tch_ac1021_t8_curved_wall",
        "tch_ac1021_t8_elevation" => "tch_ac1021_t8_elevation",
        "tch_ac1021_tag06_elevation" => "tch_ac1021_tag06_elevation",
        "tch_ac1018_t8_dbhequipment" => "tch_ac1018_t8_dbhequipment",
        "tch_ac1018_tag06_dbhequipment" => "tch_ac1018_tag06_dbhequipment",
        "tch_ac1021_t8_cabletry" => "tch_ac1021_t8_cabletry",
        "tch_ac1021_t8_efitting" => "tch_ac1021_t8_efitting",
        "tch_ac1015_t8_symb_section" => "tch_ac1015_t8_symb_section",
        "tch_ac1018_symb_section" => "tch_ac1018_symb_section",
        "tch_ac1021_t8_symb_section" => "tch_ac1021_t8_symb_section",
        "tch_ac1018_sheet" => "tch_ac1018_sheet",
        "tch_ac1021_t8_sheet" => "tch_ac1021_t8_sheet",
        "tch_legacy_norththumb" => "tch_legacy_norththumb",
        "tch_legacy_corner_window" => "tch_legacy_corner_window",
        "tch_legacy_rare_geom" => "tch_legacy_rare_geom",
        _ => return None,
    })
}

fn intern_decoded_from(source: Option<&str>) -> &'static str {
    let Some(s) = source else {
        return "dwg_binary_payload";
    };
    if let Some(hit) = intern_legacy_tarch_annot(s)
        .or_else(|| intern_legacy_tarch_mep_eq(s))
        .or_else(|| intern_legacy_tarch_tail(s))
    {
        return hit;
    }
    match s {
        "dxf_group_codes" => "dxf_group_codes",
        "dwg_proxy_text_payload" => "dwg_proxy_text_payload",
        "tch_acadsharp_wall" => "tch_acadsharp_wall",
        "tch_acadsharp_opening" => "tch_acadsharp_opening",
        "tch_acadsharp_elevation" => "tch_acadsharp_elevation",
        "tch_acadsharp_text" => "tch_acadsharp_text",
        "tch_acadsharp_radiusdim" => "tch_acadsharp_radiusdim",
        "tch_acadsharp_rectstair" => "tch_acadsharp_rectstair",
        "tch_acadsharp_parallelstair" => "tch_acadsharp_parallelstair",
        "tch_acadsharp_mountroof" => "tch_acadsharp_mountroof",
        "tch_acadsharp_drawingindex" => "tch_acadsharp_drawingindex",
        "tch_ac1018_space" => "tch_ac1018_space",
        "tch_ac1018_t5_wall" => "tch_ac1018_t5_wall",
        "tch_ac1018_t6_wall" => "tch_ac1018_t6_wall",
        "tch_ac1018_t8_wall" => "tch_ac1018_t8_wall",
        "tch_ac1018_t8_xor_wall" => "tch_ac1018_t8_xor_wall",
        "tch_ac1018_tag06_wall" => "tch_ac1018_tag06_wall",
        "tch_ac1018_tag06_curved_wall" => "tch_ac1018_tag06_curved_wall",
        "tch_ac1021_t8_wall" => "tch_ac1021_t8_wall",
        "tch_ac1021_t8_xor_wall" => "tch_ac1021_t8_xor_wall",
        "tch_ac1027_wall" => "tch_ac1027_wall",
        "tch_ac1015_t8_opening" => "tch_ac1015_t8_opening",
        "tch_ac1015_t8_opening_props" => "tch_ac1015_t8_opening_props",
        "tch_ac1018_t5_opening" => "tch_ac1018_t5_opening",
        "tch_ac1018_t6_opening" => "tch_ac1018_t6_opening",
        "tch_ac1018_t8_opening" => "tch_ac1018_t8_opening",
        "tch_ac1018_t8_opening_props" => "tch_ac1018_t8_opening_props",
        "tch_ac1018_tag06_opening" => "tch_ac1018_tag06_opening",
        "tch_ac1018_tag06_opening_props" => "tch_ac1018_tag06_opening_props",
        "tch_ac1021_t8_opening" => "tch_ac1021_t8_opening",
        "tch_ac1021_t8_opening_props" => "tch_ac1021_t8_opening_props",
        "tch_ac1027_opening" => "tch_ac1027_opening",
        "tch_ac1015_t8_text" => "tch_ac1015_t8_text",
        "tch_ac1018_t5_text" => "tch_ac1018_t5_text",
        "tch_ac1018_t6_text" => "tch_ac1018_t6_text",
        "tch_ac1018_t8_text" => "tch_ac1018_t8_text",
        "tch_ac1018_t4_text" => "tch_ac1018_t4_text",
        "tch_ac1018_tag06_text" => "tch_ac1018_tag06_text",
        "tch_ac1018_tag08_text" => "tch_ac1018_tag08_text",
        "tch_ac1018_t6_elevation" => "tch_ac1018_t6_elevation",
        "tch_ac1018_t5_elevation" => "tch_ac1018_t5_elevation",
        "tch_ac1018_t8_elevation" => "tch_ac1018_t8_elevation",
        "tch_ac1018_tag06_elevation" => "tch_ac1018_tag06_elevation",
        "tch_ac1018_tag08_elevation" => "tch_ac1018_tag08_elevation",
        "tch_ac1015_t8_elevation" => "tch_ac1015_t8_elevation",
        "tch_ac1018_t6_column" => "tch_ac1018_t6_column",
        "tch_ac1018_t8_column" => "tch_ac1018_t8_column",
        "tch_ac1018_tag06_column" => "tch_ac1018_tag06_column",
        "tch_ac1021_t8_column" => "tch_ac1021_t8_column",
        "tch_ac1018_t4_dim" => "tch_ac1018_t4_dim",
        "tch_ac1018_t5_dim" => "tch_ac1018_t5_dim",
        "tch_ac1018_t6_dim" => "tch_ac1018_t6_dim",
        "tch_ac1018_t8_dim" => "tch_ac1018_t8_dim",
        "tch_ac1018_tag06_dim" => "tch_ac1018_tag06_dim",
        "tch_ac1018_tag08_dim" => "tch_ac1018_tag08_dim",
        "tch_ac1015_t8_dim" => "tch_ac1015_t8_dim",
        "tch_ac1021_t8_dim" => "tch_ac1021_t8_dim",
        "tch_ac1021_tag06_dim" => "tch_ac1021_tag06_dim",
        "tch_binary_stream_dimension2" => "tch_binary_stream_dimension2",
        "tch_binary_inline_dimension2" => "tch_binary_inline_dimension2",
        _ => "dwg_binary_payload",
    }
}

/// Deterministically decode a single custom entity via the registered [`cad_plugin_api::EnablerRegistry`]
/// for kernel SceneIR/normalize use.
pub fn decode_single_custom_dxf_entity(ent: &EntityType) -> Option<DecodedCustomEntity> {
    decode_single_custom_dxf_entity_scaled(ent, 1.0)
}

/// Backward-compatible alias for [`decode_single_custom_dxf_entity`].
pub fn decode_single_tarch_dxf_entity(ent: &EntityType) -> Option<DecodedCustomEntity> {
    decode_single_custom_dxf_entity(ent)
}

/// Scale-aware variant: `dim_scale` is the drawing's own $DIMSCALE. Raw-family
/// multileader heights are stored as paper millimetres and must be scaled by it;
/// every other decode path is scale-independent, so passing 1.0 only affects
/// those raw-family multileaders.
pub fn decode_single_custom_dxf_entity_scaled(
    ent: &EntityType,
    dim_scale: f64,
) -> Option<DecodedCustomEntity> {
    decode_single_custom_dxf_entity_with_units(ent, dim_scale, None)
}

/// Document-aware variant used by every render / inspect / scene path that holds the host
/// drawing: passes its `$DIMSCALE` and its `$INSUNITS` millimetre-to-drawing-unit factor
/// ([`cad_plugin_api::rule_pack::mm_to_drawing_units_from_insunits`]), so plugin length windows
/// written in millimetres follow the drawing's real units on the render path exactly as they do
/// on the document-level report path.
pub fn decode_single_custom_dxf_entity_in_doc(
    ent: &EntityType,
    doc: &acadrust::CadDocument,
) -> Option<DecodedCustomEntity> {
    decode_single_custom_dxf_entity_with_units(
        ent,
        doc.header.dim_scale,
        cad_plugin_api::rule_pack::mm_to_drawing_units_from_insunits(doc.header.insertion_units),
    )
}

/// `dim_scale` is the host `$DIMSCALE` (see [`decode_single_custom_dxf_entity_scaled`]);
/// `unit_scale` is the host's drawing units per millimetre, `None` when unknown (the plugin then
/// keeps its millimetre assumption).
pub fn decode_single_custom_dxf_entity_with_units(
    ent: &EntityType,
    dim_scale: f64,
    unit_scale: Option<f64>,
) -> Option<DecodedCustomEntity> {
    let reg = enabler_registry()?;
    let handle = format!("{:X}", ent.common().handle.value());
    let layer = ent.common().layer.clone();
    let (dxf_name, view) = match ent {
        EntityType::Unknown(u) => {
            let view = cad_plugin_api::CustomEntityRawView {
                handle: ent.common().handle.value(),
                dxf_name: u.dxf_name.clone(),
                cpp_class_name: String::new(),
                layer,
                raw_bytes: u.raw_dwg_data.clone().unwrap_or_default(),
                dxf_codes: u.raw_dxf_codes.clone().unwrap_or_default(),
                dim_scale: Some(dim_scale),
                entity_mode: u.common.entity_mode,
                dwg_source_version: u.dwg_source_version.map(|v| v.as_str().to_string()),
                dwg_handle_bits: u.dwg_handle_bits,
                unit_scale,
                ..Default::default()
            };
            (u.dxf_name.clone(), view)
        }
        EntityType::Extended(ext) => {
            let ExtendedEntityData::Proxy(p) = &ext.data else {
                return None;
            };
            let has_gfx = !p.graphics.records.is_empty() && p.graphics.bit_count > 0;
            if has_gfx || p.dxf_data.is_empty() {
                return None;
            }
            let view = cad_plugin_api::CustomEntityRawView {
                handle: ent.common().handle.value(),
                dxf_name: p.dxf_subclass.clone(),
                cpp_class_name: String::new(),
                layer,
                dxf_codes: p.dxf_data.clone(),
                dim_scale: Some(dim_scale),
                entity_mode: ext.common.entity_mode,
                unit_scale,
                ..Default::default()
            };
            (p.dxf_subclass.clone(), view)
        }
        _ => return None,
    };
    let enabler = reg.lookup(&dxf_name, "")?;
    let mut dec = match enabler.decode_rich_entity(&view) {
        cad_plugin_api::RichDecodeOutcome::Decoded(boxed) => {
            *boxed.downcast::<DecodedCustomEntity>().ok()?
        }
        cad_plugin_api::RichDecodeOutcome::Empty => return None,
        cad_plugin_api::RichDecodeOutcome::Unsupported => {
            let out = enabler.decode_entity(&view);
            let mut dec = hydrate_rich_decode(&out)?;
            dec.decoded_from = intern_decoded_from(
                out.semantic_props
                    .get("decoded_from")
                    .and_then(|v| v.as_str()),
            );
            dec
        }
    };
    dec.handle = handle;
    if let EntityType::Unknown(u) = ent {
        dec.has_proxy_graphics = u
            .common
            .graphic_data
            .as_deref()
            .is_some_and(|b| !b.is_empty());
    }
    Some(dec)
}

/// Backward-compatible alias for [`decode_single_custom_dxf_entity_scaled`].
pub fn decode_single_tarch_dxf_entity_scaled(
    ent: &EntityType,
    dim_scale: f64,
) -> Option<DecodedCustomEntity> {
    decode_single_custom_dxf_entity_scaled(ent, dim_scale)
}

// ===========================================================================
// 2. GD&T Feature Control Frame Parser (ASME Y14.5 / ISO 1101 / `TOLERANCE`)
// ===========================================================================

#[derive(Debug, Clone, Serialize)]
pub struct GdtRow {
    pub characteristic: String,
    pub symbol: String,
    pub diameter_zone: bool,
    pub tolerance_value: Option<f64>,
    pub raw_tolerance: String,
    pub material_modifier: Option<String>,
    pub datums: Vec<String>,
}

impl GdtRow {
    /// Tolerance compartment text, shared by every view of the frame so each diameter and
    /// material modifier is rendered exactly once (#1458).
    pub fn value_cell(&self) -> String {
        let Some(v) = self.tolerance_value else {
            // A compound value already includes its diameter and modifier.
            return self.raw_tolerance.clone();
        };
        let mut value = String::new();
        if self.diameter_zone {
            value.push('⌀');
        }
        let s = format!("{v:.4}");
        value.push_str(s.trim_end_matches('0').trim_end_matches('.'));
        match self.material_modifier.as_deref() {
            Some("MMC") => value.push('Ⓜ'),
            Some("LMC") => value.push('Ⓛ'),
            Some("RFS") => value.push('Ⓢ'),
            Some("P") => value.push('Ⓟ'),
            _ => {}
        }
        value
    }
}

fn map_gdt_char_symbol(ch: char) -> Option<(&'static str, &'static str)> {
    match ch {
        'a' | '∠' => Some(("angularity", "∠")),
        'b' | '⊥' => Some(("perpendicularity", "⊥")),
        'c' | '⏥' => Some(("flatness", "⏥")),
        'd' | '⌓' => Some(("profile_of_a_surface", "⌓")),
        'e' | '○' => Some(("circularity", "○")),
        'f' | '∥' => Some(("parallelism", "∥")),
        'g' | '⌭' => Some(("cylindricity", "⌭")),
        'h' | '↗' => Some(("circular_runout", "↗")),
        'i' | '≡' => Some(("symmetry", "≡")),
        'j' | '⌖' => Some(("position", "⌖")),
        'k' | '⌒' => Some(("profile_of_a_line", "⌒")),
        'r' | '◎' => Some(("concentricity", "◎")),
        't' | '⌰' => Some(("total_runout", "⌰")),
        'u' | '⏤' => Some(("straightness", "⏤")),
        _ => None,
    }
}

/// Next GDT font span `{\Fgdt;...}` (or `{\fgdt;...}`) at or after byte `from`:
/// `(span start, span end, inner text)`. Zero-regex lexer (#279).
fn next_gdt_span(raw: &str, from: usize) -> Option<(usize, usize, &str)> {
    let mut search = from;
    loop {
        let start = search + raw.get(search..)?.find("{\\")?;
        let rest = raw.get(start + 2..)?;
        if let Some(body) = rest.strip_prefix("Fgdt;").or_else(|| rest.strip_prefix("fgdt;")) {
            // `[^}]*` up to the first `}`; with no `}` left, no later span can close either.
            let close = body.find('}')?;
            let inner_start = start + 2 + "Fgdt;".len();
            return Some((start, inner_start + close + 1, &body[..close]));
        }
        search = start + 1;
    }
}

fn decode_gdt_modifiers(ctx: &DocDecodeCtx, raw: &str) -> (String, bool, Option<String>) {
    let mut diameter = false;
    let mut modifier: Option<String> = None;
    let decoded = {
        let mut decoded = String::with_capacity(raw.len());
        let mut last = 0;
        while let Some((start, end, inner)) = next_gdt_span(raw, last) {
            decoded.push_str(&raw[last..start]);
            last = end;
            let mut out = String::new();
            for ch in inner.chars() {
                match ch {
                    'n' => {
                        diameter = true;
                        out.push('⌀');
                    }
                    'm' => {
                        modifier = Some("MMC".to_string());
                        out.push('Ⓜ');
                    }
                    'l' => {
                        modifier = Some("LMC".to_string());
                        out.push('Ⓛ');
                    }
                    'p' => {
                        modifier = Some("P".to_string());
                        out.push('Ⓟ');
                    }
                    's' => {
                        modifier = Some("RFS".to_string());
                        out.push('Ⓢ');
                    }
                    other => {
                        if let Some((_, sym)) = map_gdt_char_symbol(other) {
                            out.push_str(sym);
                        } else {
                            out.push(other);
                        }
                    }
                }
            }
            decoded.push_str(&out);
        }
        decoded.push_str(&raw[last..]);
        decoded
    };

    // Decode only after splitting the frame and expanding its GDT font runs.
    // An escaped bar is a literal datum, and a decoded percent is not a new command.
    let decoded = if decoded.contains(['%', '\\']) {
        ctx.decode_gdt_cell(&decoded)
    } else {
        decoded
    };
    if decoded.contains(['⌀', 'Ø', 'Φ']) {
        diameter = true;
    }
    if modifier.is_none() {
        if decoded.contains('Ⓜ') {
            modifier = Some("MMC".to_string());
        } else if decoded.contains('Ⓛ') {
            modifier = Some("LMC".to_string());
        } else if decoded.contains('Ⓟ') {
            modifier = Some("P".to_string());
        }
    }
    (decoded, diameter, modifier)
}

/// Parse an AutoCAD `TOLERANCE` feature control frame string (`{\Fgdt;j}%%v{\Fgdt;n}0.05{\Fgdt;m}%%vA%%vB%%vC^J...`).
pub fn parse_gdt_tolerance_text(raw: &str) -> Vec<GdtRow> {
    parse_gdt_tolerance_with_ctx(&DocDecodeCtx::default_western(), raw)
}

/// Decode value and datum cells using the owning drawing's code page.
pub fn parse_gdt_tolerance_with_ctx(ctx: &DocDecodeCtx, raw: &str) -> Vec<GdtRow> {
    let mut rows: Vec<GdtRow> = Vec::new();
    let normalized = raw.replace("^J", "\n").replace("\\P", "\n");
    for line in normalized.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = if line.contains("%%v") || line.contains("%%V") {
            line.split("%%v")
                .flat_map(|p| p.split("%%V"))
                .collect()
        } else if line.contains('|') {
            line.split('|').collect()
        } else {
            vec![line]
        };
        if parts.is_empty() {
            continue;
        }

        let first = parts[0].trim();
        let mut char_hit: Option<(&'static str, &'static str)> = None;
        if let Some((_, _, inner)) = next_gdt_span(first, 0) {
            if let Some(ch) = inner.chars().next() {
                char_hit = map_gdt_char_symbol(ch);
            }
        }
        if char_hit.is_none() {
            for ch in first.chars() {
                if let Some(hit) = map_gdt_char_symbol(ch) {
                    if !ch.is_ascii_alphabetic() {
                        char_hit = Some(hit);
                        break;
                    }
                }
            }
        }
        // Composite Feature Control Frame: a continuation row starts with an empty characteristic
        // compartment (e.g. `%%v%%c0.05%%vA`) and inherits the geometric characteristic from row 1.
        let (characteristic, symbol) = match (char_hit, first.is_empty(), rows.last()) {
            (Some(hit), _, _) => (hit.0.to_string(), hit.1.to_string()),
            (None, true, Some(prev)) => (prev.characteristic.clone(), prev.symbol.clone()),
            _ => continue,
        };

        let tol_raw = parts.get(1).copied().unwrap_or("").trim();
        let (tol_decoded, diameter_zone, material_modifier) = decode_gdt_modifiers(ctx, tol_raw);
        // Only parse a single numeric tolerance token (with optional leading diameter symbol and
        // trailing material modifier). Compound per-unit tolerances like `0.01/100` MUST return
        // `None` rather than concatenating digits into `0.011` (#5.7).
        let tol_num: Option<f64> = {
            let mut s = tol_decoded.trim();
            loop {
                let t = s.trim_start();
                let next = t
                    .strip_prefix("S⌀")
                    .or_else(|| t.strip_prefix("SØ"))
                    .or_else(|| t.strip_prefix("SΦ"))
                    .or_else(|| t.strip_prefix('⌀'))
                    .or_else(|| t.strip_prefix('Ø'))
                    .or_else(|| t.strip_prefix('ø'))
                    .or_else(|| t.strip_prefix('Φ'))
                    .or_else(|| t.strip_prefix('φ'));
                match next {
                    Some(rest) => s = rest.trim_start(),
                    None => break,
                }
            }
            loop {
                let trimmed = s.trim_end();
                let next = trimmed
                    .strip_suffix('Ⓜ')
                    .or_else(|| trimmed.strip_suffix('Ⓛ'))
                    .or_else(|| trimmed.strip_suffix('Ⓢ'))
                    .or_else(|| trimmed.strip_suffix('Ⓟ'))
                    .or_else(|| trimmed.strip_suffix('Ⓕ'))
                    .or_else(|| trimmed.strip_suffix("(M)"))
                    .or_else(|| trimmed.strip_suffix("(L)"))
                    .or_else(|| trimmed.strip_suffix("(S)"));
                match next {
                    Some(rest) => s = rest.trim_end(),
                    None => break,
                }
            }
            let normalized_num = s.trim().replace(',', ".");
            if !normalized_num.is_empty()
                && normalized_num
                    .bytes()
                    .all(|b| b.is_ascii_digit() || b == b'.' || b == b'+')
                && normalized_num.bytes().filter(|&b| b == b'.').count() <= 1
            {
                normalized_num.parse::<f64>().ok().filter(|v| v.is_finite())
            } else {
                None
            }
        };

        let mut datums = Vec::new();
        for &d_part in parts.iter().skip(2) {
            let (d_dec, _, _) = decode_gdt_modifiers(ctx, d_part.trim());
            let clean = d_dec.trim();
            if !clean.is_empty() {
                datums.push(clean.to_string());
            }
        }

        rows.push(GdtRow {
            characteristic,
            symbol,
            diameter_zone,
            tolerance_value: tol_num,
            raw_tolerance: tol_decoded.trim().to_string(),
            material_modifier,
            datums,
        });
    }
    rows
}


/// Compare physical anchors before rounding coordinates for presentation.
pub fn anchor_order(
    (ax, ay, ah): (f64, f64, &str),
    (bx, by, bh): (f64, f64, &str),
) -> std::cmp::Ordering {
    by.total_cmp(&ay).then_with(|| ax.total_cmp(&bx)).then_with(|| ah.cmp(bh))
}

pub fn tolerance_display(ctx: &crate::decode_ctx::DocDecodeCtx, raw: &str) -> String {
    let rows = parse_gdt_tolerance_with_ctx(ctx, raw);
    let txt = if !rows.is_empty() {
        rows.iter()
            .map(|r| {
                if r.datums.is_empty() {
                    format!("{} {}", r.symbol, r.raw_tolerance)
                } else {
                    format!("{} {} | {}", r.symbol, r.raw_tolerance, r.datums.join(" | "))
                }
            })
            .collect::<Vec<_>>()
            .join(" / ")
    } else {
        ctx.strip_mtext(
            &raw.replace("%%v", " | ").replace("^J", " / "),
            "",
        )
    };
    txt.trim().to_string()
}

#[cfg(test)]
mod dimension_chain_tests {
    use super::*;

    fn dimension_entity() -> DecodedCustomEntity {
        DecodedCustomEntity {
            handle: "1".to_string(),
            dxf_class: "TCH_DIMENSION2".to_string(),
            kind: CustomEntityKind::Dimension,
            layer: "DIM".to_string(),
            has_proxy_graphics: false,
            decoded_from: "test",
            experimental_heuristic: false,
            start: Some([1000.0, 2000.0]),
            end: None,
            center: None,
            width: None,
            height: None,
            thickness: None,
            rotation_deg: None,
            label: None,
            properties: Default::default(),
            text_items: Vec::new(),
            points: Vec::new(),
            direction_rad: Some(0.0),
            dimline_offset: Some(-500.0),
            measurements: vec![1350.0, 1189.74],
            measurement_labels: Vec::new(),
            object_scale: None,
            object_scale_source: None,
            dimline_offset_unavailable_reason: None,
            detail_polylines: Vec::new(),
            extra_texts: Vec::new(),
            dimension_run_unavailable_reason: None,
        }
    }

    #[test]
    fn test_dimension_chain_geometry_conversion() {
        let chain = dimension_entity().dimension_chain().expect("chain converts");
        // Direction zero advances along +x; negative offset places the
        // dimension line at y - 500 (right of the run).
        assert_eq!(chain.measured.len(), 3);
        assert_eq!(chain.measured[2], [1000.0 + 1350.0 + 1189.74, 2000.0]);
        assert!((chain.dimline[0][1] - (2000.0 - 500.0)).abs() < 1e-9);
        assert_eq!(chain.labels.len(), 2);
        assert_eq!(chain.labels[0].1, "1350");
        assert_eq!(chain.labels[1].1, "1189.74");
        // Label midpoint sits on the dimension line midway through segment two.
        let expect_x = (chain.dimline[1][0] + chain.dimline[2][0]) / 2.0;
        assert!((chain.labels[1].0[0] - expect_x).abs() < 1e-9);
        assert!(!chain.degraded);
    }

    #[test]
    fn test_dimension_chain_feeds_bbox() {
        let ent = dimension_entity();
        let (x0, y0, x1, y1) = ent.bbox_2d().expect("bbox exists");
        assert!(x0 <= 1000.0 && y0 <= 1500.0);
        assert!(x1 >= 1000.0 + 1350.0 + 1189.74 && y1 >= 2000.0);
        let chain = ent.dimension_chain().expect("chain converts");
        assert!(!chain.degraded);
    }

    #[test]
    fn test_format_dimension_label_precision() {
        assert_eq!(format_dimension_label(1350.0), "1350");
        assert_eq!(format_dimension_label(1189.74), "1189.74");
        assert_eq!(format_dimension_label(0.45), "0.45");
        assert_eq!(format_dimension_label(2500.50), "2500.5");
    }

    #[test]
    fn test_dimension_chain_missing_offset_is_degraded() {
        let mut ent = dimension_entity();
        ent.dimline_offset = None;
        let chain = ent.dimension_chain().expect("missing offset still converts");
        assert!(chain.degraded);
        assert_eq!(chain.dimline, chain.measured);
        assert_eq!(chain.labels.len(), 2);
    }

    #[test]
    fn test_dimension_chain_nonfinite_offset_rejected() {
        let mut ent = dimension_entity();
        ent.dimline_offset = Some(f64::NAN);
        assert!(ent.dimension_chain().is_none());
    }

    #[test]
    fn test_dimension_chain_override_labels_when_counts_match() {
        let mut ent = dimension_entity();
        ent.measurement_labels = vec!["200".to_string(), "300".to_string()];
        let chain = ent.dimension_chain().expect("chain converts");
        assert_eq!(chain.labels[0].1, "200");
        assert_eq!(chain.labels[1].1, "300");
        assert_eq!(ent.measurements, vec![1350.0, 1189.74]);
    }

    #[test]
    fn test_dimension_chain_override_labels_ignored_on_count_mismatch() {
        let mut ent = dimension_entity();
        ent.measurement_labels = vec!["200".to_string()];
        let chain = ent.dimension_chain().expect("chain converts");
        assert_eq!(chain.labels[0].1, "1350");
        assert_eq!(chain.labels[1].1, "1189.74");
    }

    #[test]
    fn test_dimension_chain_label_height() {
        let mut ent = dimension_entity();
        ent.height = Some(300.0);
        assert_eq!(ent.dimension_chain().unwrap().label_height, Some(300.0));
        for h in [None, Some(0.0), Some(f64::NAN)] {
            ent.height = h;
            assert_eq!(ent.dimension_chain().unwrap().label_height, None);
        }
    }

    #[test]
    fn test_dimension_chain_degraded_bbox_is_measured_extent() {
        let mut ent = dimension_entity();
        ent.dimline_offset = None;
        let [x0, y] = ent.start.unwrap();
        let mut xe = x0;
        for s in &ent.measurements {
            xe += s;
        }
        let (bx0, by0, bx1, by1) = ent.bbox_2d().expect("bbox exists");
        for (a, b) in [(bx0, x0), (by0, y), (bx1, xe), (by1, y)] {
            assert!((a - b).abs() <= 1e-9, "{a} != {b}");
        }
    }

    #[test]
    fn test_dimension_chain_serialization_omits_empty_labels() {
        let v = serde_json::to_value(&dimension_entity()).expect("serializes");
        assert!(v.get("measurement_labels").is_none());
    }

    #[test]
    fn test_dimension_chain_blank_override_label_falls_back() {
        for labels in [
            vec!["200".to_string(), "  ".to_string()],
            vec!["".to_string(), "300".to_string()],
        ] {
            let mut ent = dimension_entity();
            ent.measurement_labels = labels;
            let chain = ent.dimension_chain().expect("chain converts");
            assert_eq!(chain.labels[0].1, "1350");
            assert_eq!(chain.labels[1].1, "1189.74");
        }
    }

    #[test]
    fn test_dimension_chain_nonfinite_geometry_rejected() {
        // (start, dimline offset, measurements): each case has finite inputs
        // whose derived geometry overflows.
        let cases = [
            // Measured point overflows.
            ([1e308, 0.0], Some(-500.0), vec![1e308]),
            // Dimension-line point overflows.
            ([0.0, 1e308], Some(1e308), vec![1.0]),
            // Points stay finite; the label midpoint sum overflows.
            ([1.5e308, 0.0], Some(0.0), vec![1.0]),
        ];
        for (start, offset, measurements) in cases {
            let mut ent = dimension_entity();
            ent.start = Some(start);
            ent.direction_rad = Some(0.0);
            ent.dimline_offset = offset;
            ent.measurements = measurements;
            assert!(ent.dimension_chain().is_none(), "start {start:?}, offset {offset:?}");
            if let Some((x0, y0, x1, y1)) = ent.bbox_2d() {
                assert!([x0, y0, x1, y1].iter().all(|v| v.is_finite()));
            }
        }
    }

    #[test]
    fn test_dimension_chain_serialization_omits_unset_typed_fields() {
        let v = serde_json::to_value(&dimension_entity()).expect("serializes");
        for key in [
            "object_scale",
            "object_scale_source",
            "dimline_offset_unavailable_reason",
            "dimension_run_unavailable_reason",
        ] {
            assert!(v.get(key).is_none(), "{key} must be omitted when unset");
        }
        let mut ent = dimension_entity();
        ent.dimension_run_unavailable_reason = Some("not_found".into());
        let v = serde_json::to_value(&ent).expect("serializes");
        assert_eq!(v["dimension_run_unavailable_reason"], "not_found");
    }
}
