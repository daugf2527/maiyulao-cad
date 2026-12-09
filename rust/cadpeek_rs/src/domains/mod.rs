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
pub mod mcad;
pub mod tarch;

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
    match domain.trim().to_ascii_lowercase().as_str() {
        "aec" => {
            let grid = aec::extract_axis_grid_rs(file, layout, auto_rotate)?;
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
            let cc = aec::cross_check_schedule_rs(file, layout, auto_rotate).ok();
            let tarch = load_cached_doc(Path::new(file))
                .ok()
                .map(|(doc, _, _)| tarch::decode_tarch_entities(&doc));
            audit_obj.insert(
                "aec".into(),
                json!({
                    "axes": grid,
                    "cross_check": cc,
                    "tarch": tarch,
                }),
            );
        }
        "mcad" => {
            let pmi = mcad::extract_pmi_rs(file, layout, auto_rotate)?;
            audit_obj.insert("mcad".into(), json!({ "pmi": pmi }));
        }
        _ => {}
    }
    Ok(())
}
