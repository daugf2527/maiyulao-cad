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
pub mod arrow_attr;
pub mod mcad;
pub mod project_consistency;
pub mod project_lexicon;
pub mod tarch;
pub mod tarch_binary;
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

use crate::render::load_cached_doc;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;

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
    obj.insert(
        "axis_grid_summary".into(),
        json!({
            "x_axes": grid.x_axes.len(),
            "y_axes": grid.y_axes.len(),
            "intersections": grid.intersections.len(),
        }),
    );
    if !grid.has_grid() {
        return;
    }
    for key in [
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
    ] {
        if let Some(arr) = obj.get_mut(key).and_then(|v| v.as_array_mut()) {
            for item in arr {
                if let Some((x, y)) = item_xy(item) {
                    if let Some(loc) = grid.locate_point(x, y) {
                        if let Some(m) = item.as_object_mut() {
                            m.insert("axis_location".into(), json!(loc.description));
                        }
                    }
                }
            }
        }
    }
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
            push_optional_enrichment_degraded(val, &format!("with_axes_unavailable({err})"));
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
    let mut per_layout_summary = serde_json::Map::new();
    for lay in &layout_names {
        match aec::extract_axis_grid_rs_with_pack(file, lay, auto_rotate, pack) {
            Ok(grid) => {
                total_x += grid.x_axes.len();
                total_y += grid.y_axes.len();
                total_intersections += grid.intersections.len();
                per_layout_summary.insert(
                    lay.clone(),
                    json!({
                        "x_axes": grid.x_axes.len(),
                        "y_axes": grid.y_axes.len(),
                        "intersections": grid.intersections.len(),
                    }),
                );
                grids.insert(lay.to_ascii_lowercase(), grid);
            }
            Err(err) => {
                push_optional_enrichment_degraded(
                    val,
                    &format!("with_axes_layout_unavailable({lay}: {err})"),
                );
            }
        }
    }

    let Some(obj) = val.as_object_mut() else {
        return;
    };
    obj.insert(
        "axis_grid_summary".into(),
        json!({
            "x_axes": total_x,
            "y_axes": total_y,
            "intersections": total_intersections,
            "by_layout": per_layout_summary,
        }),
    );
    for key in ["entities", "hits", "instances", "matches"] {
        if let Some(arr) = obj.get_mut(key).and_then(|v| v.as_array_mut()) {
            for item in arr {
                let lay_key = item
                    .get("layout")
                    .or_else(|| item.get("space"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.split(':').next().unwrap_or(s).trim().to_ascii_lowercase());
                let Some(lk) = lay_key else { continue };
                let Some(grid) = grids.get(&lk) else { continue };
                if !grid.has_grid() {
                    continue;
                }
                if let Some((x, y)) = item_xy(item) {
                    if let Some(loc) = grid.locate_point(x, y) {
                        if let Some(m) = item.as_object_mut() {
                            m.insert("axis_location".into(), json!(loc.description));
                        }
                    }
                }
            }
        }
    }
}

fn push_optional_enrichment_degraded(val: &mut Value, reason: &str) {
    let Some(obj) = val.as_object_mut() else {
        return;
    };
    obj.insert("degraded".into(), json!(true));
    let entry = obj
        .entry("degraded_reasons".to_string())
        .or_insert_with(|| json!([]));
    if let Some(arr) = entry.as_array_mut() {
        if !arr.iter().any(|v| v.as_str() == Some(reason)) {
            arr.push(json!(reason));
        }
    }
}

/// Enrich a core `audit` JSON object in-place when `--domain aec` or `--domain mcad` is selected.
///
/// - `aec`: attaches `aec: { axes, cross_check, tarch }` and adds `axis_location` to every
///   `dim_anomalies` and `area_checks` entry that has coordinates.
/// - `mcad`: attaches `mcad: { pmi }` (GD&T frames, ISO 286 fits, threads, chamfers, roughness).
/// - `core` (or unknown): no-op (zero overhead).
pub fn enrich_audit_json_with_domain(
    audit_obj: &mut serde_json::Map<String, Value>,
    file: &str,
    layout: &str,
    auto_rotate: bool,
    domain: &str,
) -> Result<(), String> {
    enrich_audit_json_with_domain_filtered(audit_obj, file, layout, auto_rotate, domain, None, &[])
}

pub fn enrich_audit_json_with_domain_filtered(
    audit_obj: &mut serde_json::Map<String, Value>,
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

/// Optional filter & explicit rule-pack bundle for domain-enriched audits.
pub struct DomainAuditFilter<'a> {
    pub bbox_filter: Option<[f64; 4]>,
    pub layers: &'a [String],
    pub pack: Option<&'a cad_plugin_api::RulePack>,
}

/// Same as [`enrich_audit_json_with_domain_filtered`], additionally returning the unfiltered
/// [`aec::AxisGrid`] when `domain == "aec"` so callers with `--with-axes` reuse it instead of
/// rebuilding `RichSceneIR` and re-decoding TArch entities.
pub fn enrich_audit_json_with_domain_filtered_returning_grid(
    audit_obj: &mut serde_json::Map<String, Value>,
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
    audit_obj: &mut serde_json::Map<String, Value>,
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
    audit_obj: &mut serde_json::Map<String, Value>,
    file: &str,
    layout: &str,
    auto_rotate: bool,
    domain: &str,
    filter: &DomainAuditFilter<'_>,
) -> Result<DomainAuditSummary, String> {
    let bbox_filter = filter.bbox_filter;
    let layers = filter.layers;
    let pack = filter.pack;
    let norm_bbox =
        bbox_filter.map(|[x0, y0, x1, y1]| [x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)]);
    let layer_set: std::collections::HashSet<String> = layers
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
            let (doc, _, _) = load_cached_doc(path)?;
            // Build TArch report and AxisGrid once per audit call, sharing them across
            // cross_check_schedule, virtual rooms, and optional --with-axes attachment.
            let decoded_tarch = tarch::decode_tarch_entities(&doc);
            let unfiltered_grid = aec::extract_axis_grid_with_doc(
                &doc,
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
            if grid.has_grid() {
                for key in ["dim_anomalies", "dim_anchor_anomalies", "dim_chain_anomalies", "area_checks"] {
                    if let Some(arr) = audit_obj
                        .get_mut(key)
                        .and_then(|v| v.as_array_mut())
                    {
                        for item in arr {
                            if let (Some(x), Some(y)) = (
                                item.get("x").and_then(|v| v.as_f64()),
                                item.get("y").and_then(|v| v.as_f64()),
                            ) {
                                if let Some(loc) = grid.locate_point(x, y) {
                                    if let Some(m) = item.as_object_mut() {
                                        m.insert("axis_location".into(), json!(loc.description));
                                    }
                                }
                            }
                        }
                    }
                }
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
            let mut tarch = Some(decoded_tarch.clone());
            if let Some(ref mut tr) = tarch {
                if !layer_set.is_empty() || norm_bbox.is_some() {
                    let us = tr.unit_scale;
                    tr.entities.retain(|te| {
                        if !layer_set.is_empty() && !layer_set.contains(&te.layer.to_ascii_lowercase()) {
                            return false;
                        }
                        let bb = te.bbox_2d_scaled(us);
                        if bb.map(|b| keep_bbox_layer(b, &te.layer)).unwrap_or(norm_bbox.is_none()) {
                            return true;
                        }
                        // A callout whose geometry (leader) misses the region still
                        // belongs to it when an anchor — the text insertion or an
                        // endpoint — falls inside: text extent is not part of the
                        // geometry bbox, so point anchors are the region test of
                        // last resort.
                        if let Some(nb) = norm_bbox {
                            [te.start, te.end, te.center].into_iter().flatten().any(|[x, y]| {
                                x >= nb[0] && x <= nb[2] && y >= nb[1] && y <= nb[3]
                            })
                        } else {
                            false
                        }
                    });
                    tr.decoded_count = tr.entities.len();
                    tr.walls = tr.entities.iter().filter(|e| e.kind == tarch::TarchEntityKind::Wall).count();
                    tr.openings = tr.entities.iter().filter(|e| e.kind == tarch::TarchEntityKind::Opening).count();
                    tr.columns = tr.entities.iter().filter(|e| e.kind == tarch::TarchEntityKind::Column).count();
                    tr.axes = tr.entities.iter().filter(|e| e.kind == tarch::TarchEntityKind::Axis).count();
                    tr.elevations = tr.entities.iter().filter(|e| e.kind == tarch::TarchEntityKind::Elevation).count();
                }
            }
            let mut vrooms_rep = aec_rooms::extract_rooms_on_layers_with_context(
                &doc,
                file,
                layout,
                auto_rotate,
                &aec_rooms::RoomExtractContext {
                    axis_grid: Some(&grid),
                    selected: &layer_set,
                    predecoded_tarch: Some(&decoded_tarch),
                    pack,
                },
            )
            .ok();
            if let Some(ref mut vr) = vrooms_rep {
                if !layer_set.is_empty() || norm_bbox.is_some() {
                    vr.virtual_rooms.retain(|r| {
                        if let Some(nb) = norm_bbox {
                            r.bbox[0] >= nb[0] && r.bbox[2] <= nb[2]
                                && r.bbox[1] >= nb[1] && r.bbox[3] <= nb[3]
                        } else {
                            true
                        }
                    });
                    if let Some(nb) = norm_bbox {
                        vr.door_openings.retain(|d| {
                            d.xy[0] >= nb[0] && d.xy[0] <= nb[2]
                                && d.xy[1] >= nb[1] && d.xy[1] <= nb[3]
                        });
                    }
                    vr.virtual_rooms_total_area_m2 = if vr.unit_inferred || vr.virtual_rooms.is_empty() {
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
            let vrooms_vec = vrooms_rep
                .as_ref()
                .map(|r| r.virtual_rooms.clone())
                .unwrap_or_default();
            let vrooms_total_m2 = vrooms_rep.as_ref().and_then(|r| r.virtual_rooms_total_area_m2);
            let door_openings_vec = vrooms_rep
                .as_ref()
                .map(|r| r.door_openings.clone())
                .unwrap_or_default();
            if let Some(ref r) = vrooms_rep {
                if r.degradation.degraded {
                    audit_obj.insert("degraded".into(), json!(true));
                    let entry = audit_obj
                        .entry("degraded_reasons")
                        .or_insert_with(|| json!([]));
                    if let Some(arr) = entry.as_array_mut() {
                        for reason in &r.degradation.degraded_reasons {
                            if !arr.iter().any(|v| v.as_str() == Some(reason.as_str())) {
                                arr.push(json!(reason));
                            }
                        }
                    }
                }
            }
            let door_min_clear_width_mm = door_openings_vec
                .iter()
                .map(|d| d.clear_width_mm)
                .filter(|w| w.is_finite() && *w > 0.0)
                .reduce(f64::min);
            audit_obj.insert(
                "aec".into(),
                json!({
                    "axes": grid,
                    "cross_check": cc,
                    "tarch": tarch,
                    "door_openings": door_openings_vec,
                    "virtual_rooms": vrooms_vec,
                    "virtual_rooms_count": vrooms_vec.len(),
                    "virtual_rooms_total_area_m2": vrooms_total_m2,
                    "virtual_rooms_meta": vrooms_rep.as_ref().map(|r| json!({
                        "unit_to_mm": r.unit_to_mm,
                        "unit_inferred": r.unit_inferred,
                        "area_m2_unavailable_reason": r.area_m2_unavailable_reason,
                        "wall_pairs_detected": r.wall_pairs_detected,
                        "virtual_bridges_inserted": r.virtual_bridges_inserted,
                        "segments_filtered": r.segments_filtered,
                        "door_openings_truncated": r.door_openings_truncated,
                        "degraded": r.degradation.degraded,
                        "degraded_reasons": r.degradation.degraded_reasons,
                    })),
                    "annotation_attributions": arrow_attrs,
                }),
            );
            return Ok(DomainAuditSummary {
                axis_grid: Some(unfiltered_grid),
                door_min_clear_width_mm,
            });
        }
        "mcad" => {
            let mut pmi = mcad::extract_pmi_rs_with_pack(file, layout, auto_rotate, pack)?;
            if !layer_set.is_empty() || norm_bbox.is_some() {
                pmi.gdt_frames.retain(|g| keep_pt_layer(g.xy, &g.layer));
                pmi.iso286_fits.retain(|f| {
                    let ly = f.layer.as_deref().unwrap_or("");
                    match f.xy {
                        Some(xy) => keep_pt_layer(xy, ly),
                        None => layer_set.is_empty() || layer_set.contains(&ly.to_ascii_lowercase()),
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
            audit_obj.insert(
                "mcad".into(),
                json!({
                    "pmi": pmi,
                }),
            );
        }
        _ => {}
    }
    Ok(DomainAuditSummary::default())
}
