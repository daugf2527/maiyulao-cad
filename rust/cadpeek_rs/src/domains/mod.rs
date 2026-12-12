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
pub mod aec_rooms;
pub mod arrow_attr;
pub mod mcad;
pub mod tarch;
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

use crate::render::load_cached_doc;
use serde_json::{json, Value};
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
    let grid = aec::extract_axis_grid_rs(file, layout, auto_rotate)?;
    let Some(obj) = val.as_object_mut() else {
        return Ok(());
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
        return Ok(());
    }
    for key in [
        "entities",
        "hits",
        "instances",
        "matches",
        "changes",
        "dim_anomalies",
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
    Ok(())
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

    match domain.trim().to_ascii_lowercase().as_str() {
        "aec" => {
            let mut grid = aec::extract_axis_grid_rs(file, layout, auto_rotate)?;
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
            }
            if grid.has_grid() {
                if let Some(arr) = audit_obj
                    .get_mut("dim_anomalies")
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
                if let Some(arr) = audit_obj
                    .get_mut("area_checks")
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
            let mut cc = aec::cross_check_schedule_rs(file, layout, auto_rotate).ok();
            if let Some(ref mut rep) = cc {
                if !layer_set.is_empty() || norm_bbox.is_some() {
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
                    }
                }
            }
            let mut tarch = load_cached_doc(Path::new(file))
                .ok()
                .map(|(doc, _, _)| tarch::decode_tarch_entities(&doc));
            if let Some(ref mut tr) = tarch {
                if !layer_set.is_empty() || norm_bbox.is_some() {
                    let us = tr.unit_scale;
                    tr.entities.retain(|te| {
                        te.bbox_2d_scaled(us)
                            .map(|bb| keep_bbox_layer(bb, &te.layer))
                            .unwrap_or_else(|| {
                                layer_set.is_empty()
                                    || layer_set.contains(&te.layer.to_ascii_lowercase())
                            })
                    });
                    tr.decoded_count = tr.entities.len();
                }
            }
            let mut vrooms_rep =
                aec_rooms::extract_virtual_rooms_rs(file, layout, auto_rotate, Some(&grid)).ok();
            if let Some(ref mut vr) = vrooms_rep {
                if !layer_set.is_empty() || norm_bbox.is_some() {
                    vr.virtual_rooms.retain(|r| {
                        if let Some(nb) = norm_bbox {
                            r.centroid[0] >= nb[0]
                                && r.centroid[0] <= nb[2]
                                && r.centroid[1] >= nb[1]
                                && r.centroid[1] <= nb[3]
                        } else {
                            true
                        }
                    });
                    vr.virtual_rooms_total_area_m2 = if vr.virtual_rooms.is_empty() {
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
                        "wall_pairs_detected": r.wall_pairs_detected,
                        "virtual_bridges_inserted": r.virtual_bridges_inserted,
                    })),
                    "annotation_attributions": arrow_attrs,
                }),
            );
        }
        "mcad" => {
            let mut pmi = mcad::extract_pmi_rs(file, layout, auto_rotate)?;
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
                pmi.balloons.retain(|b| keep_pt_layer(b.xy, &b.layer));
                for (i, b) in pmi.balloons.iter_mut().enumerate() {
                    b.balloon_no = i + 1;
                }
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
    Ok(())
}
