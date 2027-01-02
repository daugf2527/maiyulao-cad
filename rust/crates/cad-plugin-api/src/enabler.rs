//! B1: L0 -> L1 Custom Object Enabler Plugin Trait (`CustomObjectEnabler`).
//!
//! Analogous to AutoCAD ObjectDBX (`.dbx`), an object enabler translates
//! proprietary or vertical CAD custom entities (e.g. TArch `TCH_*`, Civil 3D
//! `AECC_*`, AutoCAD Architecture `AEC_*`) into canonical 2D primitives plus
//! structured semantic properties before entering the geometry kernel.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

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
    /// Drawing units per millimetre of the host document, derived from its `$INSUNITS`
    /// (`1.0` for millimetre drawings, `0.001` for metre drawings; see
    /// [`crate::rule_pack::mm_to_drawing_units_from_insunits`]). Decoders whose length windows
    /// are written in millimetres convert them with this factor. `None` when the host does not
    /// know the units (unknown or unitless `$INSUNITS`): decoders then keep the millimetre
    /// assumption, exactly as the document-level report path does for such drawings.
    #[serde(default)]
    pub unit_scale: Option<f64>,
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

/// Typed value for an extracted dynamic block parameter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum DynamicParamValue {
    Real(f64),
    Bool(bool),
    Integer(i64),
    Text(String),
    Point([f64; 2]),
    Handle(String),
    None,
}

impl DynamicParamValue {
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Real(v) => Some(*v),
            Self::Integer(v) => Some(*v as f64),
            Self::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
            Self::Text(s) => s.trim().parse::<f64>().ok(),
            _ => None,
        }
    }

    pub fn as_text(&self) -> Option<String> {
        match self {
            Self::Text(s) => Some(s.clone()),
            Self::Real(v) => Some(format_canonical_float(*v)),
            Self::Integer(v) => Some(v.to_string()),
            Self::Bool(b) => Some(if *b { "1".to_string() } else { "0".to_string() }),
            Self::Handle(h) => Some(h.clone()),
            Self::Point([x, y]) => Some(format!(
                "{},{}",
                format_canonical_float(*x),
                format_canonical_float(*y)
            )),
            Self::None => None,
        }
    }

    pub fn canonical_key(&self) -> String {
        match self {
            Self::Real(v) => format_canonical_float(*v),
            Self::Bool(b) => b.to_string(),
            Self::Integer(v) => v.to_string(),
            Self::Text(s) => s.clone(),
            Self::Point([x, y]) => format!(
                "[{},{}]",
                format_canonical_float(*x),
                format_canonical_float(*y)
            ),
            Self::Handle(h) => h.clone(),
            Self::None => "none".to_string(),
        }
    }
}

/// Resolution record for a `BlockLookupParameter` or `BlockPropertiesTable` match.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DynamicLookupMatch {
    pub parameter_name: String,
    pub resolved_value: String,
    pub matched_row_index: usize,
    pub matched_from_table: bool,
    pub source: String,
}

/// Full dynamic block metadata extracted for a single `INSERT` entity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DynamicBlockInstanceInfo {
    pub insert_handle: String,
    pub raw_block_name: String,
    pub canonical_block_name: String,
    pub definition_handle: Option<String>,
    pub is_dynamic: bool,
    pub has_purge_preventer: bool,
    pub visibility_state: Option<String>,
    pub available_visibility_states: Vec<String>,
    pub parameters: BTreeMap<String, DynamicParamValue>,
    /// Names in `parameters` whose value is a point parameter's grip coordinate.
    /// A grip position says where the grip sits on this instance, not what size
    /// the instance is, so BOM variant grouping leaves these keys out. Recorded at
    /// extraction from the definition's parameter objects, so grouping needs only
    /// the instances and every grouping path draws the same line.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub point_grip_parameters: BTreeSet<String>,
    pub lookup_matches: Vec<DynamicLookupMatch>,
    pub attributes: BTreeMap<String, String>,
}

/// BOM variant aggregated by `(canonical_block_name, visibility_state, key_dimensional_params)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DynamicBomVariant {
    pub canonical_block_name: String,
    pub visibility_state: Option<String>,
    pub key_dimensional_params: BTreeMap<String, DynamicParamValue>,
    pub variant_signature: String,
    pub count: usize,
    pub insert_handles: Vec<String>,
    /// Placement-scoped callers only: the scene `insert_handle_path` of each counted placement,
    /// index-aligned with `insert_handles`. Nested or MINSERT placements share their source
    /// INSERT handle; the path names which outer INSERT or MINSERT cell each one came through.
    /// Empty (and omitted) for source-level grouping, which counts INSERT entities rather than
    /// expanded placements.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub insert_handle_paths: Vec<Vec<String>>,
    /// Placement-scoped callers only: the scene `space` of each counted placement, index-aligned
    /// with `insert_handles` (`Model`, a layout name, or `LAYOUT:VP<id>` for a viewport). One
    /// Model placement seen through several viewports, or listed for Model and a viewport, keeps
    /// the same path, so a placement is identified by `(space, path)`: the same pair the
    /// `--instances` rows report. Empty (and omitted) for source-level grouping.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub insert_spaces: Vec<String>,
}

fn format_canonical_float(v: f64) -> String {
    let rounded = (v * 10_000.0).round() / 10_000.0;
    if (rounded - rounded.round()).abs() < 1e-9 {
        format!("{}", rounded.round() as i64)
    } else {
        let s = format!("{rounded:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}
