//! B1: L0 -> L1 Custom Object Enabler Plugin Trait (`CustomObjectEnabler`).
//!
//! Analogous to AutoCAD ObjectDBX (`.dbx`), an object enabler translates
//! proprietary or vertical CAD custom entities (e.g. TArch `TCH_*`, Civil 3D
//! `AECC_*`, AutoCAD Architecture `AEC_*`) into canonical 2D primitives plus
//! structured semantic properties before entering the geometry kernel.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Canonical 2D geometry primitive emitted by a [`CustomObjectEnabler`] or carried
/// as pre-cached proxy graphics on a [`CustomEntityRawView`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CanonicalPrimitiveDto {
    Line {
        start: [f64; 2],
        end: [f64; 2],
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layer: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        aci_color: Option<i16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lineweight_mm: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        linetype: Option<String>,
    },
    Polyline2D {
        points: Vec<[f64; 2]>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        bulges: Vec<f64>,
        #[serde(default)]
        closed: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layer: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        aci_color: Option<i16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lineweight_mm: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        linetype: Option<String>,
    },
    Arc {
        center: [f64; 2],
        radius: f64,
        start_angle_rad: f64,
        end_angle_rad: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layer: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        aci_color: Option<i16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lineweight_mm: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        linetype: Option<String>,
    },
    Circle {
        center: [f64; 2],
        radius: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layer: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        aci_color: Option<i16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lineweight_mm: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        linetype: Option<String>,
    },
    Ellipse {
        center: [f64; 2],
        major_axis: [f64; 2],
        minor_ratio: f64,
        start_param: f64,
        end_param: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layer: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        aci_color: Option<i16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lineweight_mm: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        linetype: Option<String>,
    },
    Text {
        position: [f64; 2],
        content: String,
        height: f64,
        #[serde(default)]
        rotation_rad: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layer: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        aci_color: Option<i16>,
    },
    Point {
        position: [f64; 2],
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layer: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        aci_color: Option<i16>,
    },
    Hatch {
        loops: Vec<Vec<[f64; 2]>>,
        pattern_name: String,
        #[serde(default)]
        solid: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layer: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        aci_color: Option<i16>,
    },
}

/// Read-only raw view of a custom / unknown CAD entity handed to a [`CustomObjectEnabler`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CustomEntityRawView {
    pub handle: u64,
    pub dxf_name: String,
    pub cpp_class_name: String,
    pub layer: String,
    #[serde(default)]
    pub raw_graphics_primitives: Vec<CanonicalPrimitiveDto>,
    #[serde(default)]
    pub xdata: BTreeMap<String, Vec<Value>>,
    #[serde(default)]
    pub raw_bytes: Vec<u8>,
    /// Raw DXF group codes when the host format carries them (DXF-saved custom
    /// objects or proxy entity data); empty for binary-only payloads.
    #[serde(default)]
    pub dxf_codes: Vec<(i32, String)>,
    /// The host document's `$DIMSCALE`; annotation payloads store some fields in
    /// paper units that only convert with the drawing's own scale.
    #[serde(default)]
    pub dim_scale: Option<f64>,
    /// The entity's space ownership mode (0/2 model or block, 1 paper) as recorded
    /// by the host object; paper entities annotate at scale 1.
    #[serde(default)]
    pub entity_mode: Option<u8>,
    /// Source DWG format version (e.g. `"AC1027"`) when `raw_bytes` comes from a DWG record.
    #[serde(default)]
    pub dwg_source_version: Option<String>,
    /// Bit offset of the entity's handle stream inside `raw_bytes`, used for DWG record framing.
    #[serde(default)]
    pub dwg_handle_bits: i64,
}

/// Standardized domain-agnostic key in [`EnablerOutput::semantic_props`] used by
/// custom object enablers to carry their structured decoded record for kernel hydration.
pub const ENABLER_RICH_RECORD_KEY: &str = "decoded_record";

/// Deterministic decoded output returned by a [`CustomObjectEnabler`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct EnablerOutput {
    #[serde(default)]
    pub primitives: Vec<CanonicalPrimitiveDto>,
    #[serde(default)]
    pub semantic_props: BTreeMap<String, Value>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Result of an in-process zero-copy [`CustomObjectEnabler::decode_rich_entity`] call.
pub enum RichDecodeOutcome {
    /// Enabler does not implement the native in-process fast path; fall back to `decode_entity`.
    Unsupported,
    /// Enabler ran its native decoder and produced no structured record (do not re-decode).
    Empty,
    /// Native decoded record returned without JSON serialization or cloning.
    Decoded(Box<dyn std::any::Any + Send + Sync>),
}

/// Compile-time zero-copy ObjectDBX-equivalent plugin trait for decoding custom CAD classes.
pub trait CustomObjectEnabler: Send + Sync {
    /// Unique stable identifier for this enabler (e.g. `"enabler-tarch"`, `"enabler-aec"`).
    fn id(&self) -> &'static str;

    /// Returns `true` when this enabler handles the given DXF entity name / C++ class name pair.
    fn matches_dxf_class(&self, dxf_name: &str, cpp_class_name: &str) -> bool;

    /// Decode a raw custom entity into canonical 2D primitives and structured semantic properties.
    fn decode_entity(&self, raw: &CustomEntityRawView) -> EnablerOutput;

    /// Optional zero-copy in-process fast path returning the enabler's native decoded record
    /// so in-process kernel callers avoid serializing, cloning, and deserializing it via JSON
    /// inside [`EnablerOutput::semantic_props`].
    fn decode_rich_entity(&self, _raw: &CustomEntityRawView) -> RichDecodeOutcome {
        RichDecodeOutcome::Unsupported
    }
}

/// Result record emitted for each item processed by [`EnablerRegistry::decode_batch`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatchDecodeRecord {
    pub handle: u64,
    pub dxf_name: String,
    pub cpp_class_name: String,
    pub enabler_id: Option<String>,
    /// All registered enablers whose `matches_dxf_class` returned `true`, in deterministic
    /// registration precedence order (the first entry wins when multiple enablers overlap).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matched_enabler_ids: Vec<String>,
    pub output: EnablerOutput,
}

/// Deterministic registry managing registered [`CustomObjectEnabler`] plugins.
///
/// Lookup order follows exact registration order (re-registering an enabler with an
/// already-present `id()` replaces it in place so precedence stays deterministic).
#[derive(Default)]
pub struct EnablerRegistry {
    enablers: Vec<Box<dyn CustomObjectEnabler>>,
}

impl EnablerRegistry {
    pub fn new() -> Self {
        Self {
            enablers: Vec::new(),
        }
    }

    /// Register a custom object enabler deterministically.
    /// If an enabler with the same `id()` already exists, it is replaced in-place.
    pub fn register<E>(&mut self, enabler: E)
    where
        E: CustomObjectEnabler + 'static,
    {
        self.register_boxed(Box::new(enabler));
    }

    /// Register a boxed custom object enabler deterministically.
    pub fn register_boxed(&mut self, enabler: Box<dyn CustomObjectEnabler>) {
        let id = enabler.id();
        if let Some(slot) = self.enablers.iter_mut().find(|existing| existing.id() == id) {
            *slot = enabler;
        } else {
            self.enablers.push(enabler);
        }
    }

    /// Number of registered enablers.
    pub fn len(&self) -> usize {
        self.enablers.len()
    }

    /// Returns `true` if no enablers are registered.
    pub fn is_empty(&self) -> bool {
        self.enablers.is_empty()
    }

    /// Deterministic ordered list of registered enabler IDs.
    pub fn ids(&self) -> Vec<&'static str> {
        self.enablers.iter().map(|e| e.id()).collect()
    }

    /// Find the first matching enabler for `(dxf_name, cpp_class_name)`.
    pub fn lookup(&self, dxf_name: &str, cpp_class_name: &str) -> Option<&dyn CustomObjectEnabler> {
        self.enablers
            .iter()
            .find(|e| e.matches_dxf_class(dxf_name, cpp_class_name))
            .map(|e| e.as_ref())
    }

    /// Find all matching enabler IDs for `(dxf_name, cpp_class_name)` in deterministic
    /// registration precedence order.
    pub fn lookup_all(&self, dxf_name: &str, cpp_class_name: &str) -> Vec<&'static str> {
        self.enablers
            .iter()
            .filter(|e| e.matches_dxf_class(dxf_name, cpp_class_name))
            .map(|e| e.id())
            .collect()
    }

    /// Decode a single entity using the first matching enabler, recording any overlapping
    /// matches explicitly, or fall back to its proxy graphics primitives with an explicit
    /// diagnostic warning if unmatched.
    pub fn decode_entity(&self, raw: &CustomEntityRawView) -> BatchDecodeRecord {
        let matched: Vec<&dyn CustomObjectEnabler> = self
            .enablers
            .iter()
            .filter(|e| e.matches_dxf_class(&raw.dxf_name, &raw.cpp_class_name))
            .map(|e| e.as_ref())
            .collect();
        if let Some(&winner) = matched.first() {
            let matched_ids: Vec<String> = matched.iter().map(|e| e.id().to_string()).collect();
            let mut output = winner.decode_entity(raw);
            if matched_ids.len() > 1 {
                output.warnings.push(format!(
                    "Overlapping CustomObjectEnablers matched ({}, {}): [{}]; selected '{}' by registration precedence (handle={:#x})",
                    raw.dxf_name,
                    raw.cpp_class_name,
                    matched_ids.join(", "),
                    winner.id(),
                    raw.handle
                ));
            }
            BatchDecodeRecord {
                handle: raw.handle,
                dxf_name: raw.dxf_name.clone(),
                cpp_class_name: raw.cpp_class_name.clone(),
                enabler_id: Some(winner.id().to_string()),
                matched_enabler_ids: matched_ids,
                output,
            }
        } else {
            let mut warnings = Vec::new();
            if raw.raw_graphics_primitives.is_empty() {
                warnings.push(format!(
                    "No CustomObjectEnabler matched ({}, {}) and no proxy graphics present (handle={:#x})",
                    raw.dxf_name, raw.cpp_class_name, raw.handle
                ));
            } else {
                warnings.push(format!(
                    "No CustomObjectEnabler matched ({}, {}); fell back to {} raw proxy primitives (handle={:#x})",
                    raw.dxf_name,
                    raw.cpp_class_name,
                    raw.raw_graphics_primitives.len(),
                    raw.handle
                ));
            }
            BatchDecodeRecord {
                handle: raw.handle,
                dxf_name: raw.dxf_name.clone(),
                cpp_class_name: raw.cpp_class_name.clone(),
                enabler_id: None,
                matched_enabler_ids: Vec::new(),
                output: EnablerOutput {
                    primitives: raw.raw_graphics_primitives.clone(),
                    semantic_props: BTreeMap::new(),
                    warnings,
                },
            }
        }
    }

    /// Deterministically decode a batch of custom entities in input order.
    pub fn decode_batch(&self, entities: &[CustomEntityRawView]) -> Vec<BatchDecodeRecord> {
        entities.iter().map(|e| self.decode_entity(e)).collect()
    }
}
