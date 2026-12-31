//! Domain-agnostic host plugin bus decoupling core kernel, response envelopes,
//! CLI/MCP dispatch, and PyO3 bindings from vertical industry plugins (`rust/plugins/domains/`).
//!
//! When the `domain-packs` feature is compiled in, `domains::install_plugin_host()`
//! registers all built-in AEC, TArch, MCAD, room-takeoff, and project-consistency
//! callbacks once during process bootstrap. When built without `domain-packs`
//! (`--no-default-features --features cli-core`), the host remains cleanly usable
//! with empty/degraded defaults and zero vertical plugin code compiled in.

use std::any::Any;
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use acadrust::CadDocument;
use cad_plugin_api::{AnalyzerRegistry, EnablerRegistry, RulePack, SymbolTakeoffRules};
use serde::Serialize;
use serde_json::{json, Map, Value};

use crate::error_classify::CadError;
use crate::project_audit::SheetTitleCandidate;
use crate::response_envelope::MeasureRoomsBody;
use crate::scene_ir::NormalizedScene;
use crate::InspectOutput;

/// Strongly-typed summary of an extracted spatial coordinate grid, serialized under
/// `"axis_grid_summary"` without intermediate JSON DOM construction.
#[derive(Debug, Clone, Serialize)]
pub struct AxisGridSummary {
    pub x_axes: usize,
    pub y_axes: usize,
    pub intersections: usize,
}

/// Preserves caller layout order when serializing per-layout grid summaries.
#[derive(Debug, Clone, Default)]
pub struct OrderedLayoutAxisSummaries(pub Vec<(String, AxisGridSummary)>);

impl Serialize for OrderedLayoutAxisSummaries {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (layout, summary) in &self.0 {
            map.serialize_entry(layout, summary)?;
        }
        map.end()
    }
}

/// Strongly-typed multi-layout `"axis_grid_summary"` payload for `--layout all`.
#[derive(Debug, Clone, Serialize)]
pub struct MultiLayoutAxisGridSummary {
    pub x_axes: usize,
    pub y_axes: usize,
    pub intersections: usize,
    pub by_layout: OrderedLayoutAxisSummaries,
}

/// Domain-agnostic spatial point locator implemented by vertical axis-grid plugins.
pub trait SpatialPointLocator: Send + Sync {
    fn has_grid(&self) -> bool;
    fn locate_point_desc(&self, x: f64, y: f64) -> Option<String>;
    fn summary(&self) -> AxisGridSummary;
    fn clone_box(&self) -> Box<dyn SpatialPointLocator>;
}

pub type BoxedPointLocator = Box<dyn SpatialPointLocator>;

impl Clone for BoxedPointLocator {
    fn clone(&self) -> Self {
        self.clone_box()
    }
}

/// Spatial coordinate extractor for strongly-typed items eligible for `axis_location` tagging.
pub trait HasAxisPoint {
    fn axis_point(&self) -> Option<(f64, f64)>;
}

impl HasAxisPoint for crate::topology::DimAnomaly {
    #[inline]
    fn axis_point(&self) -> Option<(f64, f64)> {
        Some((self.x, self.y))
    }
}

impl HasAxisPoint for crate::dim_audit::DimAnchorAnomaly {
    #[inline]
    fn axis_point(&self) -> Option<(f64, f64)> {
        Some((self.x, self.y))
    }
}

impl HasAxisPoint for crate::dim_audit::DimChainAnomaly {
    #[inline]
    fn axis_point(&self) -> Option<(f64, f64)> {
        Some((self.x, self.y))
    }
}

impl HasAxisPoint for crate::topology::DiffItem {
    #[inline]
    fn axis_point(&self) -> Option<(f64, f64)> {
        Some((
            0.5 * (self.bbox[0] + self.bbox[2]),
            0.5 * (self.bbox[1] + self.bbox[3]),
        ))
    }
}

impl HasAxisPoint for crate::scene_ir::QueryEntity<'_> {
    #[inline]
    fn axis_point(&self) -> Option<(f64, f64)> {
        Some((
            0.5 * (self.entity.bbox[0] + self.entity.bbox[2]),
            0.5 * (self.entity.bbox[1] + self.entity.bbox[3]),
        ))
    }
}

impl HasAxisPoint for crate::scene_ir::BlockInstanceRow {
    #[inline]
    fn axis_point(&self) -> Option<(f64, f64)> {
        Some((self.x, self.y))
    }
}

impl HasAxisPoint for crate::scene_ir::InstanceRow<'_> {
    #[inline]
    fn axis_point(&self) -> Option<(f64, f64)> {
        Some((self.x, self.y))
    }
}

impl HasAxisPoint for crate::symbol_match::SymbolMatchItem {
    #[inline]
    fn axis_point(&self) -> Option<(f64, f64)> {
        Some((self.center[0], self.center[1]))
    }
}

/// Strongly-typed item wrapper appending optional `axis_location` at serialization time
/// without converting the item into a mutable `serde_json::Value` DOM.
#[derive(Serialize)]
pub struct WithAxisLocation<'a, T: Serialize> {
    #[serde(flatten)]
    pub item: &'a T,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub axis_location: Option<String>,
}

/// Zero-copy slice when no locator is active, or strongly-typed `axis_location`-annotated view.
#[derive(Serialize)]
#[serde(untagged)]
pub enum AxisAnnotatedSlice<'a, T: Serialize> {
    Plain(&'a [T]),
    Annotated(Vec<WithAxisLocation<'a, T>>),
}

impl<'a, T: Serialize + HasAxisPoint> AxisAnnotatedSlice<'a, T> {
    pub fn from_slice(items: &'a [T], locator: Option<&dyn SpatialPointLocator>) -> Self {
        match locator.filter(|g| g.has_grid()) {
            Some(g) => Self::Annotated(locate_items_with_locator(items, g)),
            None => Self::Plain(items),
        }
    }
}

/// Build strongly-typed [`WithAxisLocation`] wrappers for a slice against a locator.
pub fn locate_items_with_locator<'a, T: Serialize + HasAxisPoint>(
    items: &'a [T],
    locator: &dyn SpatialPointLocator,
) -> Vec<WithAxisLocation<'a, T>> {
    let has_grid = locator.has_grid();
    items
        .iter()
        .map(|item| {
            let axis_location = if has_grid {
                item.axis_point()
                    .and_then(|(x, y)| locator.locate_point_desc(x, y))
            } else {
                None
            };
            WithAxisLocation {
                item,
                axis_location,
            }
        })
        .collect()
}

/// Flattened vertical-domain audit section (`aec` and/or `mcad`), preserving exact key order.
#[derive(Debug, Default, Clone, Serialize)]
pub struct AuditDomainPayload {
    #[serde(flatten)]
    pub entries: Map<String, Value>,
}

/// Optional filter, explicit rule-pack, and precomputed IR bundle for domain-enriched audits.
#[derive(Default)]
pub struct DomainAuditFilter<'a> {
    pub bbox_filter: Option<[f64; 4]>,
    pub layers: &'a [String],
    pub pack: Option<&'a RulePack>,
    pub precomputed_inspect: Option<&'a InspectOutput>,
    pub precomputed_scene: Option<&'a Arc<NormalizedScene>>,
}

/// Domain-agnostic audit plugin execution result.
#[derive(Default)]
pub struct DomainAuditResult {
    pub payload: AuditDomainPayload,
    pub axis_grid: Option<BoxedPointLocator>,
    pub filtered_axis_grid: Option<BoxedPointLocator>,
    pub door_min_clear_width_mm: Option<f64>,
    pub extra_degraded_reasons: Vec<String>,
}

/// The `measure` scope forwarded to the AEC rebar-mark plugin, so annotation-level rebar marks
/// honour exactly the layer / bbox / visibility filters that the quantity totals use (#1241).
#[derive(Debug, Clone, Copy)]
pub struct RebarMarkScope<'a> {
    /// Lower-case layer names; empty selects every layer.
    pub layer_set: &'a HashSet<String>,
    pub bbox: Option<[f64; 4]>,
    pub include_nonplot: bool,
    pub include_occluded: bool,
}

/// Annotation-level rebar statistics serialized as `measure.rebar_marks` (#1241). Every mark
/// points back to its text entity; no anchorage, lap, span length or tonnage is derived.
#[derive(Debug, Clone, Serialize)]
pub struct RebarMarksReport {
    pub basis: &'static str,
    pub mark_count: usize,
    pub degraded_count: usize,
    pub marks: Vec<RebarMark>,
    #[serde(skip_serializing_if = "Option::is_none")] pub unit_consistency: Option<RebarUnitConsistency>,
}

/// One parsed text entity with its `handle` / `layer` / `bbox` evidence.
#[derive(Debug, Clone, Serialize)]
pub struct RebarMark {
    pub handle: String,
    #[serde(skip_serializing_if = "Vec::is_empty")] pub insert_handle_path: Vec<String>,
    pub layer: String,
    pub bbox: [f64; 4],
    pub raw: String,
    #[serde(skip_serializing_if = "Option::is_none")] pub member: Option<RebarMember>,
    /// Handle of the member header line this continuation line is stacked under.
    #[serde(skip_serializing_if = "Option::is_none")] pub member_handle: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")] pub stirrups: Vec<RebarStirrup>,
    #[serde(skip_serializing_if = "Vec::is_empty")] pub longitudinal: Vec<RebarBarGroup>,
    pub degraded: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")] pub degraded_reasons: Vec<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")] pub unparsed_tokens: Vec<String>,
}

/// Member header such as `KL4(3) 250x400` or `KZ1 600x500`.
#[derive(Debug, Clone, Serialize)]
pub struct RebarMember {
    pub code: String,
    pub kind: &'static str,
    pub family: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")] pub spans: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")] pub cantilever: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")] pub section_mm: Option<[u32; 2]>,
}

/// One bar specification: grade symbol, nominal diameter and nominal mass per metre.
#[derive(Debug, Clone, Serialize)]
pub struct RebarBar {
    pub symbol: String,
    #[serde(skip_serializing_if = "Option::is_none")] pub grade_class: Option<&'static str>,
    pub diameter_mm: u32,
    pub unit_weight_kg_per_m: f64,
}

/// Stirrup specification such as `Φ8@100/200(2)`.
#[derive(Debug, Clone, Serialize)]
pub struct RebarStirrup {
    #[serde(flatten)]
    pub bar: RebarBar,
    #[serde(skip_serializing_if = "Option::is_none")] pub count: Option<u32>,
    pub spacing_mm: u32,
    #[serde(skip_serializing_if = "Option::is_none")] pub spacing_non_dense_mm: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")] pub legs: Option<u32>,
}

/// Longitudinal bar group such as `4Φ22`, `G4Φ12` or `6Φ25 4/2`.
#[derive(Debug, Clone, Serialize)]
pub struct RebarBarGroup {
    #[serde(flatten)]
    pub bar: RebarBar,
    pub count: u32,
    #[serde(skip_serializing_if = "Option::is_none")] pub position: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")] pub role: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")] pub rows: Option<Vec<u32>>,
}

/// `$INSUNITS` checked against drawn column outlines whose annotated `b x h` is in millimetres.
#[derive(Debug, Clone, Serialize)]
pub struct RebarUnitConsistency {
    pub status: &'static str,
    pub header_insunits: i16,
    #[serde(skip_serializing_if = "Option::is_none")] pub header_scale_to_m: Option<f64>,
    pub implied_scale_to_m: f64,
    #[serde(skip_serializing_if = "Option::is_none")] pub implied_unit: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")] pub suggested_length_scale_to_m: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")] pub suggested_area_scale_to_m2: Option<f64>,
    pub evidence_count: usize,
    pub evidence: Vec<RebarUnitEvidence>,
    #[serde(skip_serializing_if = "Option::is_none")] pub message: Option<String>,
}

/// One column mark paired with the drawn outline that reproduces its section.
#[derive(Debug, Clone, Serialize)]
pub struct RebarUnitEvidence {
    pub mark_handle: String,
    pub outline_handle: String,
    pub section_mm: [u32; 2],
    pub drawn_size: [f64; 2],
    pub cad_units_per_mm: f64,
}

/// Typed arguments forwarded to the rooms-takeoff plugin handler.
pub struct MeasureRoomsArgs<'a> {
    pub file: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub layers: &'a [String],
    pub bbox: Option<(f64, f64, f64, f64)>,
    pub include_vertices: bool,
    pub limit: usize,
    pub unit: Option<&'a str>,
    pub scale: Option<f64>,
    pub pack: &'a RulePack,
}

/// Typed arguments forwarded to the overlay-check plugin handler.
pub struct OverlayCheckArgs<'a> {
    pub files: &'a [String],
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub base_layers: &'a [String],
    pub other_layers: &'a [String],
    pub clash_tol: f64,
    pub limit: usize,
    pub pack: Option<&'a RulePack>,
}

/// Opaque project-consistency fact accumulator implemented by the project-consistency plugin.
pub trait ProjectFactsAcc: Send + Sync {
    fn extend_box(&mut self, other: Box<dyn Any + Send + Sync>);
    fn check_json(&self, truncated: bool) -> Value;
    fn as_any_box(self: Box<Self>) -> Box<dyn Any + Send + Sync>;
}

pub type OpaqueProjectFacts = Box<dyn ProjectFactsAcc>;

/// Process-level callback table registered by `domains::install_plugin_host()`.
#[derive(Clone, Copy)]
pub struct DomainPluginHost {
    pub default_enabler_registry: fn() -> EnablerRegistry,
    pub default_domain_analyzer_registry: fn() -> AnalyzerRegistry,
    pub extract_point_locator:
        fn(&str, &str, bool, Option<&RulePack>) -> Result<BoxedPointLocator, CadError>,
    pub compute_audit_domain:
        fn(&str, &str, bool, &str, &DomainAuditFilter<'_>) -> Result<DomainAuditResult, CadError>,
    pub execute_measure_rooms: fn(&MeasureRoomsArgs<'_>) -> Result<MeasureRoomsBody, CadError>,
    pub execute_axes:
        fn(&str, &str, bool, Option<(f64, f64)>, Option<&RulePack>) -> Result<(String, Value), CadError>,
    pub execute_cross_check:
        fn(&str, &str, bool, Option<&RulePack>) -> Result<(String, Value), CadError>,
    pub execute_overlay_check: fn(&OverlayCheckArgs<'_>) -> Result<(String, Value), CadError>,
    pub execute_pmi:
        fn(&str, &str, bool, Option<&RulePack>) -> Result<(String, Value), CadError>,
    pub new_project_facts: fn() -> OpaqueProjectFacts,
    pub collect_member_facts:
        fn(&str, &CadDocument, &InspectOutput, &[SheetTitleCandidate]) -> OpaqueProjectFacts,
    pub measure_rebar_marks: fn(&NormalizedScene, &RebarMarkScope<'_>) -> Option<RebarMarksReport>,
}

static DOMAIN_PLUGIN_HOST: OnceLock<DomainPluginHost> = OnceLock::new();

/// Register the vertical domain plugin host callbacks once during process bootstrap.
pub fn register_domain_plugin_host(host: DomainPluginHost) {
    let _ = DOMAIN_PLUGIN_HOST.set(host);
}

#[inline]
fn plugin_host() -> Option<&'static DomainPluginHost> {
    crate::ensure_domain_hooks_registered();
    DOMAIN_PLUGIN_HOST.get()
}

fn missing_domain_pack(name: &str) -> CadError {
    CadError::unsupported_format_usage(format!(
        "Domain plugin pack '{name}' is not installed in this build (compile with feature 'domain-packs')"
    ))
}

/// Build the production enabler registry (includes TArch when `domain-packs` is enabled).
pub fn default_enabler_registry() -> EnablerRegistry {
    match plugin_host() {
        Some(h) => (h.default_enabler_registry)(),
        None => cad_enablers::default_enabler_registry(),
    }
}

/// Build the production domain analyzer registry (empty when `domain-packs` is disabled).
pub fn default_domain_analyzer_registry() -> AnalyzerRegistry {
    match plugin_host() {
        Some(h) => (h.default_domain_analyzer_registry)(),
        None => AnalyzerRegistry::new(),
    }
}

/// Resolve effective symbol takeoff rules (RulePack override or default rules).
pub fn effective_symbol_takeoff_rules(pack: Option<&RulePack>) -> SymbolTakeoffRules {
    pack.and_then(|p| p.takeoff.symbol_takeoff.clone())
        .unwrap_or_default()
}

/// Extract a spatial point locator (e.g. structural axis grid) for a layout.
pub fn extract_point_locator_with_pack(
    file: &str,
    layout: &str,
    auto_rotate: bool,
    pack: Option<&RulePack>,
) -> Result<BoxedPointLocator, CadError> {
    let h = plugin_host().ok_or_else(|| missing_domain_pack("aec"))?;
    (h.extract_point_locator)(file, layout, auto_rotate, pack)
}

/// Compute domain-specific audit payloads via the registered plugin host.
pub fn compute_audit_domain_payload(
    file: &str,
    layout: &str,
    auto_rotate: bool,
    domain: &str,
    filter: &DomainAuditFilter<'_>,
) -> Result<DomainAuditResult, CadError> {
    let domain_norm = crate::error_classify::validate_domain(domain).map_err(CadError::invalid_args)?;
    match plugin_host() {
        Some(h) => (h.compute_audit_domain)(file, layout, auto_rotate, domain_norm, filter),
        None => match domain_norm {
            "aec" | "mcad" => Err(missing_domain_pack(domain_norm)),
            _ => Ok(DomainAuditResult::default()),
        },
    }
}

/// Execute semantic room takeoff via the registered AEC plugin host.
pub fn execute_measure_rooms(args: &MeasureRoomsArgs<'_>) -> Result<MeasureRoomsBody, CadError> {
    let h = plugin_host().ok_or_else(|| missing_domain_pack("aec"))?;
    (h.execute_measure_rooms)(args)
}

/// Annotation-level rebar marks for a ModelSpace `measure` scope (#1241). `None` when the AEC
/// pack is not compiled in, domain lexicons are ablated, or the scope holds no rebar mark.
pub fn measure_rebar_marks(
    scene: &NormalizedScene,
    scope: &RebarMarkScope<'_>,
) -> Option<RebarMarksReport> {
    plugin_host().and_then(|h| (h.measure_rebar_marks)(scene, scope))
}

/// Execute `axes` via the registered AEC plugin host; returns `(human_summary, json_value)`.
pub fn execute_axes(
    file: &str,
    layout: &str,
    auto_rotate: bool,
    locate: Option<(f64, f64)>,
    pack: Option<&RulePack>,
) -> Result<(String, Value), CadError> {
    let h = plugin_host().ok_or_else(|| missing_domain_pack("aec"))?;
    (h.execute_axes)(file, layout, auto_rotate, locate, pack)
}

/// Execute `cross-check` via the registered AEC plugin host; returns `(human_summary, json_value)`.
pub fn execute_cross_check(
    file: &str,
    layout: &str,
    auto_rotate: bool,
    pack: Option<&RulePack>,
) -> Result<(String, Value), CadError> {
    let h = plugin_host().ok_or_else(|| missing_domain_pack("aec"))?;
    (h.execute_cross_check)(file, layout, auto_rotate, pack)
}

/// Execute `overlay-check` via the registered AEC plugin host; returns `(human_summary, json_value)`.
pub fn execute_overlay_check(args: &OverlayCheckArgs<'_>) -> Result<(String, Value), CadError> {
    let h = plugin_host().ok_or_else(|| missing_domain_pack("aec"))?;
    (h.execute_overlay_check)(args)
}

/// Execute `pmi` via the registered MCAD plugin host; returns `(human_summary, json_value)`.
pub fn execute_pmi(
    file: &str,
    layout: &str,
    auto_rotate: bool,
    pack: Option<&RulePack>,
) -> Result<(String, Value), CadError> {
    let h = plugin_host().ok_or_else(|| missing_domain_pack("mcad"))?;
    (h.execute_pmi)(file, layout, auto_rotate, pack)
}

/// Allocate an empty opaque project-consistency accumulator, if the plugin is installed.
pub fn new_project_facts() -> Option<OpaqueProjectFacts> {
    plugin_host().map(|h| (h.new_project_facts)())
}

/// Collect project-consistency facts for a single loaded sheet member, if installed.
pub fn collect_member_facts(
    rel_path: &str,
    doc: &CadDocument,
    inspect: &InspectOutput,
    candidates: &[SheetTitleCandidate],
) -> Option<OpaqueProjectFacts> {
    plugin_host().map(|h| (h.collect_member_facts)(rel_path, doc, inspect, candidates))
}

fn item_xy(item: &Value) -> Option<(f64, f64)> {
    if let (Some(x), Some(y)) = (
        item.get("x").and_then(Value::as_f64),
        item.get("y").and_then(Value::as_f64),
    ) {
        return Some((x, y));
    }
    if let Some(c) = item.get("center").and_then(Value::as_array) {
        if c.len() >= 2 {
            if let (Some(x), Some(y)) = (c[0].as_f64(), c[1].as_f64()) {
                return Some((x, y));
            }
        }
    }
    for key in ["bbox", "suggested_bbox"] {
        if let Some(bb) = item.get(key).and_then(Value::as_array) {
            if bb.len() == 4 {
                if let (Some(x0), Some(y0), Some(x1), Some(y1)) = (
                    bb[0].as_f64(),
                    bb[1].as_f64(),
                    bb[2].as_f64(),
                    bb[3].as_f64(),
                ) {
                    return Some((0.5 * (x0 + x1), 0.5 * (y0 + y1)));
                }
            }
        }
    }
    None
}

fn annotate_map_arrays<'a>(
    obj: &mut Map<String, Value>,
    keys: &[&str],
    mut resolve: impl FnMut(&Value) -> Option<&'a dyn SpatialPointLocator>,
) {
    for &key in keys {
        if let Some(arr) = obj.get_mut(key).and_then(Value::as_array_mut) {
            for item in arr {
                let Some(locator) = resolve(item) else {
                    continue;
                };
                if !locator.has_grid() {
                    continue;
                }
                if let Some((x, y)) = item_xy(item) {
                    if let Some(desc) = locator.locate_point_desc(x, y) {
                        if let Some(m) = item.as_object_mut() {
                            m.insert("axis_location".into(), Value::String(desc));
                        }
                    }
                }
            }
        }
    }
}

fn push_enrichment_degraded(obj: &mut Map<String, Value>, reason: &str) {
    obj.insert("degraded".into(), Value::Bool(true));
    let entry = obj
        .entry("degraded_reasons".to_string())
        .or_insert_with(|| json!([]));
    if let Some(arr) = entry.as_array_mut() {
        if !arr.iter().any(|v| v.as_str() == Some(reason)) {
            arr.push(Value::String(reason.to_owned()));
        }
    }
}

/// Attach `axis_location` strings onto spatial items in JSON payloads using a locator.
pub fn attach_axis_locations_with_locator(val: &mut Value, locator: &dyn SpatialPointLocator) {
    let Some(obj) = val.as_object_mut() else {
        return;
    };
    if let Ok(summary) = serde_json::to_value(locator.summary()) {
        obj.insert("axis_grid_summary".into(), summary);
    }
    if !locator.has_grid() {
        return;
    }
    annotate_map_arrays(
        obj,
        &[
            "entities",
            "hits",
            "instances",
            "matches",
            "changes",
            "dim_anomalies",
            "dim_anchor_anomalies",
            "dim_chain_anomalies",
            "area_checks",
            "leader_bindings",
        ],
        |_| Some(locator),
    );
}

/// Attach `axis_location` strings onto a single-layout JSON payload.
pub fn attach_axis_locations_to_json_with_pack(
    val: &mut Value,
    file: &str,
    layout: &str,
    auto_rotate: bool,
    pack: Option<&RulePack>,
) -> Result<(), CadError> {
    let locator = extract_point_locator_with_pack(file, layout, auto_rotate, pack)?;
    attach_axis_locations_with_locator(val, locator.as_ref());
    Ok(())
}

fn collect_query_layout_names(val: &Value, file: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut seen = HashSet::new();
    if let Some(obj) = val.as_object() {
        if let Some(arr) = obj.get("layouts_queried").and_then(Value::as_array) {
            for l in arr {
                if let Some(s) = l.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    if seen.insert(s.to_ascii_lowercase()) {
                        names.push(s.to_string());
                    }
                }
            }
        }
        for key in ["entities", "hits", "instances", "matches"] {
            if let Some(arr) = obj.get(key).and_then(Value::as_array) {
                for item in arr {
                    if let Some(s) = item
                        .get("layout")
                        .or_else(|| item.get("space"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        let lay = s.split(':').next().unwrap_or(s);
                        if seen.insert(lay.to_ascii_lowercase()) {
                            names.push(lay.to_string());
                        }
                    }
                }
            }
        }
    }
    if names.is_empty() {
        if let Ok((doc, _, _)) = crate::doc_loader::load_cached_doc(Path::new(file)) {
            let ls = crate::build_layer_states(&doc);
            names = crate::list_target_layouts_for_all(&doc, &ls);
        }
    }
    names
}

/// Attach `axis_location` strings for either a single layout or `--layout all`.
pub fn attach_axis_locations_for_layout_or_all_with_pack(
    val: &mut Value,
    file: &str,
    layout: &str,
    auto_rotate: bool,
    pack: Option<&RulePack>,
) {
    if !layout.eq_ignore_ascii_case("all") {
        if let Err(err) = attach_axis_locations_to_json_with_pack(val, file, layout, auto_rotate, pack) {
            if let Some(obj) = val.as_object_mut() {
                push_enrichment_degraded(obj, &format!("with_axes_unavailable({err})"));
            }
        }
        return;
    }
    let layout_names = collect_query_layout_names(val, file);
    let mut locators: std::collections::HashMap<String, BoxedPointLocator> =
        std::collections::HashMap::new();
    let (mut total_x, mut total_y, mut total_intersections) = (0usize, 0usize, 0usize);
    let mut per_layout = Vec::with_capacity(layout_names.len());
    let mut degraded = Vec::new();
    for lay in &layout_names {
        match extract_point_locator_with_pack(file, lay, auto_rotate, pack) {
            Ok(loc) => {
                let s = loc.summary();
                total_x += s.x_axes;
                total_y += s.y_axes;
                total_intersections += s.intersections;
                per_layout.push((lay.clone(), s));
                locators.insert(lay.to_ascii_lowercase(), loc);
            }
            Err(err) => degraded.push(format!("with_axes_layout_unavailable({lay}: {err})")),
        }
    }
    let Some(obj) = val.as_object_mut() else {
        return;
    };
    for reason in &degraded {
        push_enrichment_degraded(obj, reason);
    }
    let summary = MultiLayoutAxisGridSummary {
        x_axes: total_x,
        y_axes: total_y,
        intersections: total_intersections,
        by_layout: OrderedLayoutAxisSummaries(per_layout),
    };
    if let Ok(summary_val) = serde_json::to_value(&summary) {
        obj.insert("axis_grid_summary".into(), summary_val);
    }
    annotate_map_arrays(obj, &["entities", "hits", "instances", "matches"], |item| {
        let lay_key = item
            .get("layout")
            .or_else(|| item.get("space"))
            .and_then(Value::as_str)
            .map(|s| s.split(':').next().unwrap_or(s).trim().to_ascii_lowercase())?;
        locators.get(&lay_key).map(|l| l.as_ref())
    });
}
