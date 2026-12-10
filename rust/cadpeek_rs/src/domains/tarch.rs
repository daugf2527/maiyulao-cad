//! TianZheng Architecture (`TArch` / `TCH_*` / `TDb*`) fallback decoder for `PROXYGRAPHICS=0`.
//!
//! When Chinese architectural DWG/DXF files contain TianZheng custom entities without
//! saved proxy wireframe streams, `acadrust` preserves them as `EntityType::Unknown` or
//! `EntityType::Extended(ProxyEntityData)` with raw DXF group codes and/or binary payload.
//!
//! This module extracts the 5 highest-frequency structural/architectural entity families:
//! - `TCH_AXIS` / `TDbAxis` (axis grid lines & axis bubble labels)
//! - `TCH_WALL` / `TDbWall` (double-line wall centerline + thickness)
//! - `TCH_OPENING` / `TDbOpening` / `TCH_DOOR` / `TCH_WINDOW` (doors & windows with code/width)
//! - `TCH_COLUMN` / `TDbColumn` (rectangular or circular structural columns)
//! - `TCH_ELEVATION` / `TDbElevation` (floor elevation markers)
//!
//! Outputs both structured [`TarchDecodeReport`] metadata and optional [`RichPrimitive`]
//! fallback strokes for zero-dependency visualization & downstream AEC analysis.

use crate::rich_ir::{ResolvedColor, RichPrimitive, StyleEntry, StyleTable};
use acadrust::entities::ExtendedEntityData;
use acadrust::{CadDocument, EntityType};
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TarchEntityKind {
    Axis,
    Wall,
    Opening,
    Column,
    Elevation,
    Other,
}

#[derive(Debug, Clone, Serialize)]
pub struct TarchDecodedEntity {
    pub handle: String,
    pub dxf_class: String,
    pub kind: TarchEntityKind,
    pub layer: String,
    pub has_proxy_graphics: bool,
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
}

impl TarchDecodedEntity {
    /// Compute a conservative 2D world bounding box using a drawing unit scale (`1.0` for mm).
    pub fn bbox_2d_scaled(&self, unit_scale: f64) -> Option<(f64, f64, f64, f64)> {
        let s = if unit_scale.is_finite() && unit_scale > 1e-9 {
            unit_scale
        } else {
            1.0
        };
        let min_pad = (1.0 * s).max(1e-6);
        match self.kind {
            TarchEntityKind::Wall => {
                let (a, b) = (self.start?, self.end?);
                let pad = self.thickness.unwrap_or(200.0 * s).abs().max(min_pad) * 0.5;
                Some((
                    a[0].min(b[0]) - pad,
                    a[1].min(b[1]) - pad,
                    a[0].max(b[0]) + pad,
                    a[1].max(b[1]) + pad,
                ))
            }
            TarchEntityKind::Axis => {
                let (a, b) = (self.start?, self.end?);
                Some((a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])))
            }
            TarchEntityKind::Column => {
                let c = self.center?;
                let hw = self.width.unwrap_or(400.0 * s).abs().max(min_pad) * 0.5;
                let hh = self.height.unwrap_or(hw * 2.0).abs().max(min_pad) * 0.5;
                let r = hw.hypot(hh);
                Some((c[0] - r, c[1] - r, c[0] + r, c[1] + r))
            }
            TarchEntityKind::Opening => {
                let c = self.center?;
                let hw = self.width.unwrap_or(900.0 * s).abs().max(min_pad) * 0.5;
                let hh = self.thickness.unwrap_or(200.0 * s).abs().max(min_pad) * 0.5;
                let r = hw.hypot(hh);
                Some((c[0] - r, c[1] - r, c[0] + r, c[1] + r))
            }
            TarchEntityKind::Elevation => {
                let c = self.center?;
                let sz = self.height.unwrap_or(300.0 * s).abs().max(50.0 * s);
                Some((c[0] - sz, c[1] - sz, c[0] + sz, c[1] + sz))
            }
            TarchEntityKind::Other => {
                if let (Some(a), Some(b)) = (self.start, self.end) {
                    Some((a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])))
                } else {
                    let c = self.center?;
                    let half = 100.0 * s;
                    Some((c[0] - half, c[1] - half, c[0] + half, c[1] + half))
                }
            }
        }
    }

    /// Compute a conservative 2D world bounding box for this decoded TianZheng entity.
    pub fn bbox_2d(&self) -> Option<(f64, f64, f64, f64)> {
        self.bbox_2d_scaled(1.0)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct TarchDecodeReport {
    pub total_tarch_entities: usize,
    pub proxy_graphics_missing: usize,
    pub decoded_count: usize,
    pub walls: usize,
    pub openings: usize,
    pub columns: usize,
    pub axes: usize,
    pub elevations: usize,
    pub others: usize,
    pub entities: Vec<TarchDecodedEntity>,
    #[serde(skip)]
    pub unit_scale: f64,
}

fn mm_to_doc_scale(doc: &CadDocument) -> f64 {
    match doc.header.insertion_units {
        1 => 1.0 / 25.4,   // inches
        2 => 1.0 / 304.8,  // feet
        5 => 0.1,          // centimeters
        6 => 0.001,        // meters
        7 => 1e-6,         // kilometers
        14 => 0.01,        // decimeters
        _ => 1.0,          // mm / unitless
    }
}

/// Classify a DXF/DWG class or subclass name into a TianZheng family.
pub fn classify_tarch_class(name: &str) -> Option<TarchEntityKind> {
    let up = name.trim().to_ascii_uppercase();
    if up.is_empty() {
        return None;
    }
    let is_tarch = up.starts_with("TCH_")
        || up.starts_with("TDB")
        || up.starts_with("TARCH")
        || up.contains("TCH_")
        || up.contains("TDBWALL")
        || up.contains("TDBOPENING")
        || up.contains("TDBAXIS")
        || up.contains("TDBCOLUMN")
        || up.contains("TDBELEV");
    if !is_tarch {
        return None;
    }
    if up.contains("AXIS") || up.contains("GRID") {
        Some(TarchEntityKind::Axis)
    } else if up.contains("WALL") {
        Some(TarchEntityKind::Wall)
    } else if up.contains("OPENING") || up.contains("DOOR") || up.contains("WINDOW") {
        Some(TarchEntityKind::Opening)
    } else if up.contains("COL") {
        Some(TarchEntityKind::Column)
    } else if up.contains("ELEV") || up.contains("LEVEL") {
        Some(TarchEntityKind::Elevation)
    } else {
        Some(TarchEntityKind::Other)
    }
}

fn parse_f64_code(codes: &[(i32, String)], target: i32) -> Option<f64> {
    codes
        .iter()
        .find(|(c, _)| *c == target)
        .and_then(|(_, v)| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite())
}

fn parse_str_code(codes: &[(i32, String)], targets: &[i32]) -> Option<String> {
    for &t in targets {
        if let Some((_, v)) = codes.iter().find(|(c, v)| *c == t && !v.trim().is_empty()) {
            let trimmed = v.trim();
            // Skip AutoCAD subclass marker strings
            if t == 100 || trimmed.starts_with("AcDb") || trimmed.starts_with("TDb") {
                continue;
            }
            return Some(trimmed.to_string());
        }
    }
    None
}

/// Scan a binary proxy payload for plausible finite IEEE-754 f64 coordinate pairs `(x, y)`
/// and readable UTF-8/ASCII engineering tags (e.g. `M1021`, `C1518`, `±0.000`, `1/A`).
#[cfg(test)]
fn scan_binary_payload_heuristics(
    bytes: &[u8],
    kind: TarchEntityKind,
) -> (Option<[f64; 2]>, Option<[f64; 2]>, Option<f64>, Option<String>) {
    let mut pts: Vec<[f64; 2]> = Vec::new();
    let mut widths: Vec<f64> = Vec::new();

    // Scan aligned 8-byte IEEE-754 little-endian doubles looking for realistic CAD coordinates
    if bytes.len() >= 16 {
        let mut off = 0usize;
        while off + 16 <= bytes.len() && pts.len() < 4 {
            let x = f64::from_le_bytes([
                bytes[off],
                bytes[off + 1],
                bytes[off + 2],
                bytes[off + 3],
                bytes[off + 4],
                bytes[off + 5],
                bytes[off + 6],
                bytes[off + 7],
            ]);
            let y = f64::from_le_bytes([
                bytes[off + 8],
                bytes[off + 9],
                bytes[off + 10],
                bytes[off + 11],
                bytes[off + 12],
                bytes[off + 13],
                bytes[off + 14],
                bytes[off + 15],
            ]);
            if x.is_finite()
                && y.is_finite()
                && (1.0..=1e7).contains(&x.abs())
                && (1.0..=1e7).contains(&y.abs())
            {
                let x_ok = x.abs() >= 1.0 && x.abs() <= 1e7;
                let y_ok = y.abs() >= 1.0 && y.abs() <= 1e7;
                if x_ok && y_ok {
                    pts.push([x, y]);
                    // Skip 24 bytes (x, y, z) when z looks like a plausible elevation
                    if off + 24 <= bytes.len() {
                        let z = f64::from_le_bytes([
                            bytes[off + 16],
                            bytes[off + 17],
                            bytes[off + 18],
                            bytes[off + 19],
                            bytes[off + 20],
                            bytes[off + 21],
                            bytes[off + 22],
                            bytes[off + 23],
                        ]);
                        if z.is_finite() && z.abs() <= 1e6 {
                            off += 24;
                            continue;
                        }
                    }
                    off += 16;
                    continue;
                }
            }
            if x.is_finite() && (50.0..=2000.0).contains(&x) && widths.is_empty() {
                widths.push(x);
            }
            off += 8;
        }
    }

    // Extract printable ASCII engineering labels (door/window tags or elevation values)
    let mut label: Option<String> = None;
    let mut run = Vec::new();
    for &b in bytes {
        if (0x20..=0x7E).contains(&b) {
            run.push(b);
        } else {
            if run.len() >= 2 && run.len() <= 24 {
                if let Ok(s) = std::str::from_utf8(&run) {
                    let t = s.trim();
                    let matches_tag = match kind {
                        TarchEntityKind::Opening => {
                            let up = t.to_ascii_uppercase();
                            (up.starts_with('M') || up.starts_with('C') || up.starts_with("FM"))
                                && up.chars().any(|c| c.is_ascii_digit())
                        }
                        TarchEntityKind::Elevation => {
                            t.contains('.') && t.chars().any(|c| c.is_ascii_digit())
                        }
                        TarchEntityKind::Axis => {
                            t.len() <= 6 && t.chars().all(|c| c.is_ascii_alphanumeric() || c == '/')
                        }
                        _ => false,
                    };
                    if matches_tag {
                        label = Some(t.to_string());
                        break;
                    }
                }
            }
            run.clear();
        }
    }

    let p0 = pts.first().copied();
    let p1 = pts.get(1).copied();
    let thickness = widths.first().copied();
    (p0, p1, thickness, label)
}

fn decode_from_dxf_codes(
    handle: String,
    dxf_class: String,
    kind: TarchEntityKind,
    layer: String,
    has_proxy_graphics: bool,
    codes: &[(i32, String)],
    unit_scale: f64,
) -> Option<TarchDecodedEntity> {
    let p0 = match (parse_f64_code(codes, 10), parse_f64_code(codes, 20)) {
        (Some(x), Some(y)) => Some([x, y]),
        _ => None,
    };
    let p1 = match (parse_f64_code(codes, 11), parse_f64_code(codes, 21)) {
        (Some(x), Some(y)) => Some([x, y]),
        _ => None,
    };
    let w = parse_f64_code(codes, 40).or_else(|| parse_f64_code(codes, 41));
    let h = parse_f64_code(codes, 41).or_else(|| parse_f64_code(codes, 42));
    let thickness = parse_f64_code(codes, 43)
        .or_else(|| parse_f64_code(codes, 40))
        .or_else(|| {
            if kind == TarchEntityKind::Wall {
                Some(200.0 * unit_scale)
            } else {
                None
            }
        });
    let rotation_deg = parse_f64_code(codes, 50);
    let label = parse_str_code(codes, &[1, 300, 301, 302, 2]);

    if p0.is_none() && p1.is_none() && label.is_none() {
        return None;
    }

    let (start, end, center) = match kind {
        TarchEntityKind::Axis | TarchEntityKind::Wall => (p0, p1, None),
        TarchEntityKind::Opening | TarchEntityKind::Column | TarchEntityKind::Elevation => {
            (None, None, p0)
        }
        TarchEntityKind::Other => (p0, p1, p0),
    };

    Some(TarchDecodedEntity {
        handle,
        dxf_class,
        kind,
        layer,
        has_proxy_graphics,
        decoded_from: "dxf_group_codes",
        experimental_heuristic: false,
        start,
        end,
        center,
        width: w,
        height: h,
        thickness,
        rotation_deg,
        label,
    })
}

/// Deterministically decode a single TianZheng (`TCH_*` / `TDb*`) entity from DXF group codes
/// (`Unknown.raw_dxf_codes` or `Extended(Proxy).dxf_data`) for safe injection into `RichSceneIR`.
/// Deliberately excludes experimental binary heuristics so rendering never draws false geometry.
pub fn decode_single_tarch_dxf_entity(ent: &EntityType) -> Option<TarchDecodedEntity> {
    let handle = format!("{:X}", ent.common().handle.value());
    let layer = ent.common().layer.clone();
    match ent {
        EntityType::Unknown(u) => {
            let kind = classify_tarch_class(&u.dxf_name)?;
            let codes = u.raw_dxf_codes.as_ref()?;
            decode_from_dxf_codes(handle, u.dxf_name.clone(), kind, layer, false, codes, 1.0)
        }
        EntityType::Extended(ext) => {
            let ExtendedEntityData::Proxy(p) = &ext.data else {
                return None;
            };
            let kind = classify_tarch_class(&p.dxf_subclass)?;
            let has_gfx = !p.graphics.records.is_empty() && p.graphics.bit_count > 0;
            if has_gfx || p.dxf_data.is_empty() {
                return None;
            }
            decode_from_dxf_codes(handle, p.dxf_subclass.clone(), kind, layer, false, &p.dxf_data, 1.0)
        }
        _ => None,
    }
}

/// Scan a `CadDocument` for TianZheng (`TCH_*` / `TDb*`) custom entities and decode
/// their core geometric & semantic records (especially when `PROXYGRAPHICS=0`).
pub fn decode_tarch_entities(doc: &CadDocument) -> TarchDecodeReport {
    let unit_scale = mm_to_doc_scale(doc);
    let mut entities: Vec<TarchDecodedEntity> = Vec::new();
    let mut total_tarch_entities = 0usize;
    let mut proxy_graphics_missing = 0usize;
    let (mut walls, mut openings, mut columns, mut axes, mut elevations, mut others) =
        (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);

    for ent in doc.entities() {
        let handle = format!("{:X}", ent.common().handle.value());
        let layer = ent.common().layer.clone();

        match ent {
            EntityType::Unknown(u) => {
                let Some(kind) = classify_tarch_class(&u.dxf_name) else {
                    continue;
                };
                total_tarch_entities += 1;
                proxy_graphics_missing += 1;
                match kind {
                    TarchEntityKind::Wall => walls += 1,
                    TarchEntityKind::Opening => openings += 1,
                    TarchEntityKind::Column => columns += 1,
                    TarchEntityKind::Axis => axes += 1,
                    TarchEntityKind::Elevation => elevations += 1,
                    TarchEntityKind::Other => others += 1,
                }
                if let Some(ref codes) = u.raw_dxf_codes {
                    if let Some(dec) = decode_from_dxf_codes(
                        handle.clone(),
                        u.dxf_name.clone(),
                        kind,
                        layer.clone(),
                        false,
                        codes,
                        unit_scale,
                    ) {
                        entities.push(dec);
                        continue;
                    }
                }
                // NOTE: Binary DWG custom object streams (`u.raw_dwg_data`) are non-byte-aligned
                // DWG bit-streams, so we deliberately do NOT run 8-byte aligned float blind scanning
                // here (which produces false 0.5mm ghost walls). Only deterministic DXF group codes
                // are decoded; `proxy_graphics_missing` accurately flags ODA/T3 fallback need.
                let _ = &u.raw_dwg_data;
            }
            EntityType::Extended(ext) => {
                let ExtendedEntityData::Proxy(p) = &ext.data else {
                    continue;
                };
                let class_name = p.dxf_subclass.as_str();
                let Some(kind) = classify_tarch_class(class_name) else {
                    continue;
                };
                total_tarch_entities += 1;
                let has_gfx = !p.graphics.records.is_empty() && p.graphics.bit_count > 0;
                if !has_gfx {
                    proxy_graphics_missing += 1;
                }
                match kind {
                    TarchEntityKind::Wall => walls += 1,
                    TarchEntityKind::Opening => openings += 1,
                    TarchEntityKind::Column => columns += 1,
                    TarchEntityKind::Axis => axes += 1,
                    TarchEntityKind::Elevation => elevations += 1,
                    TarchEntityKind::Other => others += 1,
                }
                if !p.dxf_data.is_empty() {
                    if let Some(dec) = decode_from_dxf_codes(
                        handle.clone(),
                        class_name.to_string(),
                        kind,
                        layer.clone(),
                        has_gfx,
                        &p.dxf_data,
                        unit_scale,
                    ) {
                        entities.push(dec);
                        continue;
                    }
                }
                // Same discipline for Proxy entities without DXF data: avoid 8-byte aligned blind
                // scanning of DWG bit-streams so downstream AEC audit never receives hallucinated coords.
                let _ = (&p.payload, &p.text_payload);
            }
            _ => {}
        }
    }

    let decoded_count = entities.len();
    TarchDecodeReport {
        total_tarch_entities,
        proxy_graphics_missing,
        decoded_count,
        walls,
        openings,
        columns,
        axes,
        elevations,
        others,
        entities,
        unit_scale,
    }
}

/// Synthesize fallback `RichPrimitive` vector geometry for decoded TianZheng entities
/// that have `PROXYGRAPHICS=0` (double-line walls, columns, axis lines, openings, elevation markers).
pub fn synthesize_tarch_primitives(
    report: &TarchDecodeReport,
    styles: &mut StyleTable,
) -> Vec<RichPrimitive> {
    let s = if report.unit_scale.is_finite() && report.unit_scale > 1e-9 {
        report.unit_scale
    } else {
        1.0
    };
    let min_dim = (1.0 * s).max(1e-6);
    let mut out = Vec::new();
    for ent in &report.entities {
        if ent.has_proxy_graphics {
            continue;
        }
        let aci = match ent.kind {
            TarchEntityKind::Axis => 1,      // red axis
            TarchEntityKind::Wall => 7,      // wall outline
            TarchEntityKind::Opening => 3,   // green door/window
            TarchEntityKind::Column => 4,    // cyan column
            TarchEntityKind::Elevation => 2, // yellow elevation
            TarchEntityKind::Other => 8,
        };
        let sid = styles.intern(StyleEntry {
            layer_name: ent.layer.clone(),
            color: ResolvedColor::Aci(aci),
            alpha: 255,
            lineweight_mm_x100: None,
            linetype_name: if ent.kind == TarchEntityKind::Axis {
                "center".to_string()
            } else {
                "continuous".to_string()
            },
            linetype_scale_x1000: 1000,
        });
        match ent.kind {
            TarchEntityKind::Wall => {
                if let (Some(a), Some(b)) = (ent.start, ent.end) {
                    let dx = b[0] - a[0];
                    let dy = b[1] - a[1];
                    let len = dx.hypot(dy);
                    if len > 1e-6 {
                        let half_t = ent.thickness.unwrap_or(200.0 * s).max(min_dim) * 0.5;
                        let nx = -dy / len * half_t;
                        let ny = dx / len * half_t;
                        out.push(RichPrimitive::StrokePolyline {
                            pts: vec![
                                [a[0] + nx, a[1] + ny],
                                [b[0] + nx, b[1] + ny],
                                [b[0] - nx, b[1] - ny],
                                [a[0] - nx, a[1] - ny],
                            ],
                            closed: true,
                            style: sid,
                            width_mul: 1.0,
                            constant_width_world: 0.0,
                            force_solid: false,
                            explicit_dash_px: None,
                            clip_id: None,
                        });
                    }
                }
            }
            TarchEntityKind::Axis => {
                if let (Some(a), Some(b)) = (ent.start, ent.end) {
                    out.push(RichPrimitive::StrokePolyline {
                        pts: vec![a, b],
                        closed: false,
                        style: sid,
                        width_mul: 0.75,
                        constant_width_world: 0.0,
                        force_solid: false,
                        explicit_dash_px: None,
                        clip_id: None,
                    });
                }
            }
            TarchEntityKind::Column => {
                if let Some(c) = ent.center {
                    let hw = ent.width.unwrap_or(400.0 * s).max(min_dim) * 0.5;
                    let hh = ent.height.unwrap_or(hw * 2.0).max(min_dim) * 0.5;
                    let rad = ent.rotation_deg.unwrap_or(0.0).to_radians();
                    let (cr, sr) = (rad.cos(), rad.sin());
                    let corners = [(-hw, -hh), (hw, -hh), (hw, hh), (-hw, hh)]
                        .into_iter()
                        .map(|(lx, ly)| [c[0] + lx * cr - ly * sr, c[1] + lx * sr + ly * cr])
                        .collect();
                    out.push(RichPrimitive::StrokePolyline {
                        pts: corners,
                        closed: true,
                        style: sid,
                        width_mul: 1.0,
                        constant_width_world: 0.0,
                        force_solid: false,
                        explicit_dash_px: None,
                        clip_id: None,
                    });
                }
            }
            TarchEntityKind::Opening => {
                if let Some(c) = ent.center {
                    let hw = ent.width.unwrap_or(900.0 * s).max(min_dim) * 0.5;
                    let rad = ent.rotation_deg.unwrap_or(0.0).to_radians();
                    let (cr, sr) = (rad.cos(), rad.sin());
                    out.push(RichPrimitive::StrokePolyline {
                        pts: vec![
                            [c[0] - hw * cr, c[1] - hw * sr],
                            [c[0] + hw * cr, c[1] + hw * sr],
                        ],
                        closed: false,
                        style: sid,
                        width_mul: 1.0,
                        constant_width_world: 0.0,
                        force_solid: false,
                        explicit_dash_px: None,
                        clip_id: None,
                    });
                }
            }
            TarchEntityKind::Elevation => {
                if let Some(c) = ent.center {
                    let sz = ent.height.unwrap_or(300.0 * s).max(min_dim);
                    out.push(RichPrimitive::StrokePolyline {
                        pts: vec![
                            c,
                            [c[0] - sz * 0.6, c[1] + sz],
                            [c[0] + sz * 0.6, c[1] + sz],
                        ],
                        closed: true,
                        style: sid,
                        width_mul: 1.0,
                        constant_width_world: 0.0,
                        force_solid: false,
                        explicit_dash_px: None,
                        clip_id: None,
                    });
                }
            }
            TarchEntityKind::Other => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::UnknownEntity;

    #[test]
    fn test_decode_tarch_wall_opening_column_axis_elevation_and_primitives() {
        let mut doc = CadDocument::new();

        // TCH_WALL with DXF group codes (PROXYGRAPHICS=0)
        let mut wall = UnknownEntity::new("TCH_WALL");
        wall.common.layer = "WALL".to_string();
        wall.raw_dxf_codes = Some(vec![
            (10, "0.0".to_string()),
            (20, "0.0".to_string()),
            (11, "6000.0".to_string()),
            (21, "0.0".to_string()),
            (43, "240.0".to_string()),
        ]);
        doc.add_entity(EntityType::Unknown(wall)).unwrap();

        // TCH_OPENING (door M1021)
        let mut door = UnknownEntity::new("TCH_OPENING");
        door.common.layer = "WINDOW".to_string();
        door.raw_dxf_codes = Some(vec![
            (10, "3000.0".to_string()),
            (20, "0.0".to_string()),
            (40, "1000.0".to_string()),
            (1, "M1021".to_string()),
        ]);
        doc.add_entity(EntityType::Unknown(door)).unwrap();

        // TCH_COLUMN
        let mut col = UnknownEntity::new("TCH_COLUMN");
        col.common.layer = "COLUMN".to_string();
        col.raw_dxf_codes = Some(vec![
            (10, "0.0".to_string()),
            (20, "0.0".to_string()),
            (40, "500.0".to_string()),
            (41, "500.0".to_string()),
        ]);
        doc.add_entity(EntityType::Unknown(col)).unwrap();

        // TCH_AXIS
        let mut axis = UnknownEntity::new("TCH_AXIS");
        axis.common.layer = "DOTE".to_string();
        axis.raw_dxf_codes = Some(vec![
            (10, "0.0".to_string()),
            (20, "-1000.0".to_string()),
            (11, "0.0".to_string()),
            (21, "8000.0".to_string()),
            (1, "1".to_string()),
        ]);
        doc.add_entity(EntityType::Unknown(axis)).unwrap();

        // TCH_ELEVATION
        let mut elev = UnknownEntity::new("TCH_ELEVATION");
        elev.common.layer = "PUB_DIM".to_string();
        elev.raw_dxf_codes = Some(vec![
            (10, "2000.0".to_string()),
            (20, "2000.0".to_string()),
            (1, "±0.000".to_string()),
        ]);
        doc.add_entity(EntityType::Unknown(elev)).unwrap();

        let report = decode_tarch_entities(&doc);
        assert_eq!(report.total_tarch_entities, 5);
        assert_eq!(report.proxy_graphics_missing, 5);
        assert_eq!(report.decoded_count, 5);
        assert_eq!(report.walls, 1);
        assert_eq!(report.openings, 1);
        assert_eq!(report.columns, 1);
        assert_eq!(report.axes, 1);
        assert_eq!(report.elevations, 1);
        assert!(report
            .entities
            .iter()
            .any(|e| e.kind == TarchEntityKind::Opening && e.label.as_deref() == Some("M1021")));

        let mut styles = StyleTable::default();
        let prims = synthesize_tarch_primitives(&report, &mut styles);
        assert_eq!(prims.len(), 5);
    }

    #[test]
    fn test_tarch_binary_payload_heuristic() {
        let mut raw = Vec::new();
        raw.extend_from_slice(&1200.0_f64.to_le_bytes());
        raw.extend_from_slice(&3400.0_f64.to_le_bytes());
        raw.extend_from_slice(&0.0_f64.to_le_bytes());
        raw.extend_from_slice(b"\0FM1221\0");
        let (p0, _p1, _thick, lbl) =
            scan_binary_payload_heuristics(&raw, TarchEntityKind::Opening);
        assert_eq!(p0, Some([1200.0, 3400.0]));
        assert_eq!(lbl.as_deref(), Some("FM1221"));
    }
}
