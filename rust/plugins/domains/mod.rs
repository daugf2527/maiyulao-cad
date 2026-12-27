//! Pluggable vertical-industry semantic modules (`v9.0` M4).
//!
//! Strictly decoupled from the zero-domain `RichSceneIR` core:
//! - [`tarch`]: TianZheng (TArch) `PROXYGRAPHICS=0` native custom entity decoder
//!   (`TCH_AXIS`, `TCH_WALL`, `TCH_OPENING`, `TCH_COLUMN`, `TCH_ELEVATION`).
//! - [`aec`]: Civil/Architecture/MEP semantics — `AxisGrid` engineering coordinate locator,
//!   schedule-vs-plan `cross-check` reconciliation, and multi-discipline `overlay-check`.
//! - [`mcad`]: Mechanical Manufacturing PMI — GD&T feature control frame parser,
//!   exact GB/T 1800 / ISO 286 tolerance band deviation solver, threads, chamfers & roughness.

pub mod aec;
pub mod component;
pub mod aec_rooms;
pub mod aec_rooms_bridges;
pub mod arrow_attr;
pub mod mcad;
mod plugin_adapter;
pub use plugin_adapter::install_plugin_host;
pub mod project_consistency;
pub mod project_lexicon;
pub mod room_reconcile;
pub mod takeoff_defaults;
pub mod tarch;
pub mod tarch_binary;
pub mod tarch_legacy;
pub mod tarch_legacy_ac1021;
pub mod tarch_legacy_annot;
pub mod tarch_legacy_col_dim;
pub mod tarch_legacy_elev;
pub mod tarch_legacy_eq_arch;
pub mod tarch_legacy_mep;
pub mod tarch_legacy_mleader;
pub mod tarch_legacy_rare;
pub mod tarch_legacy_symb;
pub mod tarch_legacy_tail;
pub mod tarch_legacy_text;
pub mod tarch_space;
pub mod tarch_tch;
#[cfg(test)]
mod tarch_test;
pub(crate) mod text_lex;
pub mod titleblock;

/// Build the deterministic default [`cad_plugin_api::AnalyzerRegistry`] with all 3 built-in
/// read-only semantic `DomainAnalyzer` plugins (`titleblock`, `aec`, `mcad`).
pub fn default_domain_analyzer_registry() -> cad_plugin_api::AnalyzerRegistry {
    let mut reg = cad_plugin_api::AnalyzerRegistry::new();
    reg.register(titleblock::TitleblockAnalyzer);
    reg.register(aec::AecDomainAnalyzer);
    reg.register(mcad::McadDomainAnalyzer);
    reg
}

/// Build the single production [`cad_plugin_api::EnablerRegistry`] with all 4
/// vertical custom-object enabler plugins (TArch native binary/DXF decoder +
/// AutoCAD Architecture + Civil 3D + Map 3D). Both kernel `protocol.rs` and
/// `native_enablers_bridge.rs` dispatch through this single registry truth.
pub fn default_enabler_registry() -> cad_plugin_api::EnablerRegistry {
    let mut reg = cad_plugin_api::EnablerRegistry::new();
    reg.register(tarch::TarchEnabler);
    reg.register(cad_enablers::AcadArchEnabler);
    reg.register(cad_enablers::Civil3dEnabler);
    reg.register(cad_enablers::Map3dEnabler);
    reg
}

use crate::doc_loader::load_cached_doc;
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// Strongly-typed summary of an extracted [`aec::AxisGrid`], serialized under
/// `"axis_grid_summary"` without intermediate `serde_json::Value` DOM construction.
#[derive(Debug, Clone, Serialize)]
pub struct AxisGridSummary {
    pub x_axes: usize,
    pub y_axes: usize,
    pub intersections: usize,
}

impl AxisGridSummary {
    #[inline]
    pub fn from_grid(grid: &aec::AxisGrid) -> Self {
        Self {
            x_axes: grid.x_axes.len(),
            y_axes: grid.y_axes.len(),
            intersections: grid.intersections.len(),
        }
    }
}

/// Preserves caller layout order when serializing per-layout axis summaries as a JSON object.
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

/// Zero-copy slice when no axis grid is active, or strongly-typed `axis_location`-annotated
/// view when a grid locates items.
#[derive(Serialize)]
#[serde(untagged)]
pub enum AxisAnnotatedSlice<'a, T: Serialize> {
    Plain(&'a [T]),
    Annotated(Vec<WithAxisLocation<'a, T>>),
}

impl<'a, T: Serialize + HasAxisPoint> AxisAnnotatedSlice<'a, T> {
    pub fn from_slice(items: &'a [T], grid: Option<&aec::AxisGrid>) -> Self {
        match grid.filter(|g| g.has_grid()) {
            Some(g) => Self::Annotated(locate_items_with_grid(items, g)),
            None => Self::Plain(items),
        }
    }
}

/// Build strongly-typed [`WithAxisLocation`] wrappers for a slice against an [`aec::AxisGrid`].
pub fn locate_items_with_grid<'a, T: Serialize + HasAxisPoint>(
    items: &'a [T],
    grid: &aec::AxisGrid,
) -> Vec<WithAxisLocation<'a, T>> {
    let has_grid = grid.has_grid();
    items
        .iter()
        .map(|item| {
            let axis_location = if has_grid {
                item.axis_point()
                    .and_then(|(x, y)| grid.locate_point(x, y))
                    .map(|loc| loc.description)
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

/// Strongly-typed metadata serialized under `aec.virtual_rooms_meta`.
#[derive(Debug, Clone, Serialize)]
pub struct VirtualRoomsMeta {
    pub unit_to_mm: f64,
    pub unit_inferred: bool,
    pub area_m2_unavailable_reason: Option<&'static str>,
    pub wall_pairs_detected: usize,
    pub virtual_bridges_inserted: usize,
    pub segments_filtered: usize,
    pub door_openings_truncated: bool,
    pub degraded: bool,
    pub degraded_reasons: Vec<String>,
}

impl VirtualRoomsMeta {
    pub fn from_report(r: &aec_rooms::VirtualRoomsReport) -> Self {
        Self {
            unit_to_mm: r.unit_to_mm,
            unit_inferred: r.unit_inferred,
            area_m2_unavailable_reason: r.area_m2_unavailable_reason,
            wall_pairs_detected: r.wall_pairs_detected,
            virtual_bridges_inserted: r.virtual_bridges_inserted,
            segments_filtered: r.segments_filtered,
            door_openings_truncated: r.door_openings_truncated,
            degraded: r.degradation.degraded,
            degraded_reasons: r.degradation.degraded_reasons.clone(),
        }
    }
}

/// Strongly-typed `aec` section of domain-enriched `audit` responses.
#[derive(Serialize)]
pub struct AecAuditPayload {
    pub axes: aec::AxisGrid,
    pub cross_check: Option<aec::CrossCheckReport>,
    pub tarch: Option<tarch::TarchDecodeReport>,
    pub door_openings: Vec<aec_rooms::DoorOpeningItem>,
    pub virtual_rooms: Vec<aec_rooms::VirtualRoom>,
    pub virtual_rooms_count: usize,
    pub virtual_rooms_total_area_m2: Option<f64>,
    pub virtual_rooms_meta: Option<VirtualRoomsMeta>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room_reconciliation: Option<room_reconcile::RoomScheduleReconciliation>,
    pub annotation_attributions: Vec<arrow_attr::AnnotationAttribution>,
}

/// Strongly-typed `mcad` section of domain-enriched `audit` responses.
#[derive(Serialize)]
pub struct McadAuditPayload {
    pub pmi: mcad::PmiReport,
}

/// Flattened vertical-domain audit section (`aec` and/or `mcad`), zero-cost when `core`.
#[derive(Default, Serialize)]
pub struct AuditDomainPayload {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aec: Option<AecAuditPayload>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcad: Option<McadAuditPayload>,
}

/// Strongly-typed result of [`compute_audit_domain_payload`], avoiding post-hoc JSON DOM
/// mutation for audit domain payloads, compliance signals, degradation propagation, and axis
/// grid reuse.
#[derive(Default)]
pub struct DomainAuditResult {
    pub payload: AuditDomainPayload,
    /// Unfiltered layout axis grid (reused when `--with-axes` is also active).
    pub axis_grid: Option<aec::AxisGrid>,
    /// Region/layer-filtered layout axis grid (used for AEC anomaly `axis_location` tagging
    /// when `--with-axes` is not separately requested).
    pub filtered_axis_grid: Option<aec::AxisGrid>,
    pub door_min_clear_width_mm: Option<f64>,
    pub extra_degraded_reasons: Vec<String>,
}

fn item_xy(item: &Value) -> Option<(f64, f64)> {
    if let (Some(x), Some(y)) = (
        item.get("x").and_then(|v| v.as_f64()),
        item.get("y").and_then(|v| v.as_f64()),
    ) {
        return Some((x, y));
    }
    if let Some(c) = item.get("center").and_then(|v| v.as_array()) {
        if c.len() >= 2 {
            if let (Some(x), Some(y)) = (c[0].as_f64(), c[1].as_f64()) {
                return Some((x, y));
            }
        }
    }
    if let Some(bb) = item.get("bbox").and_then(|v| v.as_array()) {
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
    if let Some(sb) = item.get("suggested_bbox").and_then(|v| v.as_array()) {
        if sb.len() == 4 {
            if let (Some(x0), Some(y0), Some(x1), Some(y1)) = (
                sb[0].as_f64(),
                sb[1].as_f64(),
                sb[2].as_f64(),
                sb[3].as_f64(),
            ) {
                return Some((0.5 * (x0 + x1), 0.5 * (y0 + y1)));
            }
        }
    }
    None
}

fn annotate_map_arrays<'a>(
    obj: &mut Map<String, Value>,
    keys: &[&str],
    mut resolve_grid: impl FnMut(&Value) -> Option<&'a aec::AxisGrid>,
    xy_only: bool,
) {
    for &key in keys {
        if let Some(arr) = obj.get_mut(key).and_then(Value::as_array_mut) {
            for item in arr {
                let Some(grid) = resolve_grid(item) else {
                    continue;
                };
                if !grid.has_grid() {
                    continue;
                }
                let pt = if xy_only {
                    item.get("x")
                        .and_then(Value::as_f64)
                        .zip(item.get("y").and_then(Value::as_f64))
                } else {
                    item_xy(item)
                };
                if let Some((x, y)) = pt {
                    if let Some(loc) = grid.locate_point(x, y) {
                        if let Some(m) = item.as_object_mut() {
                            m.insert("axis_location".into(), Value::String(loc.description));
                        }
                    }
                }
            }
        }
    }
}

/// Attach `axis_location` strings (e.g. `"2-3轴交B-C轴 (距2轴 +1200, 距B轴 +600)"`) onto every
/// spatial item in `query`, `diff`, or `audit` JSON payloads when `--with-axes` is requested.
pub fn attach_axis_locations_to_json(
    val: &mut Value,
    file: &str,
    layout: &str,
    auto_rotate: bool,
) -> Result<(), String> {
    attach_axis_locations_to_json_with_pack(val, file, layout, auto_rotate, None)
}

pub fn attach_axis_locations_to_json_with_pack(
    val: &mut Value,
    file: &str,
    layout: &str,
    auto_rotate: bool,
    pack: Option<&cad_plugin_api::RulePack>,
) -> Result<(), String> {
    let grid = aec::extract_axis_grid_rs_with_pack(file, layout, auto_rotate, pack)?;
    attach_axis_locations_with_grid(val, &grid);
    Ok(())
}

pub fn attach_axis_locations_with_grid(val: &mut Value, grid: &aec::AxisGrid) {
    let Some(obj) = val.as_object_mut() else {
        return;
    };
    if let Ok(summary) = serde_json::to_value(AxisGridSummary::from_grid(grid)) {
        obj.insert("axis_grid_summary".into(), summary);
    }
    if !grid.has_grid() {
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
        |_| Some(grid),
        false,
    );
}

/// Attach `axis_location` strings for either a single layout or `--layout all` (grouping items
/// by their `layout` / `space` field and extracting each layout's axis grid independently).
/// Optional axis-enrichment failures are recorded in `degraded_reasons` rather than discarding
/// the primary query result.
pub fn attach_axis_locations_for_layout_or_all(
    val: &mut Value,
    file: &str,
    layout: &str,
    auto_rotate: bool,
) {
    attach_axis_locations_for_layout_or_all_with_pack(val, file, layout, auto_rotate, None);
}

pub fn attach_axis_locations_for_layout_or_all_with_pack(
    val: &mut Value,
    file: &str,
    layout: &str,
    auto_rotate: bool,
    pack: Option<&cad_plugin_api::RulePack>,
) {
    if !layout.eq_ignore_ascii_case("all") {
        if let Err(err) =
            attach_axis_locations_to_json_with_pack(val, file, layout, auto_rotate, pack)
        {
            if let Some(obj) = val.as_object_mut() {
                push_optional_enrichment_degraded_map(
                    obj,
                    &format!("with_axes_unavailable({err})"),
                );
            }
        }
        return;
    }
    let layout_names: Vec<String> = {
        let mut names = Vec::new();
        let mut seen = HashSet::new();
        if let Some(obj) = val.as_object() {
            if let Some(arr) = obj.get("layouts_queried").and_then(|v| v.as_array()) {
                for l in arr {
                    if let Some(s) = l.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        if seen.insert(s.to_ascii_lowercase()) {
                            names.push(s.to_string());
                        }
                    }
                }
            }
            for key in ["entities", "hits", "instances", "matches"] {
                if let Some(arr) = obj.get(key).and_then(|v| v.as_array()) {
                    for item in arr {
                        if let Some(s) = item
                            .get("layout")
                            .or_else(|| item.get("space"))
                            .and_then(|v| v.as_str())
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
            if let Ok((doc, _, _)) = load_cached_doc(Path::new(file)) {
                let ls = crate::build_layer_states(&doc);
                names = crate::list_target_layouts_for_all(&doc, &ls);
            }
        }
        names
    };

    let mut grids: HashMap<String, aec::AxisGrid> = HashMap::new();
    let mut total_x = 0usize;
    let mut total_y = 0usize;
    let mut total_intersections = 0usize;
    let mut per_layout_summary = Vec::with_capacity(layout_names.len());
    let mut degraded_errors = Vec::new();
    for lay in &layout_names {
        match aec::extract_axis_grid_rs_with_pack(file, lay, auto_rotate, pack) {
            Ok(grid) => {
                let summary = AxisGridSummary::from_grid(&grid);
                total_x += summary.x_axes;
                total_y += summary.y_axes;
                total_intersections += summary.intersections;
                per_layout_summary.push((lay.clone(), summary));
                grids.insert(lay.to_ascii_lowercase(), grid);
            }
            Err(err) => {
                degraded_errors.push(format!("with_axes_layout_unavailable({lay}: {err})"));
            }
        }
    }

    let Some(obj) = val.as_object_mut() else {
        return;
    };
    for reason in &degraded_errors {
        push_optional_enrichment_degraded_map(obj, reason);
    }
    let summary = MultiLayoutAxisGridSummary {
        x_axes: total_x,
        y_axes: total_y,
        intersections: total_intersections,
        by_layout: OrderedLayoutAxisSummaries(per_layout_summary),
    };
    if let Ok(summary_val) = serde_json::to_value(&summary) {
        obj.insert("axis_grid_summary".into(), summary_val);
    }
    annotate_map_arrays(
        obj,
        &["entities", "hits", "instances", "matches"],
        |item| {
            let lay_key = item
                .get("layout")
                .or_else(|| item.get("space"))
                .and_then(Value::as_str)
                .map(|s| s.split(':').next().unwrap_or(s).trim().to_ascii_lowercase())?;
            grids.get(&lay_key)
        },
        false,
    );
}

fn push_optional_enrichment_degraded_map(obj: &mut Map<String, Value>, reason: &str) {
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

/// Compute strongly-typed vertical-domain audit enrichments (`aec` or `mcad`) without
/// constructing or mutating intermediate `serde_json::Value` DOM maps.
pub fn compute_audit_domain_payload(
    file: &str,
    layout: &str,
    auto_rotate: bool,
    domain: &str,
    filter: &DomainAuditFilter<'_>,
) -> Result<DomainAuditResult, String> {
    let bbox_filter = filter.bbox_filter;
    let layers = filter.layers;
    let pack = filter.pack;
    let norm_bbox =
        bbox_filter.map(|[x0, y0, x1, y1]| [x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)]);
    let layer_set: HashSet<String> = layers
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let keep_pt_layer = |xy: [f64; 2], layer: &str| -> bool {
        if !layer_set.is_empty() && !layer_set.contains(&layer.to_ascii_lowercase()) {
            return false;
        }
        if let Some(nb) = norm_bbox {
            if xy[0] < nb[0] || xy[0] > nb[2] || xy[1] < nb[1] || xy[1] > nb[3] {
                return false;
            }
        }
        true
    };
    let keep_bbox_layer = |bb: (f64, f64, f64, f64), layer: &str| -> bool {
        if !layer_set.is_empty() && !layer_set.contains(&layer.to_ascii_lowercase()) {
            return false;
        }
        if let Some(nb) = norm_bbox {
            if bb.2 < nb[0] || bb.0 > nb[2] || bb.3 < nb[1] || bb.1 > nb[3] {
                return false;
            }
        }
        true
    };

    let domain_norm = crate::error_classify::validate_domain(domain)?;
    match domain_norm {
        "aec" => {
            let path = Path::new(file);
            let cached_doc = crate::load_cad_doc_cached(file)?;
            let doc = &cached_doc.doc;
            // Build TArch report and AxisGrid once per audit call, sharing them across
            // cross_check_schedule, virtual rooms, and optional --with-axes attachment.
            let decoded_tarch = tarch::decode_tarch_entities(doc);
            let unfiltered_grid = aec::extract_axis_grid_with_doc(
                doc,
                path,
                layout,
                auto_rotate,
                Some(&decoded_tarch),
                pack,
            )?;
            let mut grid = unfiltered_grid.clone();
            if !layer_set.is_empty() || norm_bbox.is_some() {
                let keep_axis = |ax: &aec::AxisLine| -> bool {
                    if !layer_set.is_empty() && !layer_set.contains(&ax.layer.to_ascii_lowercase())
                    {
                        return false;
                    }
                    if let Some(nb) = norm_bbox {
                        let (s0, s1) = (ax.span[0].min(ax.span[1]), ax.span[0].max(ax.span[1]));
                        if ax.orientation == "horizontal" {
                            if s1 < nb[0] || s0 > nb[2] || ax.coord < nb[1] || ax.coord > nb[3] {
                                return false;
                            }
                        } else if ax.coord < nb[0] || ax.coord > nb[2] || s1 < nb[1] || s0 > nb[3] {
                            return false;
                        }
                    }
                    true
                };
                grid.x_axes.retain(|ax| keep_axis(ax));
                grid.y_axes.retain(|ax| keep_axis(ax));
                grid.oblique_axes.retain(|ob| {
                    let ly_ok = layer_set.is_empty()
                        || layer_set.contains(&ob.layer.to_ascii_lowercase());
                    let bb_ok = norm_bbox.map_or(true, |nb| {
                        let x0 = ob.p0[0].min(ob.p1[0]);
                        let y0 = ob.p0[1].min(ob.p1[1]);
                        let x1 = ob.p0[0].max(ob.p1[0]);
                        let y1 = ob.p0[1].max(ob.p1[1]);
                        x1 >= nb[0] && x0 <= nb[2] && y1 >= nb[1] && y0 <= nb[3]
                    });
                    ly_ok && bb_ok
                });
                grid.arc_axes.retain(|aa| {
                    let ly_ok = layer_set.is_empty()
                        || layer_set.contains(&aa.layer.to_ascii_lowercase());
                    let bb_ok = norm_bbox.map_or(true, |nb| {
                        aa.center[0] + aa.radius >= nb[0]
                            && aa.center[0] - aa.radius <= nb[2]
                            && aa.center[1] + aa.radius >= nb[1]
                            && aa.center[1] - aa.radius <= nb[3]
                    });
                    ly_ok && bb_ok
                });
                grid.rebuild_intersections_and_span();
            }

            let mut cc = aec::cross_check_schedule_with_context(
                file,
                layout,
                auto_rotate,
                Some(&unfiltered_grid),
                Some(&decoded_tarch),
                pack,
            )
            .ok();
            if let Some(ref mut rep) = cc {
                if !layer_set.is_empty() {
                    rep.filter_not_applied.push("layer");
                }
                if !layer_set.is_empty() || norm_bbox.is_some() {
                    let (mut matched, mut plan_missing, mut plan_extra) = (0usize, 0usize, 0usize);
                    for item in &mut rep.items {
                        item.plan_occurrences.retain(|o| {
                            if let Some(nb) = norm_bbox {
                                o.xy[0] >= nb[0]
                                    && o.xy[0] <= nb[2]
                                    && o.xy[1] >= nb[1]
                                    && o.xy[1] <= nb[3]
                            } else {
                                true
                            }
                        });
                        item.plan_qty = item.plan_occurrences.len();
                        item.delta = item.plan_qty as isize - item.table_qty as isize;
                        item.status = if item.delta == 0 {
                            matched += 1;
                            "match"
                        } else if item.delta < 0 {
                            plan_missing += 1;
                            "plan_missing"
                        } else {
                            plan_extra += 1;
                            "plan_extra"
                        };
                    }
                    rep.items_checked = rep.items.len();
                    rep.matched = matched;
                    rep.plan_missing = plan_missing;
                    rep.plan_extra = plan_extra;
                }
            }

            let mut tarch_rep = Some(decoded_tarch.clone());
            if let Some(ref mut tr) = tarch_rep {
                if !layer_set.is_empty() || norm_bbox.is_some() {
                    let us = tr.unit_scale;
                    tr.entities.retain(|te| {
                        if !layer_set.is_empty()
                            && !layer_set.contains(&te.layer.to_ascii_lowercase())
                        {
                            return false;
                        }
                        let bb = te.bbox_2d_scaled(us);
                        if bb
                            .map(|b| keep_bbox_layer(b, &te.layer))
                            .unwrap_or(norm_bbox.is_none())
                        {
                            return true;
                        }
                        // A callout whose geometry (leader) misses the region still
                        // belongs to it when an anchor — the text insertion or an
                        // endpoint — falls inside: text extent is not part of the
                        // geometry bbox, so point anchors are the region test of
                        // last resort.
                        if let Some(nb) = norm_bbox {
                            [te.start, te.end, te.center]
                                .into_iter()
                                .flatten()
                                .any(|[x, y]| {
                                    x >= nb[0] && x <= nb[2] && y >= nb[1] && y <= nb[3]
                                })
                        } else {
                            false
                        }
                    });
                    tr.decoded_count = tr.entities.len();
                    tr.walls = tr
                        .entities
                        .iter()
                        .filter(|e| e.kind == tarch::TarchEntityKind::Wall)
                        .count();
                    tr.openings = tr
                        .entities
                        .iter()
                        .filter(|e| e.kind == tarch::TarchEntityKind::Opening)
                        .count();
                    tr.columns = tr
                        .entities
                        .iter()
                        .filter(|e| e.kind == tarch::TarchEntityKind::Column)
                        .count();
                    tr.axes = tr
                        .entities
                        .iter()
                        .filter(|e| e.kind == tarch::TarchEntityKind::Axis)
                        .count();
                    tr.elevations = tr
                        .entities
                        .iter()
                        .filter(|e| e.kind == tarch::TarchEntityKind::Elevation)
                        .count();
                }
            }

            let owned_scene: Option<std::sync::Arc<crate::scene_ir::NormalizedScene>> =
                if filter.precomputed_scene.is_some() {
                    None
                } else if let Some(sc) =
                    crate::doc_loader::request_cached_scene(file, layout, auto_rotate)
                {
                    Some(sc)
                } else {
                    crate::scene_ir::load_or_build_scene_with_rotate(file, layout, auto_rotate)
                        .ok()
                        .inspect(|sc| {
                            crate::doc_loader::record_request_scene(file, layout, auto_rotate, sc);
                        })
                };
            let shared_scene: Option<&crate::scene_ir::NormalizedScene> = filter
                .precomputed_scene
                .map(std::sync::Arc::as_ref)
                .or(owned_scene.as_deref());

            let owned_inspect: Option<std::sync::Arc<crate::InspectOutput>> =
                if filter.precomputed_inspect.is_some() {
                    None
                } else if let Some(ins) =
                    crate::inspect_engine::request_cached_inspect(file, layout, auto_rotate, false)
                {
                    Some(ins)
                } else {
                    crate::inspect_impl(file, layout, auto_rotate).ok().map(|ins| {
                        let arc = std::sync::Arc::new(ins);
                        crate::inspect_engine::record_request_inspect(
                            file,
                            layout,
                            auto_rotate,
                            false,
                            &arc,
                        );
                        arc
                    })
                };
            let shared_inspect: Option<&crate::InspectOutput> = filter
                .precomputed_inspect
                .or(owned_inspect.as_deref());

            let excluded_table_bboxes = shared_inspect
                .map(|ins| {
                    room_reconcile::collect_excluded_table_bboxes(
                        &ins.native_tables,
                        &ins.grid_tables,
                        pack,
                    )
                })
                .unwrap_or_default();

            let mut vrooms_rep = aec_rooms::extract_rooms_on_layers_with_context(
                doc,
                file,
                layout,
                auto_rotate,
                &aec_rooms::RoomExtractContext {
                    scene: shared_scene,
                    axis_grid: Some(&grid),
                    excluded_table_bboxes: &excluded_table_bboxes,
                    selected: &layer_set,
                    predecoded_tarch: Some(&decoded_tarch),
                    pack,
                    units: Default::default(),
                },
            )
            .ok();
            if let Some(ref mut vr) = vrooms_rep {
                if !layer_set.is_empty() || norm_bbox.is_some() {
                    vr.virtual_rooms.retain(|r| {
                        if let Some(nb) = norm_bbox {
                            r.bbox[0] >= nb[0]
                                && r.bbox[2] <= nb[2]
                                && r.bbox[1] >= nb[1]
                                && r.bbox[3] <= nb[3]
                        } else {
                            true
                        }
                    });
                    if let Some(nb) = norm_bbox {
                        vr.door_openings.retain(|d| {
                            d.xy[0] >= nb[0]
                                && d.xy[0] <= nb[2]
                                && d.xy[1] >= nb[1]
                                && d.xy[1] <= nb[3]
                        });
                    }
                    vr.virtual_rooms_total_area_m2 =
                        if vr.unit_inferred || vr.virtual_rooms.is_empty() {
                            None
                        } else {
                            Some(
                                (vr.virtual_rooms
                                    .iter()
                                    .filter_map(|r| r.area_m2)
                                    .sum::<f64>()
                                    * 1000.0)
                                    .round()
                                    / 1000.0,
                            )
                        };
                }
            }

            let mut arrow_attrs =
                arrow_attr::extract_arrow_attributions_rs(file, layout, auto_rotate)
                    .unwrap_or_default();
            if !layer_set.is_empty() || norm_bbox.is_some() {
                arrow_attrs.retain(|a| {
                    let ly = a.target_layer.as_deref().unwrap_or("");
                    keep_pt_layer(a.arrow_tip_xy, ly)
                });
            }

            let extra_degraded_reasons = vrooms_rep
                .as_ref()
                .filter(|r| r.degradation.degraded)
                .map(|r| r.degradation.degraded_reasons.clone())
                .unwrap_or_default();
            let virtual_rooms_meta = vrooms_rep.as_ref().map(VirtualRoomsMeta::from_report);
            let (door_openings_vec, vrooms_vec, vrooms_total_m2) = match vrooms_rep {
                Some(r) => (
                    r.door_openings,
                    r.virtual_rooms,
                    r.virtual_rooms_total_area_m2,
                ),
                None => (Vec::new(), Vec::new(), None),
            };
            let door_min_clear_width_mm = door_openings_vec
                .iter()
                .map(|d| d.clear_width_mm)
                .filter(|w| w.is_finite() && *w > 0.0)
                .reduce(f64::min);
            let virtual_rooms_count = vrooms_vec.len();
            let rec = match (shared_inspect, shared_scene) {
                (Some(ins), Some(sc)) => {
                    let block_pts: Vec<room_reconcile::PlanBlockPoint<'_>> = sc
                        .block_instances
                        .iter()
                        .map(room_reconcile::PlanBlockPoint::from)
                        .collect();
                    room_reconcile::reconcile_rooms_with_pack(
                        &vrooms_vec,
                        &ins.native_tables,
                        &ins.grid_tables,
                        &block_pts,
                        pack,
                    )
                }
                _ => room_reconcile::reconcile_rooms_for_file(
                    file,
                    layout,
                    auto_rotate,
                    &vrooms_vec,
                    pack,
                ),
            };
            let room_reconciliation = (rec.schedule_tables_found > 0).then_some(rec);
            let filtered_axis_grid = grid.has_grid().then(|| grid.clone());

            Ok(DomainAuditResult {
                payload: AuditDomainPayload {
                    aec: Some(AecAuditPayload {
                        axes: grid,
                        cross_check: cc,
                        tarch: tarch_rep,
                        door_openings: door_openings_vec,
                        virtual_rooms: vrooms_vec,
                        virtual_rooms_count,
                        virtual_rooms_total_area_m2: vrooms_total_m2,
                        virtual_rooms_meta,
                        room_reconciliation,
                        annotation_attributions: arrow_attrs,
                    }),
                    mcad: None,
                },
                axis_grid: Some(unfiltered_grid),
                filtered_axis_grid,
                door_min_clear_width_mm,
                extra_degraded_reasons,
            })
        }
        "mcad" => {
            let mut pmi = mcad::extract_pmi_rs_with_scene(
                file,
                layout,
                auto_rotate,
                pack,
                filter.precomputed_scene.map(std::sync::Arc::as_ref),
            )?;
            if !layer_set.is_empty() || norm_bbox.is_some() {
                pmi.gdt_frames.retain(|g| keep_pt_layer(g.xy, &g.layer));
                pmi.iso286_fits.retain(|f| {
                    let ly = f.layer.as_deref().unwrap_or("");
                    match f.xy {
                        Some(xy) => keep_pt_layer(xy, ly),
                        None => {
                            layer_set.is_empty() || layer_set.contains(&ly.to_ascii_lowercase())
                        }
                    }
                });
                pmi.threads.retain(|t| keep_pt_layer(t.xy, &t.layer));
                pmi.chamfers.retain(|c| keep_pt_layer(c.xy, &c.layer));
                pmi.roughness.retain(|r| keep_pt_layer(r.xy, &r.layer));
                pmi.general_toleranced_dims
                    .retain(|g| keep_pt_layer(g.xy, &g.layer));
                // Preserve global `balloon_no` assigned across the full layout so filtered
                // queries identify the exact same inspection characteristic (#8.12).
                pmi.balloons.retain(|b| keep_pt_layer(b.xy, &b.layer));
                pmi.annotation_attributions.retain(|a| {
                    let ly = a.target_layer.as_deref().unwrap_or("");
                    keep_pt_layer(a.arrow_tip_xy, ly)
                });
                pmi.gdt_count = pmi.gdt_frames.len();
                pmi.iso286_count = pmi.iso286_fits.len();
                pmi.thread_count = pmi.threads.len();
                pmi.chamfer_count = pmi.chamfers.len();
                pmi.roughness_count = pmi.roughness.len();
                pmi.general_toleranced_count = pmi.general_toleranced_dims.len();
                pmi.balloon_count = pmi.balloons.len();
            }
            Ok(DomainAuditResult {
                payload: AuditDomainPayload {
                    aec: None,
                    mcad: Some(McadAuditPayload { pmi }),
                },
                ..DomainAuditResult::default()
            })
        }
        _ => Ok(DomainAuditResult::default()),
    }
}

/// Enrich a core `audit` JSON object in-place when `--domain aec` or `--domain mcad` is selected.
///
/// Compatibility wrapper over [`compute_audit_domain_payload`].
pub fn enrich_audit_json_with_domain(
    audit_obj: &mut Map<String, Value>,
    file: &str,
    layout: &str,
    auto_rotate: bool,
    domain: &str,
) -> Result<(), String> {
    enrich_audit_json_with_domain_filtered(audit_obj, file, layout, auto_rotate, domain, None, &[])
}

pub fn enrich_audit_json_with_domain_filtered(
    audit_obj: &mut Map<String, Value>,
    file: &str,
    layout: &str,
    auto_rotate: bool,
    domain: &str,
    bbox_filter: Option<[f64; 4]>,
    layers: &[String],
) -> Result<(), String> {
    let _ = enrich_audit_json_with_domain_filtered_returning_grid(
        audit_obj, file, layout, auto_rotate, domain, bbox_filter, layers,
    )?;
    Ok(())
}

/// Optional filter, explicit rule-pack, and precomputed IR bundle for domain-enriched audits.
#[derive(Default)]
pub struct DomainAuditFilter<'a> {
    pub bbox_filter: Option<[f64; 4]>,
    pub layers: &'a [String],
    pub pack: Option<&'a cad_plugin_api::RulePack>,
    pub precomputed_inspect: Option<&'a crate::InspectOutput>,
    pub precomputed_scene: Option<&'a std::sync::Arc<crate::scene_ir::NormalizedScene>>,
}

/// Same as [`enrich_audit_json_with_domain_filtered`], additionally returning the unfiltered
/// [`aec::AxisGrid`] when `domain == "aec"` so callers with `--with-axes` reuse it instead of
/// rebuilding `RichSceneIR` and re-decoding TArch entities.
pub fn enrich_audit_json_with_domain_filtered_returning_grid(
    audit_obj: &mut Map<String, Value>,
    file: &str,
    layout: &str,
    auto_rotate: bool,
    domain: &str,
    bbox_filter: Option<[f64; 4]>,
    layers: &[String],
) -> Result<Option<aec::AxisGrid>, String> {
    enrich_audit_json_with_domain_pack(
        audit_obj,
        file,
        layout,
        auto_rotate,
        domain,
        &DomainAuditFilter {
            bbox_filter,
            layers,
            pack: None,
            precomputed_inspect: None,
            precomputed_scene: None,
        },
    )
}

/// Strongly-typed summary returned by [`enrich_audit_json_with_domain_pack_summary`]
/// so downstream compliance metrics never reverse-scrape serialized audit JSON.
#[derive(Default)]
pub struct DomainAuditSummary {
    pub axis_grid: Option<aec::AxisGrid>,
    pub door_min_clear_width_mm: Option<f64>,
}

/// Explicit-RulePack variant of [`enrich_audit_json_with_domain_filtered_returning_grid`].
pub fn enrich_audit_json_with_domain_pack(
    audit_obj: &mut Map<String, Value>,
    file: &str,
    layout: &str,
    auto_rotate: bool,
    domain: &str,
    filter: &DomainAuditFilter<'_>,
) -> Result<Option<aec::AxisGrid>, String> {
    enrich_audit_json_with_domain_pack_summary(audit_obj, file, layout, auto_rotate, domain, filter)
        .map(|s| s.axis_grid)
}

/// Explicit-RulePack audit domain enrichment returning both the optional [`aec::AxisGrid`]
/// and strongly-typed AEC compliance signals (e.g. `door_min_clear_width_mm`).
pub fn enrich_audit_json_with_domain_pack_summary(
    audit_obj: &mut Map<String, Value>,
    file: &str,
    layout: &str,
    auto_rotate: bool,
    domain: &str,
    filter: &DomainAuditFilter<'_>,
) -> Result<DomainAuditSummary, String> {
    let dom = compute_audit_domain_payload(file, layout, auto_rotate, domain, filter)?;
    if let Some(ref grid) = dom.filtered_axis_grid {
        annotate_map_arrays(
            audit_obj,
            &[
                "dim_anomalies",
                "dim_anchor_anomalies",
                "dim_chain_anomalies",
                "area_checks",
            ],
            |_| Some(grid),
            true,
        );
    }
    for reason in &dom.extra_degraded_reasons {
        push_optional_enrichment_degraded_map(audit_obj, reason);
    }
    if let Ok(Value::Object(extra)) = serde_json::to_value(&dom.payload) {
        audit_obj.extend(extra);
    }
    Ok(DomainAuditSummary {
        axis_grid: dom.axis_grid,
        door_min_clear_width_mm: dom.door_min_clear_width_mm,
    })
}
