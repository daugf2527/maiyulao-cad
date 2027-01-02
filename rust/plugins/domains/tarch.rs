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

pub use crate::protocol::{
    decode_single_tarch_dxf_entity, TarchDecodedEntity, TarchEntityKind,
};

pub(super) fn empty_tarch_entity(
    dxf_name: impl Into<String>,
    kind: TarchEntityKind,
    decoded_from: &'static str,
) -> TarchDecodedEntity {
    TarchDecodedEntity {
        handle: String::new(),
        dxf_class: dxf_name.into(),
        kind,
        layer: String::new(),
        has_proxy_graphics: false,
        decoded_from,
        experimental_heuristic: false,
        start: None,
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
        direction_rad: None,
        dimline_offset: None,
        measurements: Vec::new(),
        measurement_labels: Vec::new(),
        object_scale: None,
        object_scale_source: None,
        dimline_offset_unavailable_reason: None,
        detail_polylines: Vec::new(),
        extra_texts: Vec::new(),
        dimension_run_unavailable_reason: None,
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
            if t == 100 || trimmed.starts_with("AcDb") || trimmed.starts_with("TDb") {
                continue;
            }
            return Some(trimmed.to_string());
        }
    }
    None
}

/// Deterministically decode a TianZheng custom entity from raw DXF group codes.
pub fn decode_from_dxf_codes(
    handle: String,
    dxf_class: String,
    kind: TarchEntityKind,
    layer: String,
    has_proxy_graphics: bool,
    codes: &[(i32, String)],
    _unit_scale: f64,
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
    let thickness = parse_f64_code(codes, 43).or_else(|| parse_f64_code(codes, 40));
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
        TarchEntityKind::Text
        | TarchEntityKind::Pipe
        | TarchEntityKind::PipeFitting
        | TarchEntityKind::Equipment
        | TarchEntityKind::Dimension
        | TarchEntityKind::Symbol
        | TarchEntityKind::Other => (p0, p1, p0),
    };

    Some(TarchDecodedEntity {
        handle,
        layer,
        has_proxy_graphics,
        start,
        end,
        center,
        width: w,
        height: h,
        thickness,
        rotation_deg,
        label,
        ..empty_tarch_entity(dxf_class, kind, "dxf_group_codes")
    })
}

/// Classify a TianZheng (`TCH_*` / `TDb*` / `TArch`) DXF/DWG class or subclass name into a
/// parametric custom-object family (strictly inside `domains/tarch.rs`, outside core `protocol.rs`).
pub fn classify_tarch_class(name: &str) -> Option<TarchEntityKind> {
    if !cad_enablers::is_tarch_class_name(name) {
        return None;
    }
    let up = name.trim().to_ascii_uppercase();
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
    } else if up.contains("PIPEFITTING") || up.contains("PIPEVALVE") {
        Some(TarchEntityKind::PipeFitting)
    } else if up.contains("PIPE") {
        Some(TarchEntityKind::Pipe)
    } else if up.contains("EQUIPMENT") {
        Some(TarchEntityKind::Equipment)
    } else if up.contains("TEXT") || up.contains("DRAWINGNAME") || up.contains("MULTILEADER") {
        Some(TarchEntityKind::Text)
    } else if up.contains("DIMENSION") || up.contains("COORD") {
        Some(TarchEntityKind::Dimension)
    } else if up.contains("NORTHTHUMB")
        || up.contains("DRAWINGINDEX")
        || up.contains("INDEXPOINTER")
        || up.contains("ARROW")
        || up.contains("SYMB")
    {
        Some(TarchEntityKind::Symbol)
    } else {
        Some(TarchEntityKind::Other)
    }
}

/// Match `needle` in `buf` requiring a left token boundary (start of buffer or non-alphanumeric
/// preceding byte) so ordinary layer/block names like `PITCH_CIRCLE`, `HATCH_FILL`, `SWITCH_BOX`,
/// or `MATCH_LINE` never falsely trigger TianZheng `TCH_` detection.
fn has_bounded_ascii_marker(buf: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || buf.len() < needle.len() {
        return false;
    }
    buf.windows(needle.len()).enumerate().any(|(idx, win)| {
        win == needle && (idx == 0 || !buf[idx - 1].is_ascii_alphanumeric())
    })
}

/// Scan raw file header bytes for TianZheng proprietary binary/ASCII signatures.
pub fn scan_tarch_header_markers(buf: &[u8]) -> Vec<String> {
    let mut markers = Vec::new();
    for needle in [b"TCH_".as_slice(), b"TArch", b"TDbSym", b"TIANZHENG"] {
        if has_bounded_ascii_marker(buf, needle) {
            markers.push(String::from_utf8_lossy(needle).into_owned());
        }
    }
    markers
}

/// Return true if a DXF/DWG custom class/subclass name belongs to TianZheng Architecture.
/// Delegates to the single source of truth in `cad_enablers::is_tarch_class_name`.
pub fn is_tarch_class_name(name: &str) -> bool {
    cad_enablers::is_tarch_class_name(name)
}

/// R2 keeps rejected objects separate from decoded records. The two lists
/// partition the input, even for repeated handles or missing proxy graphics.
#[derive(Debug, Clone, Serialize)]
pub struct TarchUndecoded {
    pub handle: String,
    pub dxf_class: String,
    pub layer: String,
    pub reason: &'static str,
    pub dwg_bytes: Option<usize>,
    pub dxf_code_count: usize,
    pub has_proxy_graphics: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct TarchDecodeReport {
    pub total_tarch_entities: usize,
    pub undecoded: Vec<TarchUndecoded>,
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
    cad_plugin_api::rule_pack::mm_to_drawing_units_from_insunits(doc.header.insertion_units)
        .unwrap_or(1.0)
}

/// The host drawing's `$DIMSCALE` and its millimetre-to-drawing-unit factor
/// ([`mm_to_doc_scale`]), carried together into the binary decoders so length windows
/// written in millimetres follow `$INSUNITS`.
#[derive(Clone, Copy, Debug)]
struct DocScales {
    dim_scale: f64,
    unit_scale: f64,
}

impl DocScales {
    /// `$DIMSCALE` alone, in millimetre drawing units: the assumption every entry point that
    /// has no `$INSUNITS` (the standalone field decoders) already makes.
    fn mm(dim_scale: f64) -> Self {
        Self { dim_scale, unit_scale: 1.0 }
    }

    /// Scales of a plugin raw view: its `$DIMSCALE` plus the host's millimetre-to-drawing-unit
    /// factor ([`cad_plugin_api::CustomEntityRawView::unit_scale`]), the same factor
    /// [`decode_tarch_entities`] derives from `$INSUNITS`, so render and report agree. A missing,
    /// non-finite or non-positive factor keeps millimetres, like an unknown `$INSUNITS` does there.
    fn of_raw_view(raw: &cad_plugin_api::CustomEntityRawView, dim_scale: f64) -> Self {
        let unit_scale = raw.unit_scale.filter(|u| u.is_finite() && *u > 0.0).unwrap_or(1.0);
        Self { dim_scale, unit_scale }
    }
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

pub(crate) fn normalize_tarch_label_text(raw: &str) -> String {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum CaretScript {
        Normal,
        Super,
        Sub,
    }
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    let mut mode = CaretScript::Normal;
    while let Some(c) = chars.next() {
        if c == '^' {
            match chars.peek().copied() {
                Some('U') => {
                    chars.next();
                    mode = if mode == CaretScript::Super {
                        CaretScript::Normal
                    } else {
                        CaretScript::Super
                    };
                    continue;
                }
                Some('L') => {
                    chars.next();
                    mode = if mode == CaretScript::Sub {
                        CaretScript::Normal
                    } else {
                        CaretScript::Sub
                    };
                    continue;
                }
                Some('C') => {
                    chars.next();
                    continue;
                }
                _ => {}
            }
        }
        let mapped = match mode {
            CaretScript::Normal => c,
            CaretScript::Super => match c {
                '0' => '⁰',
                '1' => '¹',
                '2' => '²',
                '3' => '³',
                '4' => '⁴',
                '5' => '⁵',
                '6' => '⁶',
                '7' => '⁷',
                '8' => '⁸',
                '9' => '⁹',
                '+' => '⁺',
                '-' => '⁻',
                other => other,
            },
            CaretScript::Sub => match c {
                '0' => '₀',
                '1' => '₁',
                '2' => '₂',
                '3' => '₃',
                '4' => '₄',
                '5' => '₅',
                '6' => '₆',
                '7' => '₇',
                '8' => '₈',
                '9' => '₉',
                '+' => '₊',
                '-' => '₋',
                other => other,
            },
        };
        out.push(mapped);
    }
    out
}

fn choose_binary_label(kind: TarchEntityKind, text_items: &[String]) -> Option<String> {
    if text_items.is_empty() {
        return None;
    }
    match kind {
        TarchEntityKind::Elevation => text_items
            .iter()
            .find(|s| s.chars().any(|c| c.is_ascii_digit()))
            .cloned()
            .or_else(|| text_items.first().cloned()),
        TarchEntityKind::Text => text_items
            .iter()
            .fold(None::<&String>, |best, item| {
                let item_is_scale = item
                    .chars()
                    .all(|c| c.is_ascii_digit() || c == ':' || c == '%')
                    && item.contains(':');
                let rank = (!item_is_scale, item.chars().count());
                if best.is_none_or(|b| {
                    let best_is_scale = b
                        .chars()
                        .all(|c| c.is_ascii_digit() || c == ':' || c == '%')
                        && b.contains(':');
                    rank > (!best_is_scale, b.chars().count())
                }) {
                    Some(item)
                } else {
                    best
                }
            })
            .cloned(),
        _ => None,
    }
}

fn binary_points(
    payload: &crate::domains::tarch_binary::TchBinaryPayload,
    stream_start: Option<i64>,
    kind: TarchEntityKind,
) -> Vec<crate::domains::tarch_binary::TchPoint> {
    let mut points =
        crate::domains::tarch_binary::points_from_triples(&payload.point_triples, None, 0.0);
    // The first supported annotation classes write positions in X/Y/Z order. The
    // alternate Y/Z/X interpretation is retained by the low-level scanner for pipe
    // layout work, but accepting it here turns overlapping bit windows into false
    // anchors (for example tiny X plus a huge Y). Restricting these classes to the
    // observed native order is what makes the anchor deterministic.
    let _ = kind;
    points.retain(|p| p.order == "xyz");

    if let Some(stream_start) = stream_start {
        points.retain(|p| p.start_bit < stream_start);
    }
    // Inline parameter triples often contain small local values before the real
    // world-coordinate anchor. Keep the dominant magnitude cluster rather than
    // blindly taking the first triple: this rejects local `(2, 5)` style parameter
    // triples in drawing names while preserving genuinely small drawings when no
    // larger world-coordinate cluster exists.
    if let Some(max_mag) = points
        .iter()
        .map(|p| p.x.abs().max(p.y.abs()))
        .reduce(f64::max)
    {
        if max_mag > 1.0e4 {
            let floor = max_mag * 1.0e-3;
            points.retain(|p| p.x.abs().max(p.y.abs()) >= floor);
        }
    }
    points.sort_by_key(|p| p.start_bit);
    points
}

/// Landing tolerance measured in text heights: the leader's landing endpoint
/// meets its callout text, so it lies within one character height of the anchor.
const LEADER_LANDING_TEXT_HEIGHTS: f64 = 1.0;

/// Leader reach measured in text heights: about 300 mm of paper at the common
/// 3 mm annotation height. A vertex farther from its own callout text than that
/// is not part of the leader but a misread neighbour field.
const LEADER_REACH_TEXT_HEIGHTS: f64 = 100.0;

/// Structural check for a scanned multileader leader run. A genuine leader ends
/// at its callout: one endpoint (the landing) lies within one text height of the
/// decoded text anchor, and no vertex strays beyond the leader reach. Both
/// tolerances scale with the decoded text height, so the check is independent of
/// drawing units and of where the drawing sits in world space. Without a decoded
/// anchor and text height there is no scale to judge adjacency, so no leader is
/// accepted: a missing leader is preferable to a false one.
fn multileader_leader_is_anchored(
    verts: &[[f64; 2]],
    anchor: Option<[f64; 2]>,
    text_height: Option<f64>,
) -> bool {
    let (Some(anchor), Some(h)) = (anchor, text_height) else {
        return false;
    };
    if !(h.is_finite() && h > 0.0) || !anchor.iter().all(|v| v.is_finite()) {
        return false;
    }
    let (Some(head), Some(tail)) = (verts.first(), verts.last()) else {
        return false;
    };
    let dist = |p: &[f64; 2]| (p[0] - anchor[0]).hypot(p[1] - anchor[1]);
    let landed = dist(head).min(dist(tail)) <= h * LEADER_LANDING_TEXT_HEIGHTS;
    landed && verts.iter().all(|p| dist(p) <= h * LEADER_REACH_TEXT_HEIGHTS)
}

fn read_bit_double_at(raw: &[u8], bit: i64) -> Option<f64> {
    crate::domains::tarch_binary::TchBitReader::new(raw, bit).read_bit_double()
}

fn find_annotation_scale(raw: &[u8], position_start: i64) -> Option<f64> {
    const COMMON_SCALES: &[f64] = &[
        5.0, 10.0, 20.0, 25.0, 50.0, 100.0, 200.0, 250.0, 500.0, 1000.0,
    ];
    // Optional fields before the insertion point make the scale offset vary by a
    // few dozen bits across otherwise identical T8 objects. Search the small inline
    // field window backwards from the point and accept only exact standard drawing
    // scales; this avoids treating arbitrary packed flags or text-width values as a
    // scale while still handling sparse field omission.
    for bit in (position_start - 224..position_start).rev() {
        let Some(scale) = read_bit_double_at(raw, bit) else {
            continue;
        };
        if let Some(scale) = COMMON_SCALES
            .iter()
            .find(|s| (scale - **s).abs() < 1e-9)
            .copied()
        {
            return Some(scale);
        }
    }
    None
}

fn decode_text_height_with_source(
    raw: &[u8],
    class_name: &str,
    entity_mode: Option<u8>,
    point: crate::domains::tarch_binary::TchPoint,
    stream_start: Option<i64>,
) -> Option<(f64, Option<f64>, Option<&'static str>)> {
    let up = class_name.to_ascii_uppercase();
    if !(up == "TCH_TEXT" || up == "TCH_MTEXT") {
        return None;
    }
    if let Some(stream_start) = stream_start {
        if point.end_bit + 2 >= stream_start {
            return None;
        }
    }
    let scaled = read_bit_double_at(raw, point.end_bit)?;
    if !scaled.is_finite() || scaled <= 0.0 || scaled > 1000.0 {
        return None;
    }
    // A sparse Tianzheng object omits default-valued fields. In the measured T8
    // layout paper-space entities (entity_mode=1) store their final paper height,
    // while model/block-owned entities (2/0) use the drawing annotation scale; the
    // common omitted default for these T8 objects is 1:100. Keep paper entities at
    // scale 1 so paper-space sheet text is not inflated by the model annotation scale.
    if let Some(scale) = find_annotation_scale(raw, point.start_bit) {
        let height = scaled * scale;
        return (height.is_finite() && height > 0.0 && height < 1.0e7)
            .then_some((height, Some(scale), Some("inline_scale")));
    }
    let default_scale = match entity_mode {
        Some(1) => 1.0,
        Some(0) | Some(2) => 100.0,
        _ => 1.0,
    };
    // When no inline annotation scale is stored and the raw height already exceeds
    // 50 paper units (strictly above physical sheet text heights in mm, inches, or
    // metres), the value is already in model units and must not be multiplied again
    // by the omitted default scale.
    if default_scale > 1.0 && scaled > 50.0 {
        return Some((scaled, Some(1.0), Some("model_height")));
    }
    let height = scaled * default_scale;
    let source = if default_scale > 1.0 {
        Some("default_scale")
    } else {
        None
    };
    (height.is_finite() && height > 0.0 && height < 1.0e7)
        .then_some((height, Some(default_scale), source))
}

#[cfg(test)]
fn decode_text_height(
    raw: &[u8],
    class_name: &str,
    entity_mode: Option<u8>,
    point: crate::domains::tarch_binary::TchPoint,
    stream_start: Option<i64>,
) -> Option<f64> {
    decode_text_height_with_source(raw, class_name, entity_mode, point, stream_start)
        .map(|(h, _, _)| h)
}

/// Decode the deterministic portions of a raw binary Tianzheng object: its string
/// stream, sparse property map and readable annotation text. Position recovery uses
/// the reverse-engineered compressed point triple shape and is therefore marked as
/// experimental until every class layout is mapped field-by-field.
pub fn decode_binary_tarch_entity(ent: &EntityType) -> Option<TarchDecodedEntity> {
    decode_binary_tarch_entity_scaled(ent, 1.0)
}

fn decode_dwg_tarch_single_scan(
    dxf_name: &str,
    raw: &[u8],
    dwg_handle_bits: i64,
    version: Option<acadrust::types::DxfVersion>,
    entity_mode: Option<u8>,
    scales: DocScales,
) -> Option<TarchDecodedEntity> {
    let payload_start = version
        .and_then(|ver| crate::domains::tarch_tch::common_payload_start(raw, dwg_handle_bits, ver));
    let mut cached_stream: Option<Option<(i64, i64)>> = None;
    let stream_end_bit = (raw.len() as i64 * 8 - dwg_handle_bits.max(0)).max(0);
    if version.is_some()
        && payload_start.is_some_and(|ps| crate::domains::tarch_tch::is_t20_0c13_header(raw, ps))
    {
        let stream = crate::domains::tarch_binary::find_string_stream(raw, stream_end_bit);
        cached_stream = Some(stream);
        if let Some(dec) =
            crate::domains::tarch_tch::decode_entity_with_stream(dxf_name, raw, payload_start, stream)
        {
            return Some(dec);
        }
    }
    if let (Some(ver), Some(ps)) = (version, payload_start) {
        if let Some(space) =
            crate::domains::tarch_space::decode_space_entity_at(dxf_name, raw, ps, ver)
        {
            return Some(space);
        }
        if let Some(legacy) =
            crate::domains::tarch_legacy::decode_legacy_entity(dxf_name, raw, ps, ver)
        {
            return Some(legacy);
        }
        if let Some(text) =
            crate::domains::tarch_legacy_text::decode_legacy_text(dxf_name, raw, ps, ver)
        {
            return Some(text);
        }
        if let Some(elev) =
            crate::domains::tarch_legacy_elev::decode_legacy_elevation(dxf_name, raw, ps, ver)
        {
            return Some(elev);
        }
        if let Some(cd) =
            crate::domains::tarch_legacy_col_dim::decode_legacy_col_or_dim(dxf_name, raw, ps, ver)
        {
            return Some(cd);
        }
        if let Some(sym) =
            crate::domains::tarch_legacy_symb::decode_legacy_symbol(dxf_name, raw, ps, ver)
        {
            return Some(sym);
        }
        if let Some(ac21) =
            crate::domains::tarch_legacy_ac1021::decode_ac1021_entity(dxf_name, raw, ps, ver)
        {
            return Some(ac21);
        }
        if let Some(annot) =
            crate::domains::tarch_legacy_annot::decode_legacy_annot(dxf_name, raw, ps, ver)
        {
            return Some(annot);
        }
        if let Some(ml) =
            crate::domains::tarch_legacy_mleader::decode_legacy_mleader_or_axis(dxf_name, raw, ps, ver)
        {
            return Some(ml);
        }
        if let Some(mep) =
            crate::domains::tarch_legacy_mep::decode_legacy_mep(dxf_name, raw, ps, ver)
        {
            return Some(mep);
        }
        if let Some(eq_arch) =
            crate::domains::tarch_legacy_eq_arch::decode_legacy_eq_or_arch(dxf_name, raw, ps, ver)
        {
            return Some(eq_arch);
        }
        if let Some(tail) =
            crate::domains::tarch_legacy_tail::decode_legacy_tail(dxf_name, raw, ps, ver)
        {
            return Some(tail);
        }
        if let Some(rare) =
            crate::domains::tarch_legacy_rare::decode_legacy_rare(dxf_name, raw, ps, ver)
        {
            return Some(rare);
        }
    }
    let stream = cached_stream
        .unwrap_or_else(|| crate::domains::tarch_binary::find_string_stream(raw, stream_end_bit));
    if version.is_some() {
        if let Some(dec) =
            crate::domains::tarch_tch::decode_entity_with_stream(dxf_name, raw, payload_start, stream)
        {
            return Some(dec);
        }
    }
    decode_binary_tarch_fields_with_stream(dxf_name, raw, entity_mode, scales, Some(stream))
}

pub fn decode_binary_tarch_entity_scaled(
    ent: &EntityType,
    dim_scale: f64,
) -> Option<TarchDecodedEntity> {
    decode_binary_tarch_entity_with_scales(ent, DocScales::mm(dim_scale))
}

fn decode_binary_tarch_entity_with_scales(
    ent: &EntityType,
    scales: DocScales,
) -> Option<TarchDecodedEntity> {
    let EntityType::Unknown(u) = ent else {
        return None;
    };
    let raw = u.raw_dwg_data.as_ref()?;
    let mut decoded = decode_dwg_tarch_single_scan(
        &u.dxf_name,
        raw,
        u.dwg_handle_bits,
        u.dwg_source_version,
        u.common.entity_mode,
        scales,
    )?;
    decoded.handle = format!("{:X}", u.common.handle.value());
    decoded.layer = u.common.layer.clone();
    enrich_annotation_label(&mut decoded);
    Some(decoded)
}

/// Paper height of TCH_DIMENSION2 label text in millimetres; multiplied by the
/// object-level drawing scale to give the label height in drawing units.
const DIMENSION2_LABEL_PAPER_HEIGHT_MM: f64 = 3.0;

/// Build a TCH_DIMENSION2 entity from the 2007+ trailing-stream generation.
/// Measurements come only from `extract_dimension2_run_stream`, or — for TZArch
/// V7.0 objects (datamap GUID) whose strict reading is `NotFound` — from
/// `extract_dimension2_run_t7`; an `Ambiguous` strict reading is never retried,
/// and there is no fallback geometry when both fail. The offset and label height are scaled by
/// the object's own scale field only — never by the host `$DIMSCALE` — and
/// stay `None` when that scale is unresolved.
///
/// Failure reasons are reported in the typed fields
/// `dimension_run_unavailable_reason` and `dimline_offset_unavailable_reason`,
/// and the resolved scale in `object_scale` / `object_scale_source`; none of
/// them is ever written into `properties`.
fn dimension2_stream_entity(
    dxf_name: &str,
    kind: TarchEntityKind,
    raw: &[u8],
    payload: &crate::domains::tarch_binary::TchBinaryPayload,
    stream_start_bit: i64,
) -> TarchDecodedEntity {
    let mut entity = TarchDecodedEntity {
        properties: payload.properties.clone(),
        text_items: payload.text_items.clone(),
        ..empty_tarch_entity(dxf_name, kind, "tch_binary_stream_dimension2")
    };
    use crate::domains::tarch_binary::{
        extract_dimension2_run_stream, extract_dimension2_run_t7, Dimension2StreamFailure,
    };
    // The T7.0 reading is consulted only when the strict reading found no candidate at all
    // AND the object carries the TZArch V7.0 datamap GUID. An `Ambiguous` strict result
    // (two runs, or a tie) is final: T7 reads a superset of the strict layout and must never
    // pick one of several strict runs. Pre-T7 objects keep the strict path untouched.
    let strict = extract_dimension2_run_stream(raw, stream_start_bit);
    let run = match strict {
        Err(Dimension2StreamFailure::NotFound) if has_t7_datamap_guid(payload) => {
            extract_dimension2_run_t7(raw, stream_start_bit)
        }
        other => other,
    };
    match run {
        Ok(run) => {
            entity.start = Some(run.anchor);
            entity.center = Some(run.anchor);
            entity.direction_rad = Some(run.direction);
            entity.object_scale = run.object_scale;
            entity.object_scale_source = run.object_scale_source.map(|s| s.as_str().to_string());
            match run.dimline_offset() {
                Ok(offset) => entity.dimline_offset = Some(offset),
                Err(reason) => entity.dimline_offset_unavailable_reason = Some(reason.to_string()),
            }
            entity.height = run
                .object_scale
                .map(|s| DIMENSION2_LABEL_PAPER_HEIGHT_MM * s)
                .filter(|h| h.is_finite() && *h > 0.0);
            // Candidate override texts; acceptance (count match and non-empty
            // entries) is decided by `dimension_chain`.
            entity.measurement_labels = payload.text_items.iter().map(|t| t.trim().to_string()).collect();
            entity.measurements = run.segments;
        }
        Err(failure) => {
            entity.dimension_run_unavailable_reason = Some(failure.reason().to_string());
        }
    }
    entity
}

/// Plugin-internal binary decode core: depends only on the raw payload bytes and the
/// class name, never on the host application's entity representation, so the same
/// code path serves both the kernel hook adapter and the `CustomObjectEnabler` plugin
/// interface. Handle and layer are left empty; the caller stamps them on.
pub fn decode_binary_tarch_fields(
    dxf_name: &str,
    raw: &[u8],
    entity_mode: Option<u8>,
    dim_scale: f64,
) -> Option<TarchDecodedEntity> {
    decode_binary_tarch_fields_with_stream(dxf_name, raw, entity_mode, DocScales::mm(dim_scale), None)
}

struct BinaryDecodeCtx<'a> {
    dxf_name: &'a str,
    raw: &'a [u8],
    kind: TarchEntityKind,
    payload: &'a crate::domains::tarch_binary::TchBinaryPayload,
    stream_start: Option<i64>,
}

struct BinaryAnchorFields {
    first: Option<[f64; 2]>,
    second: Option<[f64; 2]>,
    label: Option<String>,
    height: Option<f64>,
    object_scale: Option<f64>,
    object_scale_source: Option<&'static str>,
}

fn decode_binary_dimension2(ctx: &BinaryDecodeCtx<'_>) -> Option<TarchDecodedEntity> {
    // TCH_DIMENSION2 is decoded before the string-content guard because its
    // measurements are binary fields, not stream text. The trailing-stream
    // (2007+) generation goes to `dimension2_stream_entity` and never falls
    // through to the generic point scan.
    if ctx.payload.trailing_stream_generation {
        let stream_start = ctx.payload.stream.as_ref().map(|s| s.start_bit)?;
        return Some(dimension2_stream_entity(
            ctx.dxf_name,
            ctx.kind,
            ctx.raw,
            ctx.payload,
            stream_start,
        ));
    }
    let stream_carrying_measurements = ctx
        .payload
        .text_items
        .iter()
        .any(|t| !t.trim().is_empty() && t.trim().parse::<f64>().is_ok());
    if stream_carrying_measurements {
        return None;
    }
    let run = crate::domains::tarch_binary::extract_dimension2_run_inline(ctx.raw)?;
    Some(TarchDecodedEntity {
        start: Some(run.anchor),
        center: Some(run.anchor),
        properties: ctx.payload.properties.clone(),
        direction_rad: Some(run.direction),
        dimline_offset: Some(run.dimline_offset),
        measurements: run.segments,
        ..empty_tarch_entity(ctx.dxf_name, ctx.kind, "tch_binary_inline_dimension2")
    })
}

fn decode_binary_anchor_and_height(
    ctx: &BinaryDecodeCtx<'_>,
    points: &[crate::domains::tarch_binary::TchPoint],
    entity_mode: Option<u8>,
    dim_scale: f64,
) -> BinaryAnchorFields {
    // Raw adjacent-double scanning is validated only on the 2007+ trailing-stream
    // generation. In the inline single-byte generation the whole payload is dense
    // binary without a stream boundary, and accidental adjacent f64 pairs decode
    // into astronomic anchors that explode the drawing frame.
    let scan_raw_positions = |kind_matches: bool, even_if_triples: bool| {
        if (!points.is_empty() && !even_if_triples) || !kind_matches || ctx.payload.inline_generation
        {
            return None;
        }
        Some(crate::domains::tarch_binary::scan_raw_xy_positions_before(
            ctx.raw,
            ctx.stream_start.unwrap_or(ctx.raw.len() as i64 * 8),
        ))
    };
    let raw_elevation_point =
        scan_raw_positions(matches!(ctx.kind, TarchEntityKind::Elevation), false)
            .and_then(|v| v.first().copied());
    // T20 multileader raw-double family stores the anchor as adjacent uncompressed
    // f64 pairs followed by the stored paper text height as a compressed BitDouble.
    let raw_ml_point =
        scan_raw_positions(ctx.dxf_name.eq_ignore_ascii_case("TCH_MULTILEADER"), true).and_then(
            |v| {
                let mut large: Vec<_> = v
                    .into_iter()
                    .filter(|p| {
                        p.x.abs().max(p.y.abs()) > 1.0e4
                            && p.height_after.is_some_and(|h| (0.5..=20.0).contains(&h))
                    })
                    .collect();
                if let Some(max_mag) = large
                    .iter()
                    .map(|p| p.x.abs().max(p.y.abs()))
                    .reduce(f64::max)
                {
                    let floor = max_mag * 1.0e-3;
                    large.retain(|p| p.x.abs().max(p.y.abs()) >= floor);
                }
                large.last().copied()
            },
        );
    let first = raw_ml_point
        .map(|p| [p.x, p.y])
        .or_else(|| points.first().map(|p| [p.x, p.y]))
        .or_else(|| raw_elevation_point.map(|p| [p.x, p.y]));
    let second = points.get(1).map(|p| [p.x, p.y]);
    let label =
        if ctx.dxf_name.eq_ignore_ascii_case("TCH_MULTILEADER") && ctx.payload.text_items.len() > 1
        {
            Some(normalize_tarch_label_text(&ctx.payload.text_items.join("\n")))
        } else {
            choose_binary_label(ctx.kind, &ctx.payload.text_items)
                .map(|s| normalize_tarch_label_text(&s))
        };
    let (height, object_scale, object_scale_source) = if raw_ml_point.is_some() {
        let h_opt = raw_ml_point.and_then(|p| p.height_after).and_then(|paper| {
            let scale = if entity_mode == Some(1) {
                1.0
            } else if dim_scale.is_finite() && dim_scale > 0.0 {
                dim_scale
            } else {
                1.0
            };
            let h = paper * scale;
            (h.is_finite() && h > 0.0 && h < 1.0e7).then_some((h, Some(scale), Some("dim_scale")))
        });
        match h_opt {
            Some((h, sc, src)) => (Some(h), sc, src),
            None => (None, None, None),
        }
    } else if let Some((h, sc, src)) = points.first().and_then(|p| {
        decode_text_height_with_source(ctx.raw, ctx.dxf_name, entity_mode, *p, ctx.stream_start)
    }) {
        (Some(h), sc, src)
    } else {
        (raw_elevation_point.and_then(|p| p.height_after), None, None)
    };
    BinaryAnchorFields {
        first,
        second,
        label,
        height,
        object_scale,
        object_scale_source,
    }
}

fn prune_pipe_polyline_verts(mut verts: Vec<[f64; 2]>) -> Vec<[f64; 2]> {
    verts.dedup_by(|a, b| (a[0] - b[0]).abs() < 1e-6 && (a[1] - b[1]).abs() < 1e-6);
    if verts.len() >= 2 {
        let (mut x0, mut y0, mut x1, mut y1) =
            (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
        for v in &verts {
            x0 = x0.min(v[0]);
            y0 = y0.min(v[1]);
            x1 = x1.max(v[0]);
            y1 = y1.max(v[1]);
        }
        let extent = (x1 - x0).hypot(y1 - y0);
        if extent > 1e-9 {
            let drop_last = if let Some((&last, head)) = verts.split_last() {
                let seg_dist = |p: &[f64; 2], a: &[f64; 2], b: &[f64; 2]| {
                    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
                    let len2 = dx * dx + dy * dy;
                    if len2 < 1e-12 {
                        return (p[0] - a[0]).hypot(p[1] - a[1]);
                    }
                    let t = (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len2).clamp(0.0, 1.0);
                    (p[0] - (a[0] + t * dx)).hypot(p[1] - (a[1] + t * dy))
                };
                let on_run = if head.len() >= 2 {
                    head.windows(2)
                        .map(|w| seg_dist(&last, &w[0], &w[1]))
                        .fold(f64::INFINITY, f64::min)
                } else if let Some(&h0) = head.first() {
                    (h0[0] - last[0]).hypot(h0[1] - last[1])
                } else {
                    f64::INFINITY
                };
                on_run < extent * 0.15
            } else {
                false
            };
            if drop_last {
                verts.pop();
            }
        }
    }
    // Real pipe runs are axis-aligned polylines whose vertices share an X or Y
    // ordinate with a sibling; isolated noise vertices are removed.
    if verts.len() >= 2 {
        let share = |i: usize, vs: &[[f64; 2]]| {
            vs.iter().enumerate().any(|(j, o)| {
                j != i && ((vs[i][0] - o[0]).abs() < 1e-6 || (vs[i][1] - o[1]).abs() < 1e-6)
            })
        };
        let mut i = 0;
        while i < verts.len() && verts.len() >= 2 {
            if share(i, &verts) {
                i += 1;
            } else {
                verts.remove(i);
            }
        }
    }
    if verts.len() >= 3 {
        verts = crate::domains::tarch_binary::trim_diagonal_outlier_bookends(verts);
    }
    if verts.len() == 2 {
        let axis =
            (verts[0][0] - verts[1][0]).abs() < 1e-6 || (verts[0][1] - verts[1][1]).abs() < 1e-6;
        if !axis {
            verts.clear();
        }
    }
    verts
}

fn decode_binary_pipe_polyline(
    ctx: &BinaryDecodeCtx<'_>,
    first: Option<[f64; 2]>,
) -> (Vec<[f64; 2]>, Option<[f64; 2]>, Option<[f64; 2]>, Option<[f64; 2]>) {
    if ctx.payload.inline_generation {
        let trip_loose = crate::domains::tarch_binary::scan_pipe_vertex_triples_before(
            ctx.raw,
            (ctx.raw.len() * 8) as i64,
        );
        return if let Some(run) = crate::domains::tarch_binary::extract_inline_pipe_run(&trip_loose)
        {
            let s = run.first().copied();
            let e = run.last().copied();
            (run, s, e, s)
        } else {
            (Vec::new(), None, None, None)
        };
    }
    let scan_limit = ctx.stream_start.unwrap_or(ctx.raw.len() as i64 * 8);
    let triples =
        crate::domains::tarch_binary::scan_pipe_vertex_triples_before(ctx.raw, scan_limit);
    let mut pts = crate::domains::tarch_binary::points_from_triples(&triples, None, 0.0);
    pts.retain(|p| p.order == "xyz");
    pts.sort_by_key(|p| p.start_bit);
    if let Some(max_mag) = pts.iter().map(|p| p.x.abs().max(p.y.abs())).reduce(f64::max) {
        if max_mag > 1.0e4 {
            let floor = max_mag * 1.0e-3;
            pts.retain(|p| p.x.abs().max(p.y.abs()) >= floor);
        }
    }
    let mut uniq: Vec<crate::domains::tarch_binary::TchPoint> = Vec::new();
    for p in pts {
        if uniq
            .iter()
            .any(|q| (q.x - p.x).abs() < 1e-6 && (q.y - p.y).abs() < 1e-6)
        {
            continue;
        }
        uniq.push(p);
    }
    let verts = prune_pipe_polyline_verts(uniq.iter().map(|p| [p.x, p.y]).collect());
    if verts.len() >= 2 {
        let s = verts.first().copied();
        let e = verts.last().copied();
        (verts, s, e, first)
    } else {
        (Vec::new(), None, None, first)
    }
}

fn decode_binary_multileader_polyline(
    ctx: &BinaryDecodeCtx<'_>,
    first: Option<[f64; 2]>,
    height: Option<f64>,
) -> (Vec<[f64; 2]>, Option<[f64; 2]>, Option<[f64; 2]>, Option<[f64; 2]>) {
    let scan_limit = ctx.stream_start.unwrap_or(ctx.raw.len() as i64 * 8);
    let run = if ctx.payload.inline_generation {
        Vec::new()
    } else {
        crate::domains::tarch_binary::scan_contiguous_xy_run_before(ctx.raw, scan_limit)
    };
    const BOILERPLATE: [f64; 6] = [4.000081, 4.187572, 5.750077, 5.875073, 4.375064, 3.781277];
    let is_boilerplate = |v: f64| BOILERPLATE.iter().any(|&c| (v.abs() - c).abs() < 1e-3);
    let mut verts: Vec<[f64; 2]> = run
        .into_iter()
        .filter(|p| !(is_boilerplate(p[0]) && is_boilerplate(p[1])))
        .collect();
    verts.dedup_by(|a, b| (a[0] - b[0]).abs() < 1e-6 && (a[1] - b[1]).abs() < 1e-6);
    if verts.len() >= 2 {
        let (mut x0, mut y0, mut x1, mut y1) =
            (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
        for v in &verts {
            x0 = x0.min(v[0]);
            y0 = y0.min(v[1]);
            x1 = x1.max(v[0]);
            y1 = y1.max(v[1]);
        }
        let span = (x1 - x0).hypot(y1 - y0);
        if span > 1e-6 && multileader_leader_is_anchored(&verts, first, height) {
            let s = verts.first().copied();
            let e = verts.last().copied();
            return (verts, s, e, first);
        }
    }
    (Vec::new(), None, None, first)
}

fn extract_pipe_outer_and_thick(raw: &[u8], stream_start: Option<i64>) -> Option<(f64, f64)> {
    let read_native =
        |bit: i64| crate::domains::tarch_binary::TchBitReader::new(raw, bit).read_raw_double();
    let stream_bits = stream_start.unwrap_or(raw.len() as i64 * 8);
    let scan_end = stream_bits.min(2048) - 64;
    let mut candidates: Vec<(f64, f64)> = Vec::new();
    let mut bit = 0i64;
    while bit < scan_end {
        if bit + 86 + 64 >= stream_bits {
            break;
        }
        let stream_rel = stream_bits - bit;
        if !(850..=1150).contains(&stream_rel) {
            bit += 1;
            continue;
        }
        // 100.0 is the documented format constant of this payload family, never a real outer diameter.
        if let Some(outer) =
            read_native(bit).filter(|v| (20.0..=2000.0).contains(v) && (*v - 100.0).abs() > 1e-9)
        {
            if let Some(thick) = read_native(bit + 86).filter(|v| (1.0..=20.0).contains(v)) {
                if !candidates
                    .iter()
                    .any(|(o, t)| (*o - outer).abs() < 1e-6 && (*t - thick).abs() < 1e-6)
                {
                    candidates.push((outer, thick));
                }
            }
        }
        bit += 1;
    }
    const STANDARD_OUTER: &[f64] = &[
        21.3, 26.9, 33.7, 42.4, 48.3, 60.3, 76.1, 88.9, 114.3, 139.7, 168.3, 108.0, 133.0, 159.0,
        219.0, 273.0, 325.0, 377.0, 426.0, 480.0, 530.0, 630.0,
    ];
    let standard_hit = candidates
        .iter()
        .find(|(o, _)| STANDARD_OUTER.iter().any(|s| (s - o).abs() < 0.05));
    match (standard_hit, candidates.len()) {
        (Some(pair), _) => Some(*pair),
        (None, 1) => candidates
            .first()
            .copied()
            .filter(|(o, _)| o.fract().abs() > 1e-9 || *o > 300.0),
        _ => None,
    }
}

/// Datamap GUID carried in the trailing string stream of every TZArch V7.0
/// (`AC1032`) annotator object whose readable payload lives in compressed
/// binary fields instead of ordinary lexical properties. Gating the relaxed T7
/// guards on this marker keeps the strict pre-T7 decoding paths (including
/// their outlier-rejection tests) completely untouched.
fn has_t7_datamap_guid(payload: &crate::domains::tarch_binary::TchBinaryPayload) -> bool {
    const GUID: &str = "{209943AA-4212-4AFA-BB0C-AB88470D5E81}";
    payload
        .stream
        .as_ref()
        .is_some_and(|st| st.entries.iter().any(|e| e.text == GUID))
}

/// Link length, in millimetres, between consecutive vertices of a T7.0 compressed run when no
/// text height is known (also the box half-width of the densest-cluster search).
const T7_LINK_MM: f64 = 1.0e4;
/// Shortest link, in millimetres, when the link follows the text height.
const T7_MIN_LINK_MM: f64 = 1.0e3;
/// Vertices sampled by the densest-cluster search, bounding it to `O(k²)` on huge runs.
const T7_DENSEST_SAMPLE: usize = 256;

#[inline]
fn t7_near(a: [f64; 2], b: [f64; 2], lim: f64) -> bool {
    (a[0] - b[0]).abs() <= lim && (a[1] - b[1]).abs() <= lim
}

/// Vertex with the most neighbours within `half_width`, over an even sample of at most
/// [`T7_DENSEST_SAMPLE`] vertices.
fn t7_densest_vertex(verts: &[[f64; 2]], half_width: f64) -> Option<[f64; 2]> {
    let step = verts.len().div_ceil(T7_DENSEST_SAMPLE).max(1);
    let sample: Vec<[f64; 2]> = verts.iter().step_by(step).copied().collect();
    (0..sample.len())
        .max_by_key(|&i| (0..sample.len()).filter(|&j| i != j && t7_near(sample[i], sample[j], half_width)).count())
        .map(|i| sample[i])
}

/// T7.0 geometry-only classes carry their polyline in compressed point triples rather than
/// lexical properties. A raw bit-aligned scan can also lock onto isolated format/header
/// doubles at million-scale coordinates, so keep only the run chained to the decoded anchor
/// (or the densest point cluster when no anchor was resolved): starting from the vertex
/// nearest that reference, walk both ways and keep each vertex within one link of the last
/// kept one. A long path array or leader therefore stays whole however far it reaches, while
/// a stray far from its neighbours drops out. Links are millimetre constants converted with
/// `unit_scale` (or 100 glyphs of the decoded text height). Never synthesize a center from a
/// stray vertex.
fn t7_compressed_run(
    points: &[crate::domains::tarch_binary::TchPoint],
    anchor: &BinaryAnchorFields,
    unit_scale: f64,
) -> (Vec<[f64; 2]>, Option<[f64; 2]>, Option<[f64; 2]>, Option<[f64; 2]>) {
    let unit = if unit_scale.is_finite() && unit_scale > 0.0 { unit_scale } else { 1.0 };
    let verts: Vec<[f64; 2]> = points.iter().map(|p| [p.x, p.y]).collect();
    let link = anchor
        .height
        .filter(|h| h.is_finite() && *h > 0.0)
        .map_or(T7_LINK_MM * unit, |h| (h * 100.0).max(T7_MIN_LINK_MM * unit));
    let reference = anchor.first.or_else(|| t7_densest_vertex(&verts, T7_LINK_MM * unit));
    let cleaned = match reference {
        Some(r) => t7_chain_from(&verts, r, link),
        None => verts,
    };
    if cleaned.is_empty() {
        return (Vec::new(), None, None, anchor.first);
    }
    let s = cleaned.first().copied();
    let e = cleaned.last().copied();
    (cleaned, s, e, anchor.first.or(s))
}

/// Vertices chained to `reference`, in their original order (see [`t7_compressed_run`]).
fn t7_chain_from(verts: &[[f64; 2]], reference: [f64; 2], link: f64) -> Vec<[f64; 2]> {
    let dist = |p: [f64; 2]| (p[0] - reference[0]).abs().max((p[1] - reference[1]).abs());
    let Some(seed) = (0..verts.len())
        .filter(|&i| t7_near(verts[i], reference, link))
        .min_by(|&a, &b| dist(verts[a]).total_cmp(&dist(verts[b])))
    else {
        return Vec::new();
    };
    let mut keep = vec![false; verts.len()];
    keep[seed] = true;
    let mut last = verts[seed];
    for (i, &p) in verts.iter().enumerate().skip(seed + 1) {
        if t7_near(p, last, link) {
            keep[i] = true;
            last = p;
        }
    }
    last = verts[seed];
    for (i, &p) in verts.iter().enumerate().take(seed).rev() {
        if t7_near(p, last, link) {
            keep[i] = true;
            last = p;
        }
    }
    verts.iter().zip(keep).filter_map(|(p, k)| k.then_some(*p)).collect()
}

/// Display label of a T7.0 geometry-only object: its longest non-blank text item, single-line.
fn t7_longest_text_label(text_items: &[String]) -> Option<String> {
    text_items
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .max_by_key(|s| s.chars().count())
        .map(|s| s.replace("\r\n", " ").replace(['\n', '\r'], " "))
}

fn decode_binary_tarch_fields_with_stream(
    dxf_name: &str,
    raw: &[u8],
    entity_mode: Option<u8>,
    scales: DocScales,
    precomputed_stream: Option<Option<(i64, i64)>>,
) -> Option<TarchDecodedEntity> {
    let kind = classify_tarch_class(dxf_name)?;
    let payload =
        crate::domains::tarch_binary::decode_binary_payload_with_stream(raw, precomputed_stream);
    let stream_start = if payload.inline_generation {
        None
    } else {
        payload.stream.as_ref().map(|s| s.start_bit)
    };
    let ctx = BinaryDecodeCtx {
        dxf_name,
        raw,
        kind,
        payload: &payload,
        stream_start,
    };
    if kind == TarchEntityKind::Dimension && dxf_name.eq_ignore_ascii_case("TCH_DIMENSION2") {
        if let Some(dim2) = decode_binary_dimension2(&ctx) {
            return Some(dim2);
        }
    }
    // Tianzheng T7.0 (T20) annotator classes store only the datamap+GUID marker
    // records in their trailing string stream; their readable payload (composing
    // specification, leader callout) and/or geometry are carried in the compressed
    // binary fields. They must still be decoded when the lexical property/text
    // filter returns no keys, otherwise valid objects would be reported as
    // `binary_no_semantic_record`.
    let upper = dxf_name.to_ascii_uppercase();
    let geometry_only_class = has_t7_datamap_guid(&payload)
        && matches!(
            upper.as_str(),
            "TCH_COORD" | "TCH_RUPTURE" | "TCH_PATH_ARRAY" | "TCH_COMPOSING" | "TCH_MULTILEADER"
        );
    if payload.stream.is_none()
        || (!geometry_only_class
            && payload.text_items.is_empty()
            && payload.properties.is_empty())
    {
        return None;
    }
    let points = binary_points(&payload, stream_start, kind);
    let anchor = decode_binary_anchor_and_height(&ctx, &points, entity_mode, scales.dim_scale);
    let (polyline, start, end, center) = match kind {
        TarchEntityKind::Pipe => decode_binary_pipe_polyline(&ctx, anchor.first),
        _ if geometry_only_class && (upper == "TCH_COMPOSING" || upper == "TCH_PATH_ARRAY") => {
            t7_compressed_run(&points, &anchor, scales.unit_scale)
        }
        _ if upper == "TCH_MULTILEADER" => {
            let (verts, s, e, c) =
                decode_binary_multileader_polyline(&ctx, anchor.first, anchor.height);
            if verts.is_empty() && geometry_only_class {
                t7_compressed_run(&points, &anchor, scales.unit_scale)
            } else {
                (verts, s, e, c)
            }
        }
        TarchEntityKind::Column => {
            if let Some(outline) = crate::domains::tarch_binary::scan_outline_polygon(raw) {
                let verts = crate::domains::tarch_binary::tessellate_outline(&outline, 16);
                if verts.len() >= 2 {
                    let s = verts.first().copied();
                    let e = verts.last().copied();
                    (verts, s, e, s)
                } else {
                    (Vec::new(), None, None, anchor.first)
                }
            } else {
                (Vec::new(), None, None, anchor.first)
            }
        }
        TarchEntityKind::Text
        | TarchEntityKind::Elevation
        | TarchEntityKind::Equipment
        | TarchEntityKind::PipeFitting
        | TarchEntityKind::Dimension
        | TarchEntityKind::Symbol => (Vec::new(), None, None, anchor.first),
        _ => (Vec::new(), anchor.first, anchor.second, anchor.first),
    };
    let mut properties = payload.properties;
    if kind == TarchEntityKind::Pipe {
        if let Some((outer, thick)) = extract_pipe_outer_and_thick(raw, stream_start) {
            properties.insert("PIPE_OUTER_DN".to_string(), Some(trim_float(outer)));
            properties.insert("PIPE_THICK".to_string(), Some(trim_float(thick)));
        }
    }
    let label = match anchor.label {
        Some(l) if !l.trim().is_empty() => Some(l),
        _ if geometry_only_class => t7_longest_text_label(&payload.text_items),
        other => other,
    };
    Some(TarchDecodedEntity {
        experimental_heuristic: anchor.first.is_some(),
        start,
        end,
        center,
        height: anchor.height,
        label,
        properties,
        text_items: payload.text_items,
        points: polyline,
        object_scale: anchor.object_scale,
        object_scale_source: anchor.object_scale_source.map(str::to_string),
        ..empty_tarch_entity(dxf_name, kind, "dwg_binary_payload")
    })
}

/// Per-kind counters of [`TarchDecodeReport`].
#[derive(Debug, Default, Clone, Copy)]
struct KindTally {
    walls: usize,
    openings: usize,
    columns: usize,
    axes: usize,
    elevations: usize,
    others: usize,
}

impl KindTally {
    fn add(&mut self, kind: TarchEntityKind) {
        match kind {
            TarchEntityKind::Wall => self.walls += 1,
            TarchEntityKind::Opening => self.openings += 1,
            TarchEntityKind::Column => self.columns += 1,
            TarchEntityKind::Axis => self.axes += 1,
            TarchEntityKind::Elevation => self.elevations += 1,
            _ => self.others += 1,
        }
    }
}

/// Trace record for a `TCH_*` unknown entity neither its DXF codes nor its DWG payload decoded.
fn undecoded_unknown_entity(ent: &EntityType, u: &acadrust::entities::UnknownEntity) -> TarchUndecoded {
    let dwg_bytes = u.raw_dwg_data.as_ref().map(|raw| raw.len());
    let dxf_code_count = u.raw_dxf_codes.as_ref().map_or(0, |codes| codes.len());
    let reason = if dwg_bytes.unwrap_or(0) > 0 {
        "binary_no_semantic_record"
    } else if dxf_code_count != 0 {
        "dxf_no_semantic_record"
    } else {
        "no_payload"
    };
    TarchUndecoded {
        handle: format!("{:X}", ent.common().handle.value()),
        layer: ent.common().layer.clone(),
        dxf_class: u.dxf_name.clone(),
        reason,
        dwg_bytes,
        dxf_code_count,
        has_proxy_graphics: false,
    }
}

/// Extract the deterministic readable text payload embedded in a binary DWG proxy stream
/// (without blind unaligned float scanning) so TianZheng axis bubbles, door/window tags, and
/// elevation labels are preserved for downstream AEC semantics. Returns the first usable
/// label and whether the proxy carried any text bytes at all.
fn proxy_text_payload_label(p: &acadrust::entities::ProxyEntityData) -> (Option<String>, bool) {
    let mut text_bytes: Vec<u8> = Vec::new();
    for rec in &p.text_payload.records {
        text_bytes.extend_from_slice(&rec.data);
    }
    if text_bytes.is_empty() {
        return (None, false);
    }
    let decoded = match std::str::from_utf8(&text_bytes) {
        Ok(s) => s.to_string(),
        Err(_) => encoding_rs::GB18030.decode(&text_bytes).0.into_owned(),
    };
    let label = decoded
        .split(|c: char| c == '\0' || c == '\r' || c == '\n')
        .map(str::trim)
        .find(|s| {
            s.len() >= 2
                && s.len() <= 64
                && !s.chars().any(|c| c.is_control() || c == '\u{FFFD}')
                && s.chars().any(|c| c.is_alphanumeric() || ('\u{4E00}'..='\u{9FFF}').contains(&c))
        })
        .map(str::to_string);
    (label, true)
}

/// Scan a `CadDocument` for TianZheng (`TCH_*` / `TDb*`) custom entities and decode
/// their core geometric & semantic records (especially when `PROXYGRAPHICS=0`).
pub fn decode_tarch_entities(doc: &CadDocument) -> TarchDecodeReport {
    let unit_scale = mm_to_doc_scale(doc);
    let dim_scale = doc.header.dim_scale;
    let mut entities: Vec<TarchDecodedEntity> = Vec::new();
    let mut undecoded = Vec::new();
    let mut total_tarch_entities = 0usize;
    let mut proxy_graphics_missing = 0usize;
    let mut tally = KindTally::default();

    for ent in doc.entities() {
        match ent {
            EntityType::Unknown(u) => {
                let Some(kind) = classify_tarch_class(&u.dxf_name) else {
                    continue;
                };
                total_tarch_entities += 1;
                proxy_graphics_missing += 1;
                tally.add(kind);
                if let Some(ref codes) = u.raw_dxf_codes {
                    if let Some(dec) = decode_from_dxf_codes(
                        format!("{:X}", ent.common().handle.value()),
                        u.dxf_name.clone(),
                        kind,
                        ent.common().layer.clone(),
                        false,
                        codes,
                        unit_scale,
                    ) {
                        entities.push(dec);
                        continue;
                    }
                }
                match decode_binary_tarch_entity_with_scales(ent, DocScales { dim_scale, unit_scale }) {
                    Some(dec) => entities.push(dec),
                    None => undecoded.push(undecoded_unknown_entity(ent, u)),
                }
            }
            EntityType::Extended(ext) => {
                let ExtendedEntityData::Proxy(p) = &ext.data else {
                    continue;
                };
                let class_name = p.dxf_subclass.as_str();
                let Some(kind) = classify_tarch_class(class_name) else {
                    continue;
                };
                let handle = format!("{:X}", ent.common().handle.value());
                let layer = ent.common().layer.clone();
                total_tarch_entities += 1;
                let has_gfx = !p.graphics.records.is_empty() && p.graphics.bit_count > 0;
                if !has_gfx {
                    proxy_graphics_missing += 1;
                }
                tally.add(kind);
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
                let (clean_label, has_text_bytes) = proxy_text_payload_label(p);
                if clean_label.is_some() {
                    entities.push(TarchDecodedEntity {
                        handle,
                        layer,
                        has_proxy_graphics: has_gfx,
                        label: clean_label,
                        ..empty_tarch_entity(class_name, kind, "dwg_proxy_text_payload")
                    });
                } else {
                    undecoded.push(TarchUndecoded {
                        handle,
                        layer,
                        dxf_class: class_name.to_string(),
                        reason: if has_text_bytes {
                            "proxy_no_usable_text"
                        } else {
                            "proxy_no_text_payload"
                        },
                        dwg_bytes: None,
                        dxf_code_count: p.dxf_data.len(),
                        has_proxy_graphics: has_gfx,
                    });
                }
            }
            _ => {}
        }
    }

    for ent in &mut entities {
        enrich_annotation_label(ent);
    }
    let decoded_count = entities.len();
    debug_assert_eq!(total_tarch_entities, decoded_count + undecoded.len());
    TarchDecodeReport {
        total_tarch_entities,
        undecoded,
        proxy_graphics_missing,
        decoded_count,
        walls: tally.walls,
        openings: tally.openings,
        columns: tally.columns,
        axes: tally.axes,
        elevations: tally.elevations,
        others: tally.others,
        entities,
        unit_scale,
    }
}

#[inline]
fn finite_positive(v: f64) -> bool {
    v.is_finite() && v > 0.0
}

#[inline]
fn finite_pt(p: [f64; 2]) -> bool {
    p[0].is_finite() && p[1].is_finite()
}

fn parse_prop_f64(e: &TarchDecodedEntity, key: &str) -> Option<f64> {
    e.properties
        .get(key)
        .and_then(|v| v.as_deref())
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|&v| finite_positive(v))
}

fn circle_pts_deterministic(center: [f64; 2], radius: f64) -> Vec<[f64; 2]> {
    let segs = cad_kernel::curves::ArcStepPolicy::SceneDeterministic
        .steps(std::f64::consts::TAU, radius);
    (0..segs)
        .map(|i| {
            let a = (i as f64) * std::f64::consts::TAU / (segs as f64);
            [center[0] + radius * a.cos(), center[1] + radius * a.sin()]
        })
        .collect()
}

fn paper_radius_world(e: &TarchDecodedEntity) -> Option<f64> {
    let pr = parse_prop_f64(e, "paper_radius")?;
    let sc = e.object_scale.filter(|&s| finite_positive(s))?;
    let r = pr * sc;
    finite_positive(r).then_some(r)
}

fn axis_label_bubble_radius(e: &TarchDecodedEntity) -> Option<f64> {
    parse_prop_f64(e, "bubble_radius")
        .or_else(|| e.object_scale.filter(|&s| finite_positive(s)).map(|s| 4.0 * s))
}

fn symbol_circle_radius(e: &TarchDecodedEntity) -> Option<f64> {
    e.width
        .filter(|&v| finite_positive(v))
        .or_else(|| paper_radius_world(e))
}

fn mep_half_size(e: &TarchDecodedEntity) -> Option<f64> {
    e.width
        .filter(|&v| finite_positive(v))
        .map(|w| w * 0.5)
        .or_else(|| e.object_scale.filter(|&s| finite_positive(s)).map(|s| 1.5 * s))
}

fn valve_bowtie_pts(center: [f64; 2], hw: f64, dir_rad: f64) -> Vec<[f64; 2]> {
    let hh = hw * 0.6;
    let (s, c) = dir_rad.sin_cos();
    let place = |x: f64, y: f64| [center[0] + x * c - y * s, center[1] + x * s + y * c];
    vec![
        place(-hw, -hh),
        place(-hw, hh),
        place(hw, -hh),
        place(hw, hh),
    ]
}

fn rotated_rect_pts(center: [f64; 2], w: f64, h: f64, rot_rad: f64) -> Vec<[f64; 2]> {
    let (hw, hh) = (w * 0.5, h * 0.5);
    let (s, c) = rot_rad.sin_cos();
    let place = |x: f64, y: f64| [center[0] + x * c - y * s, center[1] + x * s + y * c];
    vec![
        place(-hw, -hh),
        place(hw, -hh),
        place(hw, hh),
        place(-hw, hh),
    ]
}

fn equipment_outline_pts(e: &TarchDecodedEntity) -> Option<Vec<[f64; 2]>> {
    let center = e.center.filter(|&p| finite_pt(p))?;
    if let (Some(w), Some(h)) = (
        e.width.filter(|&v| finite_positive(v)),
        e.height.filter(|&v| finite_positive(v)),
    ) {
        let rot = e
            .rotation_deg
            .map(f64::to_radians)
            .or(e.direction_rad)
            .unwrap_or(0.0);
        return Some(rotated_rect_pts(center, w, h, rot));
    }
    let r = e
        .width
        .filter(|&v| finite_positive(v))
        .map(|w| w * 0.5)
        .or_else(|| e.object_scale.filter(|&sc| finite_positive(sc)).map(|sc| 2.0 * sc))?;
    Some(circle_pts_deterministic(center, r))
}

fn detail_polylines_bbox_rect(
    polys: &[crate::protocol::CustomPolyline],
) -> Option<Vec<[f64; 2]>> {
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    for poly in polys {
        for &pt in &poly.points {
            if !finite_pt(pt) {
                return None;
            }
            x0 = x0.min(pt[0]);
            y0 = y0.min(pt[1]);
            x1 = x1.max(pt[0]);
            y1 = y1.max(pt[1]);
        }
    }
    if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
        return None;
    }
    Some(vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]])
}

fn other_or_symbol_outline(e: &TarchDecodedEntity) -> Option<(Vec<[f64; 2]>, bool, f32)> {
    let cls = e.dxf_class.to_ascii_uppercase();
    if e.kind == TarchEntityKind::Symbol {
        if e.points.len() >= 2 {
            return Some((e.points.clone(), false, 0.9));
        }
        if cls == "TCH_DRAWINGINDEX" || cls == "TCH_NORTHTHUMB" {
            let center = e.center.filter(|&p| finite_pt(p))?;
            let r = symbol_circle_radius(e)?;
            return Some((circle_pts_deterministic(center, r), true, 0.9));
        }
        return None;
    }
    if cls == "TCH_SHEET" && !e.detail_polylines.is_empty() {
        return Some((detail_polylines_bbox_rect(&e.detail_polylines)?, true, 1.0));
    }
    if cls == "TCH_SPACE" && e.points.len() >= 3 {
        return Some((e.points.clone(), true, 0.8));
    }
    if matches!(
        cls.as_str(),
        "TCH_MOUNTROOF"
            | "TCH_RECTSTAIR"
            | "TCH_PARALLELSTAIR"
            | "TCH_BALCONY"
            | "TCH_STEP"
            | "TCH_SLAB"
            | "TCH_APRON"
    ) && e.points.len() >= 3
    {
        return Some((e.points.clone(), true, 1.0));
    }
    if matches!(cls.as_str(), "TCH_HANDRAIL" | "TCH_PATH_ARRAY") && e.points.len() >= 2 {
        return Some((e.points.clone(), false, 0.9));
    }
    if matches!(cls.as_str(), "TCH_RECT" | "TCH_ERRORMSG") {
        let center = e.center.filter(|&p| finite_pt(p))?;
        let w = e.width.filter(|&v| finite_positive(v))?;
        let h = e.height.filter(|&v| finite_positive(v))?;
        let rot = e.rotation_deg.unwrap_or(0.0).to_radians();
        return Some((rotated_rect_pts(center, w, h, rot), true, 0.9));
    }
    if cls == "TCH_EFITTING" {
        return Some((equipment_outline_pts(e)?, true, 0.9));
    }
    if matches!(cls.as_str(), "TCH_CABLETRY" | "TCH_CUT" | "TCH_COMPOSING") {
        return Some((vec![e.start?, e.end?], false, 1.0));
    }
    if cls == "TCH_DRAWINGINDEX" {
        let center = e.center.filter(|&p| finite_pt(p))?;
        let r = symbol_circle_radius(e)?;
        return Some((circle_pts_deterministic(center, r), true, 0.9));
    }
    None
}

/// Reuse native CAD dimensions across scene extraction, framing and rendering.
pub(crate) fn outline(e: &TarchDecodedEntity) -> Option<crate::protocol::CustomOutline> {
    use crate::protocol::CustomOutline;
    let positive = |v: &f64| finite_positive(*v);
    let (points, closed, width_mul) = match e.kind {
        TarchEntityKind::Wall => {
            if e.points.len() >= 3 && e.points.iter().flatten().all(|v| v.is_finite()) {
                return Some(CustomOutline {
                    points: e.points.clone(),
                    closed: true,
                    width_mul: 1.0,
                });
            }
            let (a, b) = (e.start?, e.end?);
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            let length = dx.hypot(dy);
            if !positive(&length) {
                return None;
            }
            let factor = e.thickness.filter(positive)? / (2.0 * length);
            let (nx, ny) = (-dy * factor, dx * factor);
            (
                vec![
                    [a[0] + nx, a[1] + ny],
                    [b[0] + nx, b[1] + ny],
                    [b[0] - nx, b[1] - ny],
                    [a[0] - nx, a[1] - ny],
                ],
                true,
                1.0,
            )
        }
        TarchEntityKind::Axis => {
            if e.dxf_class.eq_ignore_ascii_case("TCH_AXIS_LABEL") {
                let center = e.center.filter(|&p| finite_pt(p))?;
                let r = axis_label_bubble_radius(e)?;
                (circle_pts_deterministic(center, r), true, 0.85)
            } else {
                (vec![e.start?, e.end?], false, 0.75)
            }
        }
        TarchEntityKind::Column | TarchEntityKind::Opening => {
            if e.kind == TarchEntityKind::Column && e.points.len() >= 2 {
                if e.points.iter().flatten().all(|v| v.is_finite()) {
                    return Some(CustomOutline {
                        points: e.points.clone(),
                        closed: true,
                        width_mul: 1.0,
                    });
                }
            }
            let [cx, cy] = e.center?;
            let hw = e.width.filter(positive)? * 0.5;
            let (s, c) = e.rotation_deg.unwrap_or(0.0).to_radians().sin_cos();
            let place = |x: f64, y: f64| [cx + x * c - y * s, cy + x * s + y * c];
            if e.kind == TarchEntityKind::Opening {
                (vec![place(-hw, 0.0), place(hw, 0.0)], false, 1.0)
            } else {
                let hh = e.height.filter(positive)? * 0.5;
                (
                    vec![
                        place(-hw, -hh),
                        place(hw, -hh),
                        place(hw, hh),
                        place(-hw, hh),
                    ],
                    true,
                    1.0,
                )
            }
        }
        TarchEntityKind::Elevation => {
            let [x, y] = e.center?;
            let h = e.height.filter(positive)?;
            (vec![[x, y], [x - h * 0.6, y + h], [x + h * 0.6, y + h]], true, 0.9)
        }
        TarchEntityKind::Pipe => {
            if e.points.len() >= 2 {
                (e.points.clone(), false, 1.0)
            } else {
                (vec![e.start?, e.end?], false, 1.0)
            }
        }
        TarchEntityKind::PipeFitting => {
            let center = e.center.filter(|&p| finite_pt(p))?;
            let r = mep_half_size(e)?;
            if e.dxf_class.eq_ignore_ascii_case("TCH_PIPEVALVE") {
                (
                    valve_bowtie_pts(center, r, e.direction_rad.unwrap_or(0.0)),
                    true,
                    0.9,
                )
            } else {
                (circle_pts_deterministic(center, r), true, 0.9)
            }
        }
        TarchEntityKind::Equipment => (equipment_outline_pts(e)?, true, 0.9),
        TarchEntityKind::Dimension => {
            if e.dxf_class.eq_ignore_ascii_case("TCH_RADIUSDIM")
                || (e.start.is_some()
                    && e.end.is_some()
                    && matches!(
                        e.dxf_class.to_ascii_uppercase().as_str(),
                        "TCH_VPIPEDIM" | "TCH_HVACDIMENSION" | "TCH_WIREDIM2" | "TCH_PIPEMULTDIM"
                    ))
            {
                (vec![e.start?, e.end?], false, 0.9)
            } else {
                return None;
            }
        }
        TarchEntityKind::Other | TarchEntityKind::Symbol => other_or_symbol_outline(e)?,
        TarchEntityKind::Text => return None,
    };
    points
        .iter()
        .flatten()
        .all(|p| p.is_finite())
        .then_some(CustomOutline {
            points,
            closed,
            width_mul,
        })
}

fn plain_stroke(
    points: Vec<[f64; 2]>,
    closed: bool,
    width_mul: f32,
) -> crate::protocol::CustomStroke {
    crate::protocol::CustomStroke {
        points,
        closed,
        width_mul,
        constant_width_world: 0.0,
        force_solid: false,
    }
}

fn elevation_symbol_height(e: &TarchDecodedEntity) -> Option<f64> {
    e.height
        .filter(|&v| finite_positive(v))
        .or_else(|| e.object_scale.filter(|&s| finite_positive(s)).map(|s| 3.5 * s))
}

fn resolve_label_height(
    e: &TarchDecodedEntity,
    doc_dim_scale: f64,
    is_paper_space: bool,
) -> f64 {
    // Only annotation/text entities store text height in `e.height`.
    // Physical elements (Wall, Opening, Column, Pipe, Equipment) store 3D
    // extrusion/opening heights (e.g. 2100 mm door height), not font sizes.
    let height_is_text = matches!(
        e.kind,
        TarchEntityKind::Text
            | TarchEntityKind::Elevation
            | TarchEntityKind::Dimension
            | TarchEntityKind::Symbol
            | TarchEntityKind::Axis
    );
    if height_is_text {
        if let Some(h) = e.height.filter(|&v| finite_positive(v)) {
            return h;
        }
    }
    if is_paper_space && e.object_scale_source.as_deref() == Some("inline_object_scale") {
        return 2.5;
    }
    if let Some(sc) = e.object_scale.filter(|&s| finite_positive(s)) {
        return 2.5 * sc;
    }
    let ds = if is_paper_space {
        1.0
    } else if doc_dim_scale.is_finite() && doc_dim_scale > 0.0 {
        doc_dim_scale.max(1.0)
    } else {
        1.0
    };
    2.5 * ds
}

fn push_dimension_chain_renderable(
    e: &TarchDecodedEntity,
    doc_dim_scale: f64,
    is_paper_space: bool,
    out: &mut crate::protocol::DecodedCustomRenderable,
) {
    use crate::protocol::{CustomStroke, CustomTextSpan};
    let Some(chain) = e.dimension_chain() else {
        return;
    };
    let n = chain.dimline.len();
    if n < 2 {
        return;
    }
    out.strokes
        .push(plain_stroke(vec![chain.dimline[0], chain.dimline[n - 1]], false, 1.0));
    if !chain.degraded {
        for (m, d) in chain.measured.iter().zip(chain.dimline.iter()) {
            out.strokes.push(plain_stroke(vec![*m, *d], false, 1.0));
        }
    }
    let text_height = chain.label_height.unwrap_or_else(|| {
        const FALLBACK_PAPER_HEIGHT_MM: f64 = 3.0;
        if is_paper_space {
            FALLBACK_PAPER_HEIGHT_MM
        } else {
            let ds = if doc_dim_scale.is_finite() && doc_dim_scale > 0.0 {
                doc_dim_scale.max(1.0)
            } else {
                1.0
            };
            FALLBACK_PAPER_HEIGHT_MM * ds
        }
    });
    let dir = e.direction_rad.unwrap_or(0.0);
    if dir.is_finite() && finite_positive(text_height) {
        let tick_half = 0.35 * text_height;
        let (ts, tc) = (dir + std::f64::consts::FRAC_PI_4).sin_cos();
        let (dx, dy) = (tick_half * tc, tick_half * ts);
        for &pt in &chain.dimline {
            if finite_pt(pt) {
                out.strokes.push(CustomStroke {
                    points: vec![[pt[0] - dx, pt[1] - dy], [pt[0] + dx, pt[1] + dy]],
                    closed: false,
                    width_mul: 1.5,
                    constant_width_world: 0.0,
                    force_solid: false,
                });
            }
        }
    }
    let label_rot = crate::protocol::upright_rotation_rad(dir);
    for (mid, content) in &chain.labels {
        if finite_pt(*mid) && !content.trim().is_empty() {
            out.texts.push(CustomTextSpan {
                text: content.clone(),
                anchor: *mid,
                height: text_height,
                rotation_rad: label_rot,
                align_x: 0.5,
                align_y: 0.0,
                wrap_width: None,
                box_height: None,
                line_step: None,
                width_factor: None,
            });
        }
    }
}

fn push_pipe_stroke(
    e: &TarchDecodedEntity,
    out: &mut crate::protocol::DecodedCustomRenderable,
) -> bool {
    let pts: Vec<[f64; 2]> = if e.points.len() >= 2 {
        e.points.clone()
    } else if let (Some(a), Some(b)) = (e.start, e.end) {
        vec![a, b]
    } else {
        return false;
    };
    if !pts.iter().all(|&p| finite_pt(p)) {
        return false;
    }
    let total_len: f64 = pts
        .windows(2)
        .map(|w| (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]))
        .sum();
    let meter_scale = e.object_scale.is_some_and(|s| s.is_finite() && s > 0.0 && s < 1.0);
    let raw_w = e.thickness.or(e.width).filter(|&v| finite_positive(v));
    let constant_width_world = match raw_w {
        Some(w) if !meter_scale && finite_positive(total_len) && w <= total_len * 0.25 => w,
        _ => 0.0,
    };
    out.strokes.push(crate::protocol::CustomStroke {
        points: pts,
        closed: false,
        width_mul: 1.8,
        constant_width_world,
        force_solid: false,
    });
    true
}

fn push_norththumb_renderable(
    e: &TarchDecodedEntity,
    out: &mut crate::protocol::DecodedCustomRenderable,
) -> bool {
    use crate::protocol::{CustomStroke, CustomTextSpan};
    let (Some(center), Some(r)) = (e.center.filter(|&p| finite_pt(p)), symbol_circle_radius(e))
    else {
        return false;
    };
    let ang = e.rotation_deg.unwrap_or(0.0).to_radians();
    let u = [ang.cos(), ang.sin()];
    let perp = [-ang.sin(), ang.cos()];
    out.strokes
        .push(plain_stroke(circle_pts_deterministic(center, r), true, 0.9));
    out.strokes.push(plain_stroke(
        vec![
            [center[0] - r * u[0], center[1] - r * u[1]],
            [center[0] + r * u[0], center[1] + r * u[1]],
        ],
        false,
        1.2,
    ));
    let base = [center[0] + r * 0.45 * u[0], center[1] + r * 0.45 * u[1]];
    let tip = [center[0] + r * u[0], center[1] + r * u[1]];
    let hw = r * 0.16;
    out.strokes.push(CustomStroke {
        points: vec![
            tip,
            [base[0] + hw * perp[0], base[1] + hw * perp[1]],
            [base[0] - hw * perp[0], base[1] - hw * perp[1]],
        ],
        closed: true,
        width_mul: 1.0,
        constant_width_world: 0.0,
        force_solid: true,
    });
    // Ratio derived from verified r = 12 * scale geometry on TianZheng north arrows.
    let text_h = 5.0 * (r / 12.0);
    let anchor = [
        center[0] + (r + text_h) * u[0],
        center[1] + (r + text_h) * u[1],
    ];
    if finite_positive(text_h) && finite_pt(anchor) {
        out.texts.push(CustomTextSpan {
            text: "北".to_string(),
            anchor,
            height: text_h,
            rotation_rad: crate::protocol::upright_rotation_rad(
                ang - std::f64::consts::FRAC_PI_2,
            ),
            align_x: 0.5,
            align_y: 0.5,
            wrap_width: None,
            box_height: None,
            line_step: None,
            width_factor: None,
        });
    }
    true
}

fn push_symbol_strokes(
    e: &TarchDecodedEntity,
    cls: &str,
    scale_ctx: (f64, bool),
    out: &mut crate::protocol::DecodedCustomRenderable,
) -> bool {
    if cls == "TCH_AXIS_LABEL" {
        if let (Some(c), Some(r)) = (
            e.center.filter(|&p| finite_pt(p)),
            axis_label_bubble_radius(e),
        ) {
            out.strokes
                .push(plain_stroke(circle_pts_deterministic(c, r), true, 0.85));
        }
        // Always claim TCH_AXIS_LABEL so renderable never falls back to a [start, end] ray.
        return true;
    }
    if cls == "TCH_NORTHTHUMB" {
        return push_norththumb_renderable(e, out);
    }
    if cls == "TCH_ELEVATION" {
        let (Some([x, y]), Some(h)) = (
            e.center.filter(|&p| finite_pt(p)),
            elevation_symbol_height(e),
        ) else {
            return false;
        };
        let bar_chars = e
            .label
            .as_deref()
            .map_or(3usize, |s| s.trim().chars().count().max(3));
        let bar_ext = h * 0.6 * bar_chars as f64;
        out.strokes.push(plain_stroke(
            vec![[x, y], [x - h * 0.6, y + h], [x + h * 0.6, y + h]],
            true,
            0.9,
        ));
        out.strokes.push(plain_stroke(
            vec![[x - h * 0.6, y + h], [x + h * 0.6 + bar_ext, y + h]],
            false,
            0.9,
        ));
        return true;
    }
    if cls == "TCH_DRAWINGINDEX" {
        let (Some([cx, cy]), Some(r)) = (
            e.center.filter(|&p| finite_pt(p)),
            symbol_circle_radius(e),
        ) else {
            return false;
        };
        out.strokes
            .push(plain_stroke(circle_pts_deterministic([cx, cy], r), true, 0.9));
        out.strokes
            .push(plain_stroke(vec![[cx - r, cy], [cx + r, cy]], false, 0.9));
        return true;
    }
    if cls == "TCH_INDEXPOINTER" {
        let mut emitted = false;
        if e.points.len() >= 2 && e.points.iter().all(|&p| finite_pt(p)) {
            out.strokes.push(plain_stroke(e.points.clone(), false, 0.9));
            emitted = true;
        }
        if let (Some(c), Some(r)) = (e.center.filter(|&p| finite_pt(p)), paper_radius_world(e)) {
            out.strokes
                .push(plain_stroke(circle_pts_deterministic(c, r), true, 0.9));
            emitted = true;
        }
        return emitted;
    }
    if cls == "TCH_COORD" {
        if e.points.len() >= 2 && e.points.iter().all(|&p| finite_pt(p)) {
            let mut pts = e.points.clone();
            if pts.len() == 2 {
                let (p0, p2) = (pts[0], pts[1]);
                let h = resolve_label_height(e, scale_ctx.0, scale_ctx.1);
                let max_chars = e
                    .label
                    .as_deref()
                    .map_or(10usize, |s| {
                        s.split('\n')
                            .map(|l| l.trim_end().chars().count())
                            .max()
                            .unwrap_or(10)
                            .max(6)
                    });
                let dir_x = if p2[0] >= p0[0] { 1.0 } else { -1.0 };
                let shelf_len = max_chars as f64 * h * 0.62;
                if finite_positive(shelf_len) {
                    pts.push([p2[0] + dir_x * shelf_len, p2[1]]);
                }
            }
            out.strokes.push(plain_stroke(pts, false, 0.9));
            return true;
        }
        return false;
    }
    if e.kind == TarchEntityKind::PipeFitting {
        let (Some(center), Some(r)) = (e.center.filter(|&p| finite_pt(p)), mep_half_size(e))
        else {
            return false;
        };
        let dir = e.direction_rad.unwrap_or(0.0);
        if cls == "TCH_PIPEVALVE" {
            out.strokes
                .push(plain_stroke(valve_bowtie_pts(center, r, dir), true, 0.9));
        } else {
            let (s, c) = dir.sin_cos();
            out.strokes
                .push(plain_stroke(circle_pts_deterministic(center, r), true, 0.9));
            out.strokes.push(plain_stroke(
                vec![
                    [center[0] - r * c, center[1] - r * s],
                    [center[0] + r * c, center[1] + r * s],
                ],
                false,
                0.8,
            ));
            out.strokes.push(plain_stroke(
                vec![
                    [center[0] + r * s, center[1] - r * c],
                    [center[0] - r * s, center[1] + r * c],
                ],
                false,
                0.8,
            ));
        }
        return true;
    }
    if e.kind == TarchEntityKind::Equipment {
        if let Some(pts) = equipment_outline_pts(e) {
            out.strokes.push(plain_stroke(pts, true, 0.9));
            return true;
        }
    }
    false
}

/// Keep genuine axis/origin points. Misaligned text fields may yield *normal*
/// IEEE-754 values such as 1e-185; checking is_normal() alone misses these.
fn valid_annotation_point(p: [f64; 2]) -> bool {
    p.into_iter().all(|v| v == 0.0 || (1e-100..1e12).contains(&v.abs()))
}

/// R2: prefer the upstream decoder's labels. Synthesize a display label only
/// from coherent items or an entire numeric chain; never backfill coordinates.
fn enrich_annotation_label(e: &mut TarchDecodedEntity) {
    for pt in [&mut e.start, &mut e.end, &mut e.center] {
        if pt.is_some_and(|p| !valid_annotation_point(p)) {
            *pt = None;
        }
    }
    if e.label.as_deref().is_some_and(|s| !s.trim().is_empty()) {
        return;
    }
    // Only annotation families carry display text in `text_items`. Walls, openings,
    // columns and MEP objects (`TCH_PIPE`, valves, equipment) store internal catalog/style
    // IDs there (e.g. `TWTSYS(00000386)`); synthesizing a label from them would paint the
    // IDs via `push_label_texts` and feed them to room-text binding. Their labels, if any,
    // come only from the upstream decoder.
    if !matches!(
        e.kind,
        TarchEntityKind::Symbol | TarchEntityKind::Dimension | TarchEntityKind::Text
    ) {
        return;
    }
    let items: Vec<String> = e
        .text_items
        .iter()
        .map(|s| s.trim())
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 120
                && !s.chars().any(|c| c.is_control() || c == '\u{FFFD}')
        })
        .map(str::to_string)
        .collect();
    let has_chain = e.dimension_chain().is_some();
    if !items.is_empty() && (!has_chain || items.len() == e.measurements.len()) {
        e.label = Some(items.join(" "));
        return;
    }
    if has_chain && e.measurements.iter().all(|v| v.is_finite() && v.abs() < 1e9) {
        let vals: Vec<String> = e
            .measurements
            .iter()
            .map(|v| crate::protocol::format_dimension_label(*v))
            .collect();
        if !vals.is_empty() {
            e.label = Some(vals.join("+"));
        }
    }
}

fn push_label_texts(
    e: &TarchDecodedEntity,
    cls: &str,
    scale_ctx: (f64, bool),
    out: &mut crate::protocol::DecodedCustomRenderable,
) {
    use crate::protocol::CustomTextSpan;
    for span in &e.extra_texts {
        if finite_pt(span.anchor) && finite_positive(span.height) && !span.text.trim().is_empty() {
            out.texts.push(span.clone());
        }
    }
    // MEP catalog labels store internal TArch block/style IDs (e.g. `<name>(00000628)-00000366`,
    // `TWTSYS(00000386)`) rather than visible drawing annotations; keep them in `TarchEnabler`
    // semantic_props and `TarchDecodedEntity.label`, never paint them over pipes/valves.
    if e.dimension_chain().is_some()
        || matches!(
            cls,
            "TCH_NORTHTHUMB" | "TCH_PIPEVALVE" | "TCH_PIPEFITTING" | "TCH_EQUIPMENT"
        )
    {
        return;
    }
    let Some(label) = e.label.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return;
    };
    // The decoder already placed this text as `extra_texts` (sheet titles, 0c13 arrow/section
    // labels, index bubbles). `enrich_annotation_label` may synthesize the same words from
    // `text_items` for semantics; painting them again at `center` would duplicate the text.
    let spans: Vec<&str> = e.extra_texts.iter().map(|t| t.text.trim()).collect();
    if !spans.is_empty() && (spans.contains(&label) || spans.join(" ") == label) {
        return;
    }
    if cls == "TCH_COORD" {
        let Some(anchor) = e.end.or(e.center).filter(|&p| finite_pt(p)) else {
            return;
        };
        let height = resolve_label_height(e, scale_ctx.0, scale_ctx.1);
        let align_x = if e.points.len() >= 2 && e.points[1][0] < e.points[0][0] {
            1.0_f32
        } else {
            0.0_f32
        };
        let lines: Vec<&str> = label
            .split('\n')
            .map(str::trim_end)
            .filter(|l| !l.is_empty())
            .collect();
        for (idx, line) in lines.iter().enumerate() {
            let (dy, align_y) = if lines.len() >= 2 && idx == 0 {
                (height * 0.15, 0.0_f32)
            } else if lines.len() >= 2 && idx == 1 {
                (-height * 0.15, 1.0_f32)
            } else {
                (-(idx as f64) * height * 1.5, 0.0_f32)
            };
            out.texts.push(CustomTextSpan {
                text: (*line).to_string(),
                anchor: [anchor[0], anchor[1] + dy],
                height,
                rotation_rad: 0.0,
                align_x,
                align_y,
                wrap_width: None,
                box_height: None,
                line_step: None,
                width_factor: None,
            });
        }
        return;
    }
    let (anchor, align_x, align_y) = if cls == "TCH_AXIS_LABEL" {
        (e.center, 0.5_f32, 0.5_f32)
    } else if cls == "TCH_ELEVATION" {
        let shifted = match (
            e.center.filter(|&p| finite_pt(p)),
            elevation_symbol_height(e),
        ) {
            (Some([x, y]), Some(h)) => Some([x + h * 0.6, y + h * 1.15]),
            _ => e.center,
        };
        (shifted, 0.0_f32, 0.0_f32)
    } else if cls == "TCH_DRAWINGINDEX" || cls == "TCH_INDEXPOINTER" {
        (e.center, 0.5_f32, 0.5_f32)
    } else if cls == "TCH_DRAWINGNAME" {
        (e.center.or(e.start), 0.5_f32, 0.0_f32)
    } else {
        (e.center.or(e.start), 0.0_f32, 0.0_f32)
    };
    let Some(anchor) = anchor.filter(|&p| finite_pt(p)) else {
        return;
    };
    let height = resolve_label_height(e, scale_ctx.0, scale_ctx.1);
    let rot = crate::protocol::upright_rotation_rad(e.rotation_deg.unwrap_or(0.0).to_radians());
    let (nx, ny) = (rot.sin(), -rot.cos());
    let line_step = height * 1.5;
    for (idx, line) in label.split('\n').enumerate() {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        out.texts.push(CustomTextSpan {
            text: line.to_string(),
            anchor: [
                anchor[0] + idx as f64 * line_step * nx,
                anchor[1] + idx as f64 * line_step * ny,
            ],
            height,
            rotation_rad: rot,
            align_x,
            align_y,
            wrap_width: None,
            box_height: None,
            line_step: None,
            width_factor: None,
        });
    }
}

/// Single-source-of-truth vector strokes and positioned text spans for a decoded
/// TianZheng custom entity, shared across `SceneIR`, `render`, and `TarchEnabler`.
pub(crate) fn renderable(
    e: &TarchDecodedEntity,
    doc_dim_scale: f64,
    is_paper_space: bool,
) -> crate::protocol::DecodedCustomRenderable {
    use crate::protocol::DecodedCustomRenderable;
    let mut out = DecodedCustomRenderable::default();
    let has_chain = e.dimension_chain().is_some();
    if has_chain {
        push_dimension_chain_renderable(e, doc_dim_scale, is_paper_space, &mut out);
    }
    let has_detail = !e.detail_polylines.is_empty();
    for poly in &e.detail_polylines {
        if poly.points.len() >= 2 && poly.points.iter().all(|&p| finite_pt(p)) {
            out.strokes.push(plain_stroke(poly.points.clone(), poly.closed, 1.0));
        }
    }
    let cls = e.dxf_class.to_ascii_uppercase();
    let specialized_done = if e.kind == TarchEntityKind::Pipe {
        push_pipe_stroke(e, &mut out)
    } else {
        push_symbol_strokes(e, &cls, (doc_dim_scale, is_paper_space), &mut out)
    };
    if !specialized_done && !has_detail && !has_chain {
        if let Some(shape) = outline(e) {
            out.strokes
                .push(plain_stroke(shape.points, shape.closed, shape.width_mul));
        } else if e.kind == TarchEntityKind::Text
            && e.points.len() >= 2
            && e.points.iter().all(|&p| finite_pt(p))
        {
            out.strokes.push(plain_stroke(e.points.clone(), false, 1.0));
        }
    }
    push_label_texts(e, &cls, (doc_dim_scale, is_paper_space), &mut out);
    out
}

/// Synthesize fallback `RichPrimitive` vector geometry for decoded TianZheng entities
/// that have `PROXYGRAPHICS=0` (double-line walls, columns, axis lines, openings, elevation markers).
pub fn synthesize_tarch_primitives(
    report: &TarchDecodeReport,
    styles: &mut StyleTable,
) -> Vec<RichPrimitive> {
    let mut out = Vec::new();
    for ent in &report.entities {
        // Entities carrying PROXYGRAPHICS render through the proxy fallback in
        // the production normalize path (`decode_single_tarch_dxf_entity_scaled`
        // declines them before decode), so synthesizing here as well would draw
        // every primitive twice. Binary-generation entities arrive as `Unknown`
        // records without extractable proxy graphics at all, which is why the
        // AC1018 corpus still renders: the guard never applies to them.
        if ent.has_proxy_graphics {
            continue;
        }
        let aci = match ent.kind {
            TarchEntityKind::Axis => 1,      // red axis
            TarchEntityKind::Wall => 7,      // wall outline
            TarchEntityKind::Opening => 3,   // green door/window
            TarchEntityKind::Column => 4,    // cyan column
            TarchEntityKind::Elevation => 2, // yellow elevation
            TarchEntityKind::Text => 7,
            TarchEntityKind::Pipe => 5,
            TarchEntityKind::PipeFitting => 3,
            TarchEntityKind::Equipment => 4,
            TarchEntityKind::Dimension => 2,
            TarchEntityKind::Symbol => 6,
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
            linetype_scale_bits: StyleEntry::encode_lt_scale(1.0),
        });
        if let Some(shape) = outline(ent) {
            out.push(RichPrimitive::StrokePolyline {
                pts: shape.points, closed: shape.closed, style: sid, width_mul: shape.width_mul,
                constant_width_world: 0., force_solid: false, explicit_dash_px: None, bezier_cubics: None, clip_id: None,
            });
        }
    }
    out
}

// ---------------------------------------------------------------------------
// `CustomObjectEnabler` plugin interface
// ---------------------------------------------------------------------------
//
// Every piece of Tianzheng decoding lives inside this domain module; the kernel
// only knows the plugin through the registered `CustomObjectEnabler` trait object.
// `TarchEnabler` is that plugin facade: it recognises Tianzheng custom classes and
// decodes their raw payloads into canonical primitives plus structured properties.

/// The Tianzheng custom object enabler plugin (`enabler-tarch`).
///
/// Consumes `CustomEntityRawView` (DXF group codes or raw DWG binary bytes,
/// optional `$DIMSCALE` and `entity_mode`) and emits canonical primitives plus
/// standardized three-axis capabilities and structured `semantic_props`
/// (including [`cad_plugin_api::ENABLER_RICH_RECORD_KEY`] and `decoded_from`)
/// through the single production `EnablerRegistry` dispatch path.
#[derive(Debug, Default, Clone, Copy)]
pub struct TarchEnabler;

fn decode_raw_view_binary(
    raw: &cad_plugin_api::CustomEntityRawView,
    dim_scale: f64,
) -> Option<TarchDecodedEntity> {
    if raw.raw_bytes.is_empty() {
        return None;
    }
    let version = raw
        .dwg_source_version
        .as_deref()
        .and_then(acadrust::types::DxfVersion::parse);
    decode_dwg_tarch_single_scan(
        &raw.dxf_name,
        &raw.raw_bytes,
        raw.dwg_handle_bits,
        version,
        raw.entity_mode,
        DocScales::of_raw_view(raw, dim_scale),
    )
}

fn decode_tarch_raw_view(
    raw: &cad_plugin_api::CustomEntityRawView,
    dim_scale: f64,
) -> Option<TarchDecodedEntity> {
    let decoded = if !raw.dxf_codes.is_empty() {
        classify_tarch_class(&raw.dxf_name).and_then(|kind| {
            decode_from_dxf_codes(
                format!("{:X}", raw.handle),
                raw.dxf_name.clone(),
                kind,
                raw.layer.clone(),
                !raw.raw_graphics_primitives.is_empty(),
                &raw.dxf_codes,
                1.0,
            )
        })
    } else {
        None
    };
    let mut decoded = decoded.or_else(|| decode_raw_view_binary(raw, dim_scale))?;
    enrich_annotation_label(&mut decoded);
    if decoded.handle.is_empty() {
        decoded.handle = format!("{:X}", raw.handle);
    }
    if decoded.layer.is_empty() {
        decoded.layer = raw.layer.clone();
    }
    Some(decoded)
}

impl cad_plugin_api::CustomObjectEnabler for TarchEnabler {
    fn id(&self) -> &'static str {
        "enabler-tarch"
    }

    fn matches_dxf_class(&self, dxf_name: &str, cpp_class_name: &str) -> bool {
        cad_enablers::is_tarch_class_name(dxf_name)
            || cad_enablers::is_tarch_class_name(cpp_class_name)
    }

    fn decode_rich_entity(
        &self,
        raw: &cad_plugin_api::CustomEntityRawView,
    ) -> cad_plugin_api::RichDecodeOutcome {
        let dim_scale = raw.dim_scale.unwrap_or(1.0);
        match decode_tarch_raw_view(raw, dim_scale) {
            Some(decoded) => cad_plugin_api::RichDecodeOutcome::Decoded(Box::new(decoded)),
            None => cad_plugin_api::RichDecodeOutcome::Empty,
        }
    }

    fn decode_entity(
        &self,
        raw: &cad_plugin_api::CustomEntityRawView,
    ) -> cad_plugin_api::EnablerOutput {
        use cad_enablers::enablers_impl::{
            build_enabler_output, classify_tarch_kind, EnablerOutputSpec,
        };
        use cad_plugin_api::CanonicalPrimitiveDto;
        let dim_scale = raw.dim_scale.unwrap_or(1.0);
        let decoded = decode_tarch_raw_view(raw, dim_scale);

        let d_up = raw.dxf_name.to_ascii_uppercase();
        let c_up = raw.cpp_class_name.to_ascii_uppercase();
        let kind_label = classify_tarch_kind(&d_up, &c_up);
        let mut extra = std::collections::BTreeMap::new();
        extra.insert(
            "xdata_apps".to_string(),
            serde_json::json!(raw.xdata.keys().cloned().collect::<Vec<_>>()),
        );
        extra.insert(
            "raw_bytes_len".to_string(),
            serde_json::json!(raw.raw_bytes.len()),
        );

        let Some(decoded) = decoded else {
            let has_xdata_native = raw.xdata.contains_key("__tarch_decoded__");
            let mut out = build_enabler_output(
                raw,
                EnablerOutputSpec {
                    enabler_name: "TarchEnabler",
                    enabler_id: self.id(),
                    vendor: "tarch",
                    kind_field: "entity_kind",
                    kind_value: kind_label,
                    cpp_fallback: None,
                    xdata_payload_key: "__tarch_decoded__",
                    has_semantics: has_xdata_native,
                    semantics_source: has_xdata_native.then_some("tarch_dxf_groups"),
                    has_native_geometry: has_xdata_native,
                },
                extra,
            );
            if out.warnings.is_empty() && raw.raw_graphics_primitives.is_empty() {
                out.warnings.push(
                    "tarch payload has no readable string stream or properties".to_string(),
                );
            }
            return out;
        };

        let has_native_geom =
            decoded.start.is_some() || decoded.center.is_some() || !decoded.points.is_empty();
        extra.insert(
            "tarch_kind".to_string(),
            serde_json::Value::String(format!("{:?}", decoded.kind)),
        );
        extra.insert(
            "dxf_class".to_string(),
            serde_json::Value::String(decoded.dxf_class.clone()),
        );
        if let Some(label) = &decoded.label {
            extra.insert("label".to_string(), serde_json::Value::String(label.clone()));
        }
        if let Some(height) = decoded.height {
            extra.insert("paper_height".to_string(), serde_json::json!(height));
        }
        for (key, value) in &decoded.properties {
            extra.insert(
                format!("prop:{key}"),
                match value {
                    Some(v) => serde_json::Value::String(v.clone()),
                    None => serde_json::Value::Null,
                },
            );
        }
        if !decoded.text_items.is_empty() {
            extra.insert(
                "text_items".to_string(),
                serde_json::json!(decoded.text_items),
            );
        }
        if let Ok(v) = serde_json::to_value(&decoded) {
            extra.insert(cad_plugin_api::ENABLER_RICH_RECORD_KEY.to_string(), v);
        }
        extra.insert(
            "decoded_from".to_string(),
            serde_json::Value::String(decoded.decoded_from.to_string()),
        );

        let mut out = build_enabler_output(
            raw,
            EnablerOutputSpec {
                enabler_name: "TarchEnabler",
                enabler_id: self.id(),
                vendor: "tarch",
                kind_field: "entity_kind",
                kind_value: kind_label,
                cpp_fallback: None,
                xdata_payload_key: "__tarch_decoded__",
                has_semantics: true,
                semantics_source: Some(decoded.decoded_from),
                has_native_geometry: has_native_geom,
            },
            extra,
        );

        if out.primitives.is_empty() {
            let layer = if raw.layer.is_empty() {
                None
            } else {
                Some(raw.layer.clone())
            };
            let expanded = renderable(&decoded, dim_scale, raw.entity_mode == Some(1));
            for stroke in expanded.strokes {
                if stroke.points.len() >= 2 {
                    out.primitives.push(CanonicalPrimitiveDto::Polyline2D {
                        points: stroke.points,
                        bulges: Vec::new(),
                        closed: stroke.closed,
                        layer: layer.clone(),
                        aci_color: None,
                        lineweight_mm: None,
                        linetype: None,
                    });
                }
            }
            for span in expanded.texts {
                out.primitives.push(CanonicalPrimitiveDto::Text {
                    position: span.anchor,
                    content: span.text,
                    height: span.height,
                    rotation_rad: span.rotation_rad,
                    layer: layer.clone(),
                    aci_color: None,
                });
            }
        }
        if decoded.experimental_heuristic {
            out.warnings
                .push("position recovery uses reverse-engineered scan heuristics".to_string());
        }
        out
    }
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
        doc.add_entity(EntityType::Unknown(Box::new(wall))).unwrap();

        // TCH_OPENING (door M1021)
        let mut door = UnknownEntity::new("TCH_OPENING");
        door.common.layer = "WINDOW".to_string();
        door.raw_dxf_codes = Some(vec![
            (10, "3000.0".to_string()),
            (20, "0.0".to_string()),
            (40, "1000.0".to_string()),
            (1, "M1021".to_string()),
        ]);
        doc.add_entity(EntityType::Unknown(Box::new(door))).unwrap();

        // TCH_COLUMN
        let mut col = UnknownEntity::new("TCH_COLUMN");
        col.common.layer = "COLUMN".to_string();
        col.raw_dxf_codes = Some(vec![
            (10, "0.0".to_string()),
            (20, "0.0".to_string()),
            (40, "500.0".to_string()),
            (41, "500.0".to_string()),
        ]);
        doc.add_entity(EntityType::Unknown(Box::new(col))).unwrap();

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
        doc.add_entity(EntityType::Unknown(Box::new(axis))).unwrap();

        // TCH_ELEVATION
        let mut elev = UnknownEntity::new("TCH_ELEVATION");
        elev.common.layer = "PUB_DIM".to_string();
        elev.raw_dxf_codes = Some(vec![
            (10, "2000.0".to_string()),
            (20, "2000.0".to_string()),
            (1, "±0.000".to_string()),
        ]);
        doc.add_entity(EntityType::Unknown(Box::new(elev))).unwrap();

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
        assert_eq!(prims.len(), 4);
        let elevation = report.entities.iter().find(|e| e.kind == TarchEntityKind::Elevation).unwrap();
        assert!(elevation.bbox_2d().is_none());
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
    struct TestBitWriter {
        bytes: Vec<u8>,
        bits: usize,
    }

    impl TestBitWriter {
        fn new() -> Self {
            Self {
                bytes: Vec::new(),
                bits: 0,
            }
        }

        fn bit(&mut self, bit: bool) {
            if self.bits % 8 == 0 {
                self.bytes.push(0);
            }
            if bit {
                let idx = self.bytes.len() - 1;
                self.bytes[idx] |= 0x80 >> (self.bits % 8);
            }
            self.bits += 1;
        }

        fn bits(&mut self, value: u64, count: usize) {
            for shift in (0..count).rev() {
                self.bit(((value >> shift) & 1) != 0);
            }
        }

        fn bit_short(&mut self, value: usize) {
            if value < 256 {
                self.bits(0b01, 2);
                self.bits(value as u64, 8);
            } else {
                self.bits(0b00, 2);
                self.bits((value & 0xff) as u64, 8);
                self.bits((value >> 8) as u64, 8);
            }
        }

        fn utf16_text(&mut self, text: &str) {
            let units: Vec<u16> = text.encode_utf16().collect();
            self.bit_short(units.len());
            for unit in units {
                self.bits((unit & 0xff) as u64, 8);
                self.bits((unit >> 8) as u64, 8);
            }
        }

        fn bit_double(&mut self, value: f64) {
            if value == 0.0 {
                self.bits(0b10, 2);
            } else if value == 1.0 {
                self.bits(0b01, 2);
            } else {
                self.bits(0b00, 2);
                for byte in value.to_le_bytes() {
                    self.bits(byte as u64, 8);
                }
            }
        }

        fn append(&mut self, other: &Self) {
            for bit in 0..other.bits {
                let byte = other.bytes[bit / 8];
                self.bit((byte & (0x80 >> (bit % 8))) != 0);
            }
        }

        fn u16_le(&mut self, value: usize) {
            self.bits((value & 0xff) as u64, 8);
            self.bits((value >> 8) as u64, 8);
        }
    }

    fn append_tarch_string_stream(out: &mut TestBitWriter, strings: &[&str]) {
        let mut stream = TestBitWriter::new();
        for text in strings {
            stream.utf16_text(text);
        }
        let size_bits = stream.bits;
        out.append(&stream);
        out.u16_le(size_bits);
        out.bit(true);
    }

    #[test]
    fn test_binary_bitpacked_text_entity_decode() {
        let mut raw = TestBitWriter::new();
        raw.bits(0, 32);
        raw.bit_double(100.0);
        raw.bits(0, 20);
        raw.bit_double(12345.25);
        raw.bit_double(6789.5);
        raw.bit_double(0.0);
        raw.bit_double(3.5);
        append_tarch_string_stream(
            &mut raw,
            &[
                "TDBXDATAMAP_BLOCK_BEGIN_",
                "PIPE_SYSTEM_NAME",
                "消防",
                "TDBXDATAMAP_BLOCK_END_",
                "测试AB",
            ],
        );

        let mut ent = UnknownEntity::new("TCH_TEXT");
        ent.common.layer = "TEXT".to_string();
        ent.raw_dwg_data = Some(raw.bytes);
        let dec = decode_binary_tarch_entity(&EntityType::Unknown(Box::new(ent)))
            .expect("binary TCH_TEXT should decode");
        assert_eq!(dec.kind, TarchEntityKind::Text);
        assert_eq!(dec.label.as_deref(), Some("测试AB"));
        assert_eq!(dec.center, Some([12345.25, 6789.5]));
        assert_eq!(dec.height, Some(350.0));
        assert_eq!(
            dec.properties
                .get("PIPE_SYSTEM_NAME")
                .and_then(|v| v.as_deref()),
            Some("消防")
        );
    }

    #[test]
    fn test_binary_pipe_vertex_extraction_rejects_artifacts() {
        let mut raw = TestBitWriter::new();
        raw.bits(0, 32);
        // vertices: A(1000,2000) -> B(1000,5000) -> C(3000,5000), axis-aligned L run
        raw.bit_double(1000.0);
        raw.bit_double(2000.0);
        raw.bit_double(0.0);
        raw.bits(0, 40);
        raw.bit_double(1000.0);
        raw.bit_double(5000.0);
        raw.bit_double(0.0);
        raw.bits(0, 40);
        // overlap artifact: candidate X equals vertex A's Y (swapped-ordinate signature)
        raw.bit_double(2000.0);
        raw.bit_double(999.0);
        raw.bit_double(0.0);
        raw.bits(0, 40);
        raw.bit_double(3000.0);
        raw.bit_double(5000.0);
        raw.bit_double(0.0);
        raw.bits(0, 40);
        // trailing isolated label anchor, never a network vertex
        raw.bit_double(1500.0);
        raw.bit_double(4500.0);
        raw.bit_double(0.0);
        append_tarch_string_stream(
            &mut raw,
            &[
                "TDBXDATAMAP_BLOCK_BEGIN_",
                "PIPE_SYSTEM_NAME",
                "喷淋",
                "TDBXDATAMAP_BLOCK_END_",
            ],
        );

        let mut ent = UnknownEntity::new("TCH_PIPE");
        ent.common.layer = "PIPE".to_string();
        ent.raw_dwg_data = Some(raw.bytes);
        let dec = decode_binary_tarch_entity(&EntityType::Unknown(Box::new(ent)))
            .expect("binary TCH_PIPE should decode");
        assert_eq!(dec.kind, TarchEntityKind::Pipe);
        assert_eq!(
            dec.points,
            vec![[1000.0, 2000.0], [1000.0, 5000.0], [3000.0, 5000.0]],
            "vertices keep bit order, artifact and label anchor are rejected"
        );
        assert_eq!(dec.start, Some([1000.0, 2000.0]));
        assert_eq!(dec.end, Some([3000.0, 5000.0]));
    }

    #[test]
    fn test_tarch_superscript_label_normalization() {
        assert_eq!(normalize_tarch_label_text("413.07m^U2^U"), "413.07m²");
        assert_eq!(
            normalize_tarch_label_text("热工计算建筑面积(A^L0^L)m^U2^U"),
            "热工计算建筑面积(A₀)m²"
        );
        assert_eq!(normalize_tarch_label_text("C^Lw^L+C^Ltr^L"), "Cw+Ctr");
        assert_eq!(normalize_tarch_label_text("^C1/1^C-^C33^C立面图"), "1/1-33立面图");
        assert_eq!(normalize_tarch_label_text("^C微^C"), "微");
        assert_eq!(normalize_tarch_label_text("2^16"), "2^16");
        assert_eq!(normalize_tarch_label_text("10^12"), "10^12");
        assert_eq!(normalize_tarch_label_text("A-1 M-20 ^c ^u ^l ^AB ^"), "A-1 M-20 ^c ^u ^l ^AB ^");
    }

    #[test]
    fn test_binary_label_prefers_title_over_scale() {
        let items = vec!["总平面图".to_string(), "1:250".to_string()];
        assert_eq!(
            choose_binary_label(TarchEntityKind::Text, &items).as_deref(),
            Some("总平面图")
        );
    }

    #[test]
    fn test_sparse_text_height_uses_entity_mode_annotation_default() {
        let mut raw = TestBitWriter::new();
        raw.bits(0, 32);
        let point_start = raw.bits as i64;
        raw.bit_double(12345.25);
        raw.bit_double(6789.5);
        raw.bit_double(0.0);
        let point_end = raw.bits as i64;
        raw.bit_double(3.5);
        let point = crate::domains::tarch_binary::TchPoint {
            x: 12345.25,
            y: 6789.5,
            z: 0.0,
            start_bit: point_start,
            end_bit: point_end,
            order: "xyz",
        };
        for (mode, expected) in [(Some(0), 350.0), (Some(2), 350.0), (Some(1), 3.5)] {
            assert_eq!(
                decode_text_height(&raw.bytes, "TCH_TEXT", mode, point, None),
                Some(expected)
            );
        }
    }

    #[test]
    fn test_decode_text_height_does_not_rescale_model_unit_height() {
        let mut raw = TestBitWriter::new();
        raw.bits(0, 32);
        let point_start = raw.bits as i64;
        raw.bit_double(202180.0);
        raw.bit_double(142037.0);
        raw.bit_double(0.0);
        let point_end = raw.bits as i64;
        raw.bit_double(704.0);
        let point = crate::domains::tarch_binary::TchPoint {
            x: 202180.0,
            y: 142037.0,
            z: 0.0,
            start_bit: point_start,
            end_bit: point_end,
            order: "xyz",
        };
        assert_eq!(
            decode_text_height_with_source(&raw.bytes, "TCH_TEXT", Some(2), point, None),
            Some((704.0, Some(1.0), Some("model_height")))
        );
    }

    fn raw_double(out: &mut TestBitWriter, value: f64) {
        for byte in value.to_le_bytes() {
            out.bits(byte as u64, 8);
        }
    }

    /// 2007+ raw-family multileader payload: a contiguous leader run stored as
    /// raw y,x pairs, then the raw x,y text anchor followed by its compressed
    /// paper text height, then the trailing string stream. Zero gaps keep the
    /// fields from chaining into one another under the bit scans.
    fn multileader_payload(run: &[[f64; 2]], anchor: [f64; 2], paper_height: f64) -> Vec<u8> {
        let mut raw = TestBitWriter::new();
        raw.bits(0, 32);
        for [x, y] in run {
            raw_double(&mut raw, *y);
            raw_double(&mut raw, *x);
        }
        raw.bits(0, 40);
        raw_double(&mut raw, anchor[0]);
        raw_double(&mut raw, anchor[1]);
        raw.bit_double(paper_height);
        raw.bits(0, 40);
        append_tarch_string_stream(&mut raw, &["LEADER NOTE"]);
        raw.bytes
    }

    fn decode_multileader(raw: &[u8]) -> TarchDecodedEntity {
        decode_binary_tarch_fields("TCH_MULTILEADER", raw, Some(2), 100.0)
            .expect("binary TCH_MULTILEADER should decode")
    }

    const ML_ANCHOR: [f64; 2] = [52000.0, 31000.0];

    #[test]
    fn test_multileader_anchored_leader_survives() {
        // Text height 3.0 paper x DIMSCALE 100 = 300 drawing units; the landing
        // vertex sits 100 units from the anchor, the arrow tip well within reach.
        let run = [[50500.0, 29800.0], [51400.0, 30700.0], [52100.0, 31000.0]];
        let dec = decode_multileader(&multileader_payload(&run, ML_ANCHOR, 3.0));
        assert_eq!(dec.center, Some(ML_ANCHOR));
        assert_eq!(dec.height, Some(300.0));
        assert_eq!(dec.points, run.to_vec());
        assert_eq!(dec.start, Some(run[0]));
        assert_eq!(dec.end, Some(run[2]));
    }

    #[test]
    fn test_multileader_rejects_transposed_outlier_run() {
        // The y,x read of a run stored the other way round: every vertex lands
        // at million-scale coordinates nowhere near the callout.
        let anchor = [610000.0, 2450000.0];
        let run = [[2450001.3, 609999.2], [2450000.6, 610000.4]];
        let dec = decode_multileader(&multileader_payload(&run, anchor, 3.0));
        assert_eq!(dec.center, Some(anchor));
        assert!(dec.points.is_empty(), "transposed run must not become a leader");
        assert_eq!(dec.start, None);
        assert_eq!(dec.end, None);
    }

    #[test]
    fn test_multileader_rejects_equidistant_run_away_from_anchor() {
        // Format data decoded as a long, perfectly equidistant pair run: it has
        // the stride shape but no endpoint at the callout.
        let run: Vec<[f64; 2]> = (0..8)
            .map(|i| [30000.0 + 7.5 * i as f64, 51000.0 + 11.25 * i as f64])
            .collect();
        let dec = decode_multileader(&multileader_payload(&run, ML_ANCHOR, 3.0));
        assert_eq!(dec.center, Some(ML_ANCHOR));
        assert!(dec.points.is_empty(), "equidistant noise run must not become a leader");
        assert_eq!(dec.start, None);
    }

    #[test]
    fn test_multileader_rejects_anchored_run_with_outlier_vertex() {
        // A real landing does not vouch for the whole run: the tail lands 50
        // units from the anchor (within one text height), but a misread
        // neighbour field at million scale heads the run and must still reject it.
        let run = [[5_200_000.0, 31000.0], [51400.0, 30700.0], [52050.0, 31000.0]];
        let dec = decode_multileader(&multileader_payload(&run, ML_ANCHOR, 3.0));
        assert_eq!(dec.center, Some(ML_ANCHOR));
        assert_eq!(dec.height, Some(300.0));
        assert!(dec.points.is_empty(), "outlier vertex must reject the whole run");
        assert_eq!(dec.start, None);
    }

    #[test]
    fn test_multileader_without_text_height_emits_no_leader() {
        // A zero paper height fails the raw anchor's height gate, so the raw
        // anchor is not taken and whatever fallback position remains carries no
        // decoded text height for this class: with no scale to measure adjacency
        // against, the otherwise well-landed run emits no leader.
        let run = [[51400.0, 30700.0], [52000.0, 31000.0]];
        let dec = decode_multileader(&multileader_payload(&run, ML_ANCHOR, 0.0));
        assert_eq!(dec.height, None);
        assert!(dec.points.is_empty());
        assert_eq!(dec.start, None);
    }

    #[test]
    fn test_multileader_anchor_check_is_scale_invariant() {
        let anchor = [520.0, 310.0];
        let landed = [[505.0, 298.0], [514.0, 307.0], [521.0, 310.0]];
        let detached = [[505.0, 298.0], [514.0, 307.0], [516.0, 309.0]];
        // Lands on the anchor but a middle vertex strays 400 units (> 100 text
        // heights of 3) away: the reach clause alone must reject it.
        let overreach = [[505.0, 298.0], [920.0, 310.0], [521.0, 310.0]];
        for k in [1e-3, 1.0, 1e3] {
            let scale = |pts: &[[f64; 2]]| pts.iter().map(|p| [p[0] * k, p[1] * k]).collect::<Vec<_>>();
            let a = Some([anchor[0] * k, anchor[1] * k]);
            let h = Some(3.0 * k);
            assert!(multileader_leader_is_anchored(&scale(&landed), a, h), "k={k}");
            assert!(!multileader_leader_is_anchored(&scale(&detached), a, h), "k={k}");
            assert!(!multileader_leader_is_anchored(&scale(&overreach), a, h), "k={k}");
            assert!(!multileader_leader_is_anchored(&scale(&landed), a, None), "k={k}");
            assert!(!multileader_leader_is_anchored(&scale(&landed), None, h), "k={k}");
        }
    }

    fn pad_bits_to(out: &mut TestBitWriter, bit: usize) {
        while out.bits < bit {
            out.bit(false);
        }
    }

    /// Pre-2007 fixed-offset TCH_DIMENSION2 layout: offset at bit 153, anchor
    /// x/y at 300/366, direction at 434, the raw segment run at 576, then two
    /// compressed-zero terminators.
    fn dimension2_inline_payload() -> TestBitWriter {
        let mut raw = TestBitWriter::new();
        pad_bits_to(&mut raw, 153);
        raw.bit_double(-2081.5);
        pad_bits_to(&mut raw, 300);
        raw.bit_double(3429112.10);
        pad_bits_to(&mut raw, 366);
        raw.bit_double(175455.24);
        pad_bits_to(&mut raw, 434);
        raw.bit_double(std::f64::consts::FRAC_PI_2);
        pad_bits_to(&mut raw, 576);
        for seg in [1350.0, 2900.0, 1189.74] {
            raw.bit_double(seg);
        }
        raw.bits(0b10, 2);
        raw.bits(0b10, 2);
        raw
    }

    #[test]
    fn test_dimension2_pre2007_inline_unchanged() {
        let plain = dimension2_inline_payload();
        let mut pseudo_stream = dimension2_inline_payload();
        append_tarch_string_stream(&mut pseudo_stream, &["", "", ""]);
        for raw in [&plain.bytes, &pseudo_stream.bytes] {
            let decoded = decode_binary_tarch_fields("TCH_DIMENSION2", raw, None, 1.0)
                .expect("pre-2007 inline dimension must decode");
            assert_eq!(
                serde_json::to_value(&decoded).unwrap(),
                serde_json::json!({
                    "handle": "",
                    "dxf_class": "TCH_DIMENSION2",
                    "kind": "dimension",
                    "layer": "",
                    "has_proxy_graphics": false,
                    "decoded_from": "tch_binary_inline_dimension2",
                    "experimental_heuristic": false,
                    "start": [3429112.10, 175455.24],
                    "end": null,
                    "center": [3429112.10, 175455.24],
                    "width": null,
                    "height": null,
                    "thickness": null,
                    "rotation_deg": null,
                    "label": null,
                    "direction_rad": std::f64::consts::FRAC_PI_2,
                    "dimline_offset": -2081.5,
                    "measurements": [1350.0, 2900.0, 1189.74]
                })
            );
        }
    }
    const DIM2_MARKERS: [&str; 2] = ["TDBXDATAMAP_BLOCK_BEGIN_", "TDBXDATAMAP_BLOCK_END_"];

    fn dim2_stream<'a>(tail: &[&'a str]) -> Vec<&'a str> {
        DIM2_MARKERS.iter().copied().chain(tail.iter().copied()).collect()
    }

    /// 2007+ trailing-stream TCH_DIMENSION2 payload. The 255-bit prefix of ONE
    /// bits makes every strict read starting inside it hit selector 11, so the
    /// entity tests do not depend on predicate details. The optional scale
    /// field is followed by the long fixed scale suffix, then the anchor, z,
    /// direction, paper offset (F5), BitLong count, segments and a zero gap
    /// before the trailing string stream.
    fn dimension2_stream_payload(
        scale: Option<f64>,
        anchor: [f64; 2],
        direction: f64,
        f5: f64,
        segments: &[f64],
        stream: &[&str],
    ) -> Vec<u8> {
        let mut raw = TestBitWriter::new();
        for _ in 0..255 {
            raw.bit(true);
        }
        if let Some(scale) = scale {
            raw.bit_double(scale);
            raw.bits(0x8024_1501, 32);
        }
        raw.bit_double(anchor[0]);
        raw.bit_double(anchor[1]);
        raw.bit_double(0.0);
        raw.bit_double(direction);
        raw.bit_double(f5);
        raw.bits(0b01, 2);
        raw.bits(segments.len() as u64, 8);
        for seg in segments {
            raw.bit_double(*seg);
        }
        raw.bits(0, 12);
        append_tarch_string_stream(&mut raw, stream);
        raw.bytes
    }

    fn decode_dimension2(raw: &[u8]) -> TarchDecodedEntity {
        decode_binary_tarch_fields("TCH_DIMENSION2", raw, None, 100.0)
            .expect("stream-generation TCH_DIMENSION2 must yield an entity")
    }

    const DIM2_ANCHOR: [f64; 2] = [41250.5, 18730.25];

    #[test]
    fn test_dimension2_stream_entity_scale_resolved() {
        let raw = dimension2_stream_payload(
            Some(50.0),
            DIM2_ANCHOR,
            std::f64::consts::FRAC_PI_6,
            6.0,
            &[1200.0, 2400.0],
            &dim2_stream(&[]),
        );
        let decoded = decode_dimension2(&raw);
        assert_eq!(decoded.decoded_from, "tch_binary_stream_dimension2");
        assert_eq!(decoded.start, Some(DIM2_ANCHOR));
        assert_eq!(decoded.center, Some(DIM2_ANCHOR));
        assert_eq!(decoded.dimline_offset, Some(300.0));
        assert_eq!(decoded.height, Some(150.0));
        assert_eq!(decoded.measurements, vec![1200.0, 2400.0]);
        assert_eq!(decoded.object_scale, Some(50.0));
        assert_eq!(decoded.object_scale_source, Some("raw".to_string()));
        assert_eq!(decoded.dimline_offset_unavailable_reason, None);
        assert!(!decoded.properties.contains_key("dimline_offset_unavailable_reason"));
        assert!(!decoded.dimension_chain().unwrap().degraded);
    }

    #[test]
    fn test_dimension2_stream_entity_scale_unresolved_degrades() {
        let raw = dimension2_stream_payload(
            None,
            DIM2_ANCHOR,
            std::f64::consts::FRAC_PI_6,
            6.0,
            &[1200.0, 2400.0],
            &dim2_stream(&[]),
        );
        let decoded = decode_dimension2(&raw);
        assert_eq!(decoded.decoded_from, "tch_binary_stream_dimension2");
        assert_eq!(decoded.dimline_offset, None);
        assert_eq!(decoded.height, None);
        assert_eq!(decoded.object_scale, None);
        assert_eq!(decoded.dimline_offset_unavailable_reason, Some("object_scale_unresolved".to_string()));
        assert!(!decoded.properties.contains_key("dimline_offset_unavailable_reason"));
        let chain = decoded.dimension_chain().unwrap();
        assert!(chain.degraded);
        assert_eq!(chain.dimline, chain.measured);
        let (x0, y0, x1, y1) = chain.measured.iter().fold(
            (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY),
            |(x0, y0, x1, y1), p| (x0.min(p[0]), y0.min(p[1]), x1.max(p[0]), y1.max(p[1])),
        );
        let bbox = decoded.bbox_2d().unwrap();
        for (got, want) in [(bbox.0, x0), (bbox.1, y0), (bbox.2, x1), (bbox.3, y1)] {
            assert!((got - want).abs() <= 1e-9, "bbox {bbox:?} vs measured extent");
        }
    }

    #[test]
    fn test_dimension2_stream_failure_has_no_fallback_geometry() {
        // A position-like triple and a height-like double the generic
        // `binary_points` path would pick, but no BitLong count or segment run.
        let mut raw = TestBitWriter::new();
        for _ in 0..255 {
            raw.bit(true);
        }
        raw.bit_double(12345.25);
        raw.bit_double(6789.5);
        raw.bit_double(0.0);
        raw.bit_double(3.5);
        raw.bits(0, 12);
        append_tarch_string_stream(&mut raw, &dim2_stream(&[]));
        let decoded = decode_dimension2(&raw.bytes);
        assert_eq!(decoded.decoded_from, "tch_binary_stream_dimension2");
        assert_eq!(decoded.start, None);
        assert_eq!(decoded.center, None);
        assert!(decoded.measurements.is_empty());
        assert_eq!(decoded.dimension_run_unavailable_reason, Some("not_found".to_string()));
        assert!(!decoded.properties.contains_key("dimension_run_unavailable_reason"));
        assert_eq!(serde_json::to_value(&decoded).unwrap()["dimension_run_unavailable_reason"], "not_found");
        assert!(decoded.bbox_2d().is_none());
    }

    #[test]
    fn test_dimension2_stream_plaintext_number_routes_structurally() {
        // A plain number in the stream is display text, not a layout
        // discriminator: the generation is chosen by the stream structure.
        let raw = dimension2_stream_payload(
            Some(100.0),
            DIM2_ANCHOR,
            std::f64::consts::FRAC_PI_2,
            7.5,
            &[600.0],
            &dim2_stream(&["600"]),
        );
        let decoded = decode_dimension2(&raw);
        assert_eq!(decoded.decoded_from, "tch_binary_stream_dimension2");
        assert_eq!(decoded.measurements, vec![600.0]);
        assert_eq!(decoded.measurement_labels, vec!["600".to_string()]);
    }

    #[test]
    fn test_dimension2_override_labels_require_matching_count() {
        let segments = [500.0, 750.0, 500.0];
        let decode = |tail: &[&str]| {
            decode_dimension2(&dimension2_stream_payload(
                Some(100.0),
                DIM2_ANCHOR,
                0.25,
                -4.5,
                &segments,
                &dim2_stream(tail),
            ))
        };
        let chain_labels = |e: &TarchDecodedEntity| -> Vec<String> {
            e.dimension_chain().unwrap().labels.into_iter().map(|(_, t)| t).collect()
        };

        let matched = decode(&["200", "300", "200"]);
        assert_eq!(matched.measurement_labels, vec!["200", "300", "200"]);
        assert_eq!(chain_labels(&matched), vec!["200", "300", "200"]);
        assert_eq!(matched.measurements, segments.to_vec());

        // Supplied unconditionally; dimension_chain rejects the count mismatch.
        let short = decode(&["300"]);
        assert_eq!(short.measurement_labels, vec!["300"]);
        assert_eq!(chain_labels(&short), vec!["500", "750", "500"]);
        assert_eq!(short.measurements, segments.to_vec());

        // A GUID is not payload text, so no candidate label is supplied.
        let guid_only = decode(&["{6B29FC40-CA47-1067-B31D-00DD010662DA}"]);
        assert!(guid_only.text_items.is_empty());
        assert_eq!(guid_only.measurement_labels, guid_only.text_items);
        assert_eq!(chain_labels(&guid_only), vec!["500", "750", "500"]);

        // A blank text never overrides, whether or not payload filtering
        // keeps it.
        let blank = decode(&["200", " ", "200"]);
        assert_eq!(chain_labels(&blank), vec!["500", "750", "500"]);
    }

    #[test]
    fn test_dimension2_stream_entity_scale_out_of_series_degrades() {
        let raw = dimension2_stream_payload(
            Some(0.2),
            DIM2_ANCHOR,
            std::f64::consts::FRAC_PI_6,
            6.0,
            &[1200.0, 2400.0],
            &dim2_stream(&[]),
        );
        let decoded = decode_dimension2(&raw);
        assert_eq!(decoded.measurements, vec![1200.0, 2400.0]);
        assert_eq!(decoded.object_scale, None);
        assert_eq!(decoded.object_scale_source, None);
        assert_eq!(decoded.dimline_offset, None);
        assert_eq!(decoded.height, None);
        assert_eq!(decoded.dimline_offset_unavailable_reason, Some("object_scale_unresolved".to_string()));
        assert_eq!(decoded.dimension_run_unavailable_reason, None);
        let chain = decoded.dimension_chain().unwrap();
        assert!(chain.degraded);
        assert_eq!(chain.dimline, chain.measured);
    }

    #[test]
    fn test_dimension2_stream_entity_offset_out_of_range() {
        let raw = dimension2_stream_payload(
            Some(100.0),
            DIM2_ANCHOR,
            0.25,
            5e6,
            &[1200.0, 2400.0],
            &dim2_stream(&[]),
        );
        let decoded = decode_dimension2(&raw);
        assert_eq!(decoded.measurements, vec![1200.0, 2400.0]);
        assert_eq!(decoded.object_scale, Some(100.0));
        assert_eq!(decoded.object_scale_source, Some("raw".to_string()));
        assert_eq!(decoded.dimline_offset, None);
        assert_eq!(decoded.dimline_offset_unavailable_reason, Some("dimline_offset_out_of_range".to_string()));
        assert_eq!(decoded.height, Some(300.0));
        let chain = decoded.dimension_chain().unwrap();
        assert!(chain.degraded);
        let (x0, y0, x1, y1) = chain.measured.iter().fold(
            (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY),
            |(x0, y0, x1, y1), p| (x0.min(p[0]), y0.min(p[1]), x1.max(p[0]), y1.max(p[1])),
        );
        let bbox = decoded.bbox_2d().unwrap();
        for (got, want) in [(bbox.0, x0), (bbox.1, y0), (bbox.2, x1), (bbox.3, y1)] {
            assert!(got.is_finite());
            assert!((got - want).abs() <= 1e-9, "bbox {bbox:?} vs measured extent");
        }
    }

    const T7_DATAMAP_GUID: &str = "{209943AA-4212-4AFA-BB0C-AB88470D5E81}";

    /// Two complete strict runs (the second after a zero gap) in one trailing-stream payload.
    fn dimension2_two_runs_payload(stream: &[&str]) -> Vec<u8> {
        let mut raw = TestBitWriter::new();
        for _ in 0..255 {
            raw.bit(true);
        }
        for (anchor, segments) in [(DIM2_ANCHOR, [1200.0, 2400.0]), ([55555.5, 44444.25], [900.0, 1800.0])] {
            raw.bit_double(anchor[0]);
            raw.bit_double(anchor[1]);
            raw.bit_double(0.0);
            raw.bit_double(std::f64::consts::FRAC_PI_6);
            raw.bit_double(6.0);
            raw.bits(0b01, 2);
            raw.bits(segments.len() as u64, 8);
            for seg in segments {
                raw.bit_double(seg);
            }
            raw.bits(0, 12);
        }
        append_tarch_string_stream(&mut raw, stream);
        raw.bytes
    }

    #[test]
    fn test_dimension2_stream_entity_two_runs_stay_ambiguous() {
        // With or without the T7 datamap GUID, an Ambiguous strict reading is final: the
        // entity carries no measurements instead of a silently chosen run.
        for stream in [dim2_stream(&[]), dim2_stream(&[T7_DATAMAP_GUID])] {
            let decoded = decode_dimension2(&dimension2_two_runs_payload(&stream));
            assert_eq!(decoded.decoded_from, "tch_binary_stream_dimension2");
            assert!(decoded.measurements.is_empty(), "stream {stream:?}: {:?}", decoded.measurements);
            assert_eq!(decoded.start, None);
            assert_eq!(decoded.dimension_run_unavailable_reason, Some("ambiguous".to_string()));
        }
    }

    #[test]
    fn test_dimension2_stream_entity_t7_fallback_requires_datamap_guid() {
        // Raw residue direction: the strict reading is NotFound. Only a TZArch V7.0 object
        // (datamap GUID) may be read by the T7 reader; pre-T7 objects stay NotFound.
        let residue = 1.5522909482759894e-12;
        let with_guid = dimension2_stream_payload(
            None,
            DIM2_ANCHOR,
            residue,
            6.0,
            &[1200.0, 2400.0],
            &dim2_stream(&[T7_DATAMAP_GUID]),
        );
        let decoded = decode_dimension2(&with_guid);
        assert_eq!(decoded.measurements, vec![1200.0, 2400.0]);
        assert_eq!(decoded.direction_rad, Some(0.0));
        assert_eq!(decoded.start, Some(DIM2_ANCHOR));
        assert_eq!(decoded.dimension_run_unavailable_reason, None);

        let without_guid = dimension2_stream_payload(
            None,
            DIM2_ANCHOR,
            residue,
            6.0,
            &[1200.0, 2400.0],
            &dim2_stream(&[]),
        );
        let decoded = decode_dimension2(&without_guid);
        assert!(decoded.measurements.is_empty());
        assert_eq!(decoded.dimension_run_unavailable_reason, Some("not_found".to_string()));
    }

    /// TCH_PATH_ARRAY T7.0 payload: xyz vertex triples, then the datamap stream with the GUID.
    fn t7_path_array_payload(vertices: &[[f64; 2]]) -> Vec<u8> {
        let mut raw = TestBitWriter::new();
        raw.bits(0, 32);
        for v in vertices {
            raw.bit_double(v[0]);
            raw.bit_double(v[1]);
            raw.bit_double(0.0);
            raw.bits(0, 20);
        }
        append_tarch_string_stream(
            &mut raw,
            &["TDBXDATAMAP_BLOCK_BEGIN_", "TDBXDATAMAP_BLOCK_END_", T7_DATAMAP_GUID],
        );
        raw.bytes
    }

    #[test]
    fn test_raw_view_t7_links_follow_host_units() {
        use cad_plugin_api::CustomEntityRawView;
        // Metre drawing: three vertices 1 m apart plus a stray 5 km away. The host passes
        // `unit_scale = 0.001` (drawing units per mm), so the 10 m link is 10 units and the
        // stray drops on the render (raw-view) path exactly as on the report path.
        let verts = [[1000.5, 2000.25], [1001.5, 2000.25], [1002.5, 2000.25], [6000.5, 2000.25]];
        let bytes = t7_path_array_payload(&verts);
        let view = |unit_scale: Option<f64>| CustomEntityRawView {
            handle: 0x2A,
            dxf_name: "TCH_PATH_ARRAY".to_string(),
            layer: "0".to_string(),
            raw_bytes: bytes.clone(),
            dim_scale: Some(1.0),
            unit_scale,
            ..Default::default()
        };
        let metre = decode_tarch_raw_view(&view(Some(0.001)), 1.0).expect("metre raw view decodes");
        // The report path (`decode_tarch_entities`) feeds the same binary scan with the
        // `$INSUNITS` factor it derives itself.
        let report = decode_dwg_tarch_single_scan(
            "TCH_PATH_ARRAY",
            &bytes,
            0,
            None,
            None,
            DocScales { dim_scale: 1.0, unit_scale: 0.001 },
        )
        .expect("metre report path decodes");
        assert_eq!(metre.points, report.points, "render and report must agree in metre drawings");
        assert!(!metre.points.is_empty());
        assert!(
            metre.points.iter().all(|p| (p[0] - 6000.5).abs() > 1.0),
            "5 km stray kept in a metre drawing: {:?}",
            metre.points
        );
        // Unknown units (no factor, or an invalid one) keep the millimetre assumption.
        let mm = decode_tarch_raw_view(&view(None), 1.0).expect("mm raw view decodes");
        for bad in [Some(0.0), Some(-0.001), Some(f64::NAN), Some(f64::INFINITY)] {
            let got = decode_tarch_raw_view(&view(bad), 1.0).expect("invalid factor decodes as mm");
            assert_eq!(got.points, mm.points, "unit_scale {bad:?}");
        }
        assert!(mm.points.len() > metre.points.len(), "mm {:?} vs m {:?}", mm.points, metre.points);
    }

    #[test]
    fn test_dimension2_two_tier_outer_anchor_on_inner_dimline() {
        let (scale, f5) = (100.0, 8.0);
        let inner_segments = [1500.0, 2250.0, 1750.0];
        let total: f64 = inner_segments.iter().sum();
        for d in [0.0, std::f64::consts::FRAC_PI_2, 3.0 * std::f64::consts::FRAC_PI_4] {
            let a = [30500.75, 12250.5];
            let inner = decode_dimension2(&dimension2_stream_payload(
                Some(scale),
                a,
                d,
                f5,
                &inner_segments,
                &dim2_stream(&[]),
            ));
            let offset = f5 * scale;
            let outer_anchor = [a[0] - offset * d.sin(), a[1] + offset * d.cos()];
            let outer = decode_dimension2(&dimension2_stream_payload(
                Some(scale),
                outer_anchor,
                d,
                2.0 * f5,
                &[total],
                &dim2_stream(&[]),
            ));
            let inner_dimline = inner.dimension_chain().unwrap().dimline[0];
            let outer_start = outer.start.expect("outer run must decode");
            for k in 0..2 {
                assert!(
                    (outer_start[k] - inner_dimline[k]).abs() <= 1e-6,
                    "d={d}: outer {outer_start:?} vs inner dimline {inner_dimline:?}"
                );
            }
        }
    }

    #[test]
    fn test_dimension2_stream_enabler_primitives() {
        use cad_plugin_api::{CanonicalPrimitiveDto, CustomEntityRawView};
        let reg = crate::domains::default_enabler_registry();
        let decode = |scale: Option<f64>| {
            let raw_bytes = dimension2_stream_payload(
                scale,
                DIM2_ANCHOR,
                std::f64::consts::FRAC_PI_6,
                6.0,
                &[1200.0, 2400.0, 900.0],
                &dim2_stream(&[]),
            );
            reg.decode_entity(&CustomEntityRawView {
                dxf_name: "TCH_DIMENSION2".to_string(),
                raw_bytes,
                dim_scale: Some(100.0),
                ..Default::default()
            })
            .output
            .primitives
        };
        let summarize = |prims: &[CanonicalPrimitiveDto]| {
            let heights: Vec<f64> = prims
                .iter()
                .filter_map(|p| match p {
                    CanonicalPrimitiveDto::Text { height, .. } => Some(*height),
                    _ => None,
                })
                .collect();
            let polylines = prims
                .iter()
                .filter(|p| matches!(p, CanonicalPrimitiveDto::Polyline2D { .. }))
                .count();
            (heights, polylines)
        };

        let (heights, polylines) = summarize(&decode(Some(50.0)));
        assert_eq!(heights, vec![150.0; 3]);
        assert_eq!(polylines, 1 + 4 + 4);

        let (heights, polylines) = summarize(&decode(None));
        assert_eq!(heights, vec![300.0; 3]);
        assert_eq!(polylines, 1 + 4);
    }
}

#[cfg(test)]
mod renderable_tests {
    use super::*;
    use crate::protocol::{CustomPolyline, CustomTextSpan};
    use cad_plugin_api::CustomEntityRawView;

    fn sample_entity(dxf_class: &str, kind: TarchEntityKind) -> TarchDecodedEntity {
        TarchDecodedEntity {
            handle: "10".to_string(),
            layer: "0".to_string(),
            ..empty_tarch_entity(dxf_class, kind, "test")
        }
    }

    #[test]
    fn r2_preserves_label_and_origin_but_not_bad_anchors() {
        let mut e = sample_entity("TCH_TEXT", TarchEntityKind::Text);
        e.label = Some("总平面图".to_string());
        e.start = Some([0.0, -0.0]);
        e.center = Some([1e-185, 2.0]);
        e.end = Some([1e299, 0.0]);
        enrich_annotation_label(&mut e);
        assert_eq!(e.label.as_deref(), Some("总平面图"));
        assert_eq!(e.start, Some([0.0, 0.0]));
        assert_eq!(e.center, None);
        assert_eq!(e.end, None);
        assert!(!valid_annotation_point([f64::NAN, 1.0]));
        assert!(!valid_annotation_point([1.0, f64::INFINITY]));
        assert!(valid_annotation_point([-1e-100, 3_328_965.0]));
    }

    #[test]
    fn r2_missing_payload_is_traced_not_decoded() {
        let mut doc = CadDocument::new();
        let mut u = acadrust::entities::UnknownEntity::new("TCH_MTEXT");
        u.common.layer = "PUB_TEXT".to_string();
        doc.add_entity(EntityType::Unknown(Box::new(u))).unwrap();
        let report = decode_tarch_entities(&doc);
        assert_eq!(report.total_tarch_entities, 1);
        assert_eq!(report.decoded_count, 0);
        assert_eq!(report.undecoded.len(), 1);
        assert_eq!(report.undecoded[0].reason, "no_payload");
        assert_eq!(report.undecoded[0].layer, "PUB_TEXT");
    }

    #[test]
    fn r2_symbol_enrichment_is_idempotent() {
        assert_eq!(classify_tarch_class("TCH_SYMB_SECTION"), Some(TarchEntityKind::Symbol));
        let mut e = sample_entity("TCH_SYMB_SECTION", TarchEntityKind::Symbol);
        e.text_items = vec![" 1 ".into(), "LT-02".into()];
        enrich_annotation_label(&mut e);
        enrich_annotation_label(&mut e);
        assert_eq!(e.label.as_deref(), Some("1 LT-02"));
    }

    #[test]
    fn r2_non_annotation_text_items_never_become_labels() {
        // Walls / MEP objects keep internal catalog IDs in `text_items`; these must
        // neither become a synthesized label nor be painted as render text.
        for (cls, kind) in [
            ("TCH_WALL", TarchEntityKind::Wall),
            ("TCH_PIPE", TarchEntityKind::Pipe),
            ("TCH_OPENING", TarchEntityKind::Opening),
            ("TCH_COLUMN", TarchEntityKind::Column),
        ] {
            let mut e = sample_entity(cls, kind);
            e.start = Some([0.0, 0.0]);
            e.end = Some([3000.0, 0.0]);
            e.center = Some([1500.0, 0.0]);
            e.text_items = vec!["TWTSYS(00000386)".into(), "00000628".into()];
            enrich_annotation_label(&mut e);
            assert_eq!(e.label, None, "{cls} must not synthesize a label from text_items");
            let rend = renderable(&e, 100.0, false);
            assert!(
                rend.texts.iter().all(|t| !t.text.contains("TWTSYS") && !t.text.contains("00000628")),
                "{cls} painted internal catalog IDs: {:?}",
                rend.texts.iter().map(|t| &t.text).collect::<Vec<_>>()
            );
        }
        // A decoder-placed span (0c13 arrow label) keeps its synthesized semantic label but
        // is painted once, not again at `center`.
        let mut arrow = sample_entity("TCH_ARROW", TarchEntityKind::Symbol);
        arrow.start = Some([0.0, 0.0]);
        arrow.center = Some([1000.0, 0.0]);
        arrow.height = Some(300.0);
        arrow.text_items = vec!["A-A".into()];
        arrow.extra_texts = vec![CustomTextSpan {
            text: "A-A".to_string(),
            anchor: [500.0, 60.0],
            height: 300.0,
            rotation_rad: 0.0,
            align_x: 0.5,
            align_y: 0.0,
            wrap_width: None,
            box_height: None,
            line_step: None,
            width_factor: None,
        }];
        enrich_annotation_label(&mut arrow);
        assert_eq!(arrow.label.as_deref(), Some("A-A"));
        let rend = renderable(&arrow, 100.0, false);
        assert_eq!(rend.texts.iter().filter(|t| t.text == "A-A").count(), 1);
        // The annotation whitelist still synthesizes from coherent items.
        let mut t = sample_entity("TCH_TEXT", TarchEntityKind::Text);
        t.text_items = vec!["卫生间".into()];
        enrich_annotation_label(&mut t);
        assert_eq!(t.label.as_deref(), Some("卫生间"));
    }

    #[test]
    fn axis_label_emits_bubble_never_long_ray() {
        let mut e = sample_entity("TCH_AXIS_LABEL", TarchEntityKind::Axis);
        e.start = Some([0.0, 0.0]);
        e.end = Some([17_272_000.0, 0.0]);
        e.center = Some([100.0, 200.0]);
        e.object_scale = Some(100.0);
        e.label = Some("1".to_string());

        let out_line = outline(&e).expect("axis label bubble outline");
        assert!(out_line.closed);
        assert_eq!(out_line.points.len(), 64);
        assert!(out_line.points.iter().all(|p| (p[0] - 100.0).abs() <= 400.1));

        let rend = renderable(&e, 100.0, false);
        assert_eq!(rend.strokes.len(), 1);
        assert!(rend.strokes[0].closed);
        assert!(rend.strokes[0].points.iter().all(|p| p[0] < 1000.0));
        assert_eq!(rend.texts.len(), 1);
        assert_eq!(rend.texts[0].text, "1");
        assert_eq!(rend.texts[0].anchor, [100.0, 200.0]);
        assert_eq!((rend.texts[0].align_x, rend.texts[0].align_y), (0.5, 0.5));
    }

    #[test]
    fn dimension2_flips_upside_down_labels_and_emits_oblique_ticks() {
        let mut e = sample_entity("TCH_DIMENSION2", TarchEntityKind::Dimension);
        e.start = Some([5000.0, 1000.0]);
        e.direction_rad = Some(std::f64::consts::PI);
        e.dimline_offset = Some(300.0);
        e.measurements = vec![2400.0, 300.0, 1598.0];
        e.height = Some(150.0);

        let rend = renderable(&e, 100.0, false);
        // 1 dimline + 4 extension lines + 4 oblique ticks
        assert_eq!(rend.strokes.len(), 9);
        assert_eq!(rend.texts.len(), 3);
        for span in &rend.texts {
            assert!(span.rotation_rad.abs() < 1e-9, "got {}", span.rotation_rad);
        }
        assert_eq!(rend.texts[0].text, "2400");
        assert_eq!(rend.texts[1].text, "300");
        assert_eq!(rend.texts[2].text, "1598");
    }

    #[test]
    fn norththumb_emits_circle_needle_and_north_glyph() {
        let mut e = sample_entity("TCH_NORTHTHUMB", TarchEntityKind::Symbol);
        e.center = Some([1000.0, 2000.0]);
        e.width = Some(1200.0);
        e.rotation_deg = Some(90.0);

        let rend = renderable(&e, 100.0, false);
        assert_eq!(rend.strokes.len(), 3);
        assert_eq!(rend.strokes[0].points.len(), 64);
        assert!(rend.strokes[2].force_solid);
        assert_eq!(rend.texts.len(), 1);
        assert_eq!(rend.texts[0].text, "北");
        assert!((rend.texts[0].height - 500.0).abs() < 1e-9);
    }

    #[test]
    fn pipevalve_emits_bowtie_outline_and_enabler_primitives() {
        let mut e = sample_entity("TCH_PIPEVALVE", TarchEntityKind::PipeFitting);
        e.center = Some([300.0, 400.0]);
        e.width = Some(200.0);
        e.direction_rad = Some(0.0);
        e.label = Some("BV(00000628)-00000366".to_string());

        let ol = outline(&e).expect("valve outline");
        assert!(ol.closed);
        assert_eq!(ol.points.len(), 4);

        let rend = renderable(&e, 100.0, false);
        assert_eq!(rend.strokes.len(), 1);
        assert_eq!(rend.strokes[0].points.len(), 4);
        assert!(
            rend.texts.is_empty(),
            "internal MEP catalog IDs must not be painted onto the drawing canvas"
        );

        let reg = crate::domains::default_enabler_registry();
        let rec = reg.decode_entity(&CustomEntityRawView {
            handle: 0x55,
            dxf_name: "TCH_PIPEVALVE".to_string(),
            layer: "PIPE".to_string(),
            dxf_codes: vec![
                (10, "300.0".to_string()),
                (20, "400.0".to_string()),
                (40, "200.0".to_string()),
            ],
            dim_scale: Some(100.0),
            ..Default::default()
        });
        assert!(!rec.output.primitives.is_empty());
    }

    #[test]
    fn coord_emits_shelf_and_splits_xy_above_and_below() {
        let mut e = sample_entity("TCH_COORD", TarchEntityKind::Symbol);
        e.points = vec![[100.0, 200.0], [110.0, 215.0]];
        e.end = Some([110.0, 215.0]);
        e.height = Some(2.5);
        e.label = Some("X=3927541.836\nY=464316.184".to_string());

        let rend = renderable(&e, 1.0, false);
        assert_eq!(rend.strokes.len(), 1);
        assert_eq!(rend.strokes[0].points.len(), 3);
        assert!(rend.strokes[0].points[2][0] > 110.0);
        assert!((rend.strokes[0].points[2][1] - 215.0).abs() < 1e-9);
        assert_eq!(rend.texts.len(), 2);
        assert!(rend.texts[0].anchor[1] > 215.0);
        assert!(rend.texts[1].anchor[1] < 215.0);
        assert_eq!(rend.texts[0].align_x, 0.0);
    }

    #[test]
    fn elevation_emits_triangle_bar_and_label_span() {
        let mut e = sample_entity("TCH_ELEVATION", TarchEntityKind::Elevation);
        e.center = Some([1000.0, 2000.0]);
        e.height = Some(300.0);
        e.label = Some("9.908".to_string());

        let rend = renderable(&e, 100.0, false);
        assert_eq!(rend.strokes.len(), 2);
        assert!(rend.strokes[0].closed);
        assert!(!rend.strokes[1].closed);
        assert_eq!(rend.texts.len(), 1);
        assert_eq!(rend.texts[0].text, "9.908");
        assert!(rend.texts[0].anchor[1] > 2300.0);
    }

    #[test]
    fn sheet_forwards_detail_polylines_and_extra_texts_without_duplicate_title() {
        let mut e = sample_entity("TCH_SHEET", TarchEntityKind::Other);
        e.label = Some("门窗表".to_string());
        e.detail_polylines = vec![CustomPolyline {
            points: vec![[0.0, 0.0], [1000.0, 0.0], [1000.0, 500.0], [0.0, 500.0]],
            closed: true,
        }];
        e.extra_texts = vec![
            CustomTextSpan {
                text: "门窗表".to_string(),
                anchor: [500.0, 450.0],
                height: 25.0,
                rotation_rad: 0.0,
                align_x: 0.5,
                align_y: 0.5,
                wrap_width: None,
                box_height: None,
                line_step: None,
                width_factor: None,
            },
            CustomTextSpan {
                text: "M1021".to_string(),
                anchor: [200.0, 250.0],
                height: 20.0,
                rotation_rad: 0.0,
                align_x: 0.0,
                align_y: 0.5,
                wrap_width: None,
                box_height: None,
                line_step: None,
                width_factor: None,
            },
        ];

        let ol = outline(&e).expect("sheet bbox outline");
        assert!(ol.closed);
        assert_eq!(ol.points.len(), 4);

        let rend = renderable(&e, 1.0, false);
        assert_eq!(rend.strokes.len(), 1);
        assert_eq!(rend.texts.len(), 2);
        assert_eq!(rend.texts[0].text, "门窗表");
        assert_eq!(rend.texts[1].text, "M1021");
    }

    #[test]
    fn legacy_2000_2007_classes_emit_outlines_strokes_and_primitives() {
        let base = |cls: &str, kind: TarchEntityKind| -> TarchDecodedEntity {
            TarchDecodedEntity {
                handle: "1".to_string(),
                layer: "0".to_string(),
                ..empty_tarch_entity(cls, kind, "test")
            }
        };

        let mut pa = base("TCH_PATH_ARRAY", TarchEntityKind::Other);
        pa.points = vec![[0.0, 0.0], [100.0, 0.0], [100.0, 200.0]];
        assert!(!outline(&pa).expect("path array outline").closed);
        assert_eq!(renderable(&pa, 1.0, false).strokes.len(), 1);

        let mut wp = base("TCH_WALL_PATCH", TarchEntityKind::Wall);
        wp.points = vec![[0.0, 0.0], [300.0, 0.0], [300.0, 200.0]];
        assert!(outline(&wp).expect("3-vert wall patch outline").closed);

        let mut rect = base("TCH_RECT", TarchEntityKind::Other);
        rect.center = Some([50.0, 50.0]);
        rect.width = Some(200.0);
        rect.height = Some(100.0);
        rect.rotation_deg = Some(90.0);
        let r_ol = outline(&rect).expect("rect outline");
        assert!(r_ol.closed && r_ol.points.len() == 4);

        let mut err_box = base("TCH_ERRORMSG", TarchEntityKind::Other);
        err_box.center = Some([0.0, 0.0]);
        err_box.width = Some(80.0);
        err_box.height = Some(40.0);
        assert!(outline(&err_box).expect("errormsg outline").closed);

        let mut ef = base("TCH_EFITTING", TarchEntityKind::Other);
        ef.center = Some([10.0, 20.0]);
        ef.width = Some(400.0);
        ef.height = Some(200.0);
        assert!(outline(&ef).expect("efitting outline").closed);

        let mut comp = base("TCH_COMPOSING", TarchEntityKind::Other);
        comp.start = Some([0.0, 0.0]);
        comp.end = Some([500.0, 0.0]);
        assert!(!outline(&comp).expect("composing outline").closed);

        // Negative cases: missing required dimensions/endpoints fail closed.
        let mut rect_empty = base("TCH_RECT", TarchEntityKind::Other);
        rect_empty.center = Some([0.0, 0.0]);
        assert!(outline(&rect_empty).is_none());
        let mut comp_empty = base("TCH_COMPOSING", TarchEntityKind::Other);
        comp_empty.center = Some([0.0, 0.0]);
        assert!(outline(&comp_empty).is_none());

        // Verify synthesize_tarch_primitives converts all 6 into SceneIR primitives.
        let report = TarchDecodeReport {
            undecoded: Vec::new(),
            total_tarch_entities: 6,
            proxy_graphics_missing: 6,
            decoded_count: 6,
            walls: 1,
            openings: 0,
            columns: 0,
            axes: 0,
            elevations: 0,
            others: 5,
            entities: vec![pa, wp, rect, err_box, ef, comp],
            unit_scale: 1.0,
        };
        let mut styles = StyleTable::default();
        let prims = synthesize_tarch_primitives(&report, &mut styles);
        assert_eq!(prims.len(), 6);
    }
}

#[cfg(test)]
mod enabler_tests {
    use super::*;
    use cad_plugin_api::{CustomEntityRawView, CustomObjectEnabler};

    #[test]
    fn tarch_enabler_matches_tarch_classes_only() {
        let enabler = TarchEnabler;
        assert!(enabler.matches_dxf_class("TCH_MULTILEADER", ""));
        assert!(enabler.matches_dxf_class("TCH_PIPE", ""));
        assert!(enabler.matches_dxf_class("", "TDbText"));
        assert!(!enabler.matches_dxf_class("LINE", ""));
        assert!(!enabler.matches_dxf_class("ACDBPLACEHOLDER", ""));
    }

    #[test]
    fn tarch_enabler_is_registered_in_default_registry() {
        let reg = crate::domains::default_enabler_registry();
        assert!(reg.ids().contains(&"enabler-tarch"));
        assert!(reg.lookup("TCH_WALL", "").is_some());
        assert!(reg.lookup("INSERT", "").is_none());
    }

    #[test]
    fn tarch_enabler_empty_payload_warns_not_panics() {
        let reg = crate::domains::default_enabler_registry();
        let raw = CustomEntityRawView {
            handle: 0x1F,
            dxf_name: "TCH_TEXT".to_string(),
            cpp_class_name: String::new(),
            layer: "0".to_string(),
            ..Default::default()
        };
        let record = reg.decode_entity(&raw);
        assert_eq!(record.enabler_id.as_deref(), Some("enabler-tarch"));
        assert!(record.output.primitives.is_empty());
        assert!(!record.output.warnings.is_empty());
    }

    #[test]
    fn tarch_enabler_garbage_payload_warns_not_panics() {
        let reg = crate::domains::default_enabler_registry();
        let raw = CustomEntityRawView {
            handle: 0x20,
            dxf_name: "TCH_PIPE".to_string(),
            cpp_class_name: String::new(),
            layer: "PIPE".to_string(),
            raw_bytes: vec![0xDE, 0xAD, 0xBE, 0xEF, 0x01, 0x02, 0x03, 0x04],
            ..Default::default()
        };
        let record = reg.decode_entity(&raw);
        assert_eq!(record.enabler_id.as_deref(), Some("enabler-tarch"));
    }

    #[test]
    fn tarch_enabler_forwards_dwg_version_and_handle_bits_to_t20_decoder() {
        let raw_with_meta = CustomEntityRawView {
            handle: 0x30,
            dxf_name: "TCH_WALL".to_string(),
            layer: "WALL".to_string(),
            raw_bytes: vec![0xDE, 0xAD, 0xBE, 0xEF],
            dwg_source_version: Some("AC1027".to_string()),
            dwg_handle_bits: 16,
            ..Default::default()
        };
        let reg = crate::domains::default_enabler_registry();
        let rec = reg.decode_entity(&raw_with_meta);
        assert_eq!(rec.enabler_id.as_deref(), Some("enabler-tarch"));
        // Malformed DWG framing must cleanly fall back without panicking.
        assert!(rec.output.primitives.is_empty());

        // Real UnknownEntity -> protocol::CustomEntityRawView preserves version & handle bits.
        let mut u = acadrust::entities::UnknownEntity::new("TCH_WALL");
        u.raw_dwg_data = Some(vec![0x01, 0x02]);
        u.dwg_source_version = Some(acadrust::types::DxfVersion::AC1027);
        u.dwg_handle_bits = 42;
        assert_eq!(
            u.dwg_source_version.map(|v| v.as_str().to_string()),
            Some("AC1027".to_string())
        );
        // Unknown version string in CustomEntityRawView must not panic.
        let bad_ver = CustomEntityRawView {
            dwg_source_version: Some("NOT_A_VER".to_string()),
            dwg_handle_bits: -1,
            ..raw_with_meta
        };
        let rec2 = reg.decode_entity(&bad_ver);
        assert_eq!(rec2.enabler_id.as_deref(), Some("enabler-tarch"));
    }

    #[test]
    fn resolve_label_height_ignores_physical_3d_height_on_openings_and_walls() {
        let mut opening = empty_decoded_for_test("TCH_OPENING", TarchEntityKind::Opening);
        opening.height = Some(2100.0);
        opening.object_scale = Some(100.0);
        assert!((resolve_label_height(&opening, 100.0, false) - 250.0).abs() < 1e-6);

        let mut wall = empty_decoded_for_test("TCH_WALL", TarchEntityKind::Wall);
        wall.height = Some(3000.0);
        assert!((resolve_label_height(&wall, 50.0, false) - 125.0).abs() < 1e-6);

        let mut text = empty_decoded_for_test("TCH_TEXT", TarchEntityKind::Text);
        text.height = Some(350.0);
        assert!((resolve_label_height(&text, 100.0, false) - 350.0).abs() < 1e-6);
    }

    #[test]
    fn t20_0c13_hvacduct_decodes_clean_coords_with_tail30_marker() {
        struct BW(Vec<bool>);
        impl BW {
            fn push_bits(&mut self, v: u64, n: usize) {
                for i in (0..n).rev() {
                    self.0.push(((v >> i) & 1) != 0);
                }
            }
            fn push_bytes(&mut self, bytes: &[u8]) {
                for &b in bytes {
                    self.push_bits(u64::from(b), 8);
                }
            }
            fn push_bd(&mut self, v: f64) {
                if v == 0.0 {
                    self.push_bits(2, 2);
                } else if v == 1.0 {
                    self.push_bits(1, 2);
                } else {
                    self.push_bits(0, 2);
                    self.push_bytes(&v.to_le_bytes());
                }
            }
            fn push_utf16(&mut self, s: &str) {
                let units: Vec<u16> = s.encode_utf16().collect();
                if units.len() < 256 {
                    self.push_bits(1, 2);
                    self.push_bits(units.len() as u64, 8);
                } else {
                    self.push_bits(0, 2);
                    self.push_bits((units.len() & 0xff) as u64, 8);
                    self.push_bits((units.len() >> 8) as u64, 8);
                }
                for u in units {
                    self.push_bytes(&u.to_le_bytes());
                }
            }
            fn into_bytes(self) -> Vec<u8> {
                let mut out = vec![0u8; self.0.len().div_ceil(8)];
                for (i, bit) in self.0.into_iter().enumerate() {
                    if bit {
                        out[i >> 3] |= 1 << (7 - (i & 7));
                    }
                }
                out
            }
        }

        let mut bw = BW(Vec::new());
        bw.push_bits(0x0c13, 16);
        bw.push_bits(0, 2);
        bw.push_bits(0x0413, 16);
        for v in [
            -1_080_442.5_f64,
            -1360.0,
            -227_240.7,
            -1_080_442.5,
            -1360.0,
            -227_088.2,
            0.0,
            0.0,
            1.0,
        ] {
            bw.push_bd(v);
        }
        bw.push_bits(0x1031_3aaa, 30);
        let ss = bw.0.len() as i64;
        bw.push_utf16("{B57091A6-F071-40A1-90B5-CF05B09C431A}");
        let end = bw.0.len() as i64;
        let raw = bw.into_bytes();
        assert!(crate::domains::tarch_tch::is_t20_0c13_header(&raw, 0));
        let dec = crate::domains::tarch_tch::decode_entity_with_stream(
            "TCH_DBHVACDUCT",
            &raw,
            Some(0),
            Some((ss, end)),
        )
        .expect("0c13 hvacduct");
        assert_eq!(dec.decoded_from, "tch_0c13_hvacduct");
        assert_eq!(dec.start, Some([-227_240.7, -1_080_442.5]));
        assert_eq!(dec.end, Some([-227_088.2, -1_080_442.5]));
        // Negative: non-0x0c13 header must not be routed through the 0x0c13 priority path.
        assert!(!crate::domains::tarch_tch::is_t20_0c13_header(&[0u8; 4], 0));
    }

    #[test]
    fn tarch_enabler_decode_rich_entity_matches_dto_and_marks_empty() {
        use cad_plugin_api::{CustomObjectEnabler, RichDecodeOutcome, ENABLER_RICH_RECORD_KEY};
        let enabler = TarchEnabler;
        // 1. Positive: DXF-coded TCH_TEXT matches the JSON DTO record field-for-field.
        let valid_raw = CustomEntityRawView {
            handle: 0x42,
            dxf_name: "TCH_TEXT".to_string(),
            layer: "ANNO".to_string(),
            dxf_codes: vec![
                (10, "100.0".to_string()),
                (20, "200.0".to_string()),
                (40, "3.5".to_string()),
                (1, "ROOM 101".to_string()),
            ],
            ..Default::default()
        };
        let fast = match enabler.decode_rich_entity(&valid_raw) {
            RichDecodeOutcome::Decoded(boxed) => *boxed
                .downcast::<TarchDecodedEntity>()
                .expect("TarchDecodedEntity"),
            _ => panic!("expected RichDecodeOutcome::Decoded for valid TCH_TEXT"),
        };
        let dto = enabler.decode_entity(&valid_raw);
        let mut from_json: TarchDecodedEntity = serde_json::from_value(
            dto.semantic_props
                .get(ENABLER_RICH_RECORD_KEY)
                .expect("decoded_record")
                .clone(),
        )
        .expect("deserialize decoded_record");
        // JSON round-trip drops the &'static str `decoded_from` field; hydrate it back like protocol.rs did.
        assert_eq!(from_json.decoded_from, "");
        assert_eq!(
            dto.semantic_props
                .get("decoded_from")
                .and_then(|v| v.as_str()),
            Some("dxf_group_codes")
        );
        from_json.decoded_from = fast.decoded_from;
        assert_eq!(serde_json::to_value(&fast).unwrap(), serde_json::to_value(&from_json).unwrap());
        assert_eq!(fast.decoded_from, "dxf_group_codes");
        assert_eq!(fast.handle, "42");
        assert_eq!(fast.layer, "ANNO");

        // 2. Negative: undecodable payload returns Empty (not Unsupported) so callers don't re-decode.
        let empty_raw = CustomEntityRawView {
            handle: 0x43,
            dxf_name: "TCH_WALL".to_string(),
            layer: "WALL".to_string(),
            raw_bytes: vec![0xDE, 0xAD, 0xBE, 0xEF],
            ..Default::default()
        };
        assert!(matches!(
            enabler.decode_rich_entity(&empty_raw),
            RichDecodeOutcome::Empty
        ));
    }

    fn empty_decoded_for_test(dxf_class: &str, kind: TarchEntityKind) -> TarchDecodedEntity {
        empty_tarch_entity(dxf_class, kind, "test")
    }
}

fn trim_float(v: f64) -> String {
    let s = format!("{:.4}", v);
    let s = s.trim_end_matches('0').trim_end_matches('.');
    s.to_string()
}

#[cfg(test)]
mod t7_and_trace_tests {
    use super::*;

    fn pt(x: f64, y: f64) -> crate::domains::tarch_binary::TchPoint {
        crate::domains::tarch_binary::TchPoint { x, y, z: 0.0, start_bit: 0, end_bit: 0, order: "xyz" }
    }

    fn anchor(first: Option<[f64; 2]>, height: Option<f64>) -> BinaryAnchorFields {
        BinaryAnchorFields { first, second: None, label: None, height, object_scale: None, object_scale_source: None }
    }

    #[test]
    fn t7_run_keeps_cluster_near_anchor_and_drops_million_scale_strays() {
        let points = [pt(100.0, 100.0), pt(3_328_965.0, 1.0e6), pt(400.0, 300.0)];
        let (verts, s, e, c) = t7_compressed_run(&points, &anchor(Some([90.0, 90.0]), None), 1.0);
        assert_eq!(verts, vec![[100.0, 100.0], [400.0, 300.0]]);
        assert_eq!((s, e, c), (Some([100.0, 100.0]), Some([400.0, 300.0]), Some([90.0, 90.0])));
    }

    #[test]
    fn t7_run_without_anchor_uses_densest_cluster_and_never_invents_center_from_strays() {
        let points = [pt(9.0e6, 9.0e6), pt(10.0, 10.0), pt(20.0, 10.0), pt(30.0, 15.0)];
        let (verts, s, _, c) = t7_compressed_run(&points, &anchor(None, None), 1.0);
        assert_eq!(verts, vec![[10.0, 10.0], [20.0, 10.0], [30.0, 15.0]]);
        assert_eq!((s, c), (Some([10.0, 10.0]), Some([10.0, 10.0])));
        let (empty, s, e, c) = t7_compressed_run(&[], &anchor(None, None), 1.0);
        assert!(empty.is_empty() && s.is_none() && e.is_none() && c.is_none());
    }

    #[test]
    fn t7_run_link_scales_with_text_height() {
        // height 50 -> link 5000: 4000 then 6000 chain on, a jump of 6000 to 12000 breaks it.
        let points = [pt(4000.0, 0.0), pt(6000.0, 0.0), pt(12_000.0, 0.0)];
        let (verts, ..) = t7_compressed_run(&points, &anchor(Some([0.0, 0.0]), Some(50.0)), 1.0);
        assert_eq!(verts, vec![[4000.0, 0.0], [6000.0, 0.0]]);
        // A tiny height still keeps the 1000 mm floor; a first vertex past it leaves nothing.
        let (verts, ..) =
            t7_compressed_run(&[pt(900.0, 0.0), pt(2100.0, 0.0)], &anchor(Some([0.0, 0.0]), Some(0.1)), 1.0);
        assert_eq!(verts, vec![[900.0, 0.0]]);
        let (verts, s, e, c) = t7_compressed_run(&[pt(1100.0, 0.0)], &anchor(Some([0.0, 0.0]), Some(0.1)), 1.0);
        assert!(verts.is_empty() && s.is_none() && e.is_none());
        assert_eq!(c, Some([0.0, 0.0]));
        // Non-positive or non-finite heights fall back to the height-free link.
        for h in [0.0, -5.0, f64::NAN] {
            let (verts, ..) = t7_compressed_run(&[pt(9000.0, 0.0)], &anchor(Some([0.0, 0.0]), Some(h)), 1.0);
            assert_eq!(verts, vec![[9000.0, 0.0]], "{h}");
        }
    }

    #[test]
    fn t7_long_path_array_is_not_truncated_and_strays_still_drop() {
        // A 60 m TCH_PATH_ARRAY along a road in a mm drawing, one vertex per metre, with a
        // million-scale stray double in the middle of the scan.
        let mut points: Vec<_> = (0..=60).map(|i| pt(f64::from(i) * 1000.0, 0.0)).collect();
        points.insert(30, pt(3_328_965.0, 1.0e6));
        let (verts, s, e, _) = t7_compressed_run(&points, &anchor(Some([0.0, 0.0]), Some(3.5)), 1.0);
        assert_eq!(verts.len(), 61);
        assert_eq!((s, e), (Some([0.0, 0.0]), Some([60_000.0, 0.0])));
        // A leader anchored at its far end keeps the vertices on both sides of the seed.
        let (verts, ..) = t7_compressed_run(&points, &anchor(Some([30_000.0, 0.0]), None), 1.0);
        assert_eq!(verts.len(), 61);
    }

    #[test]
    fn t7_links_follow_drawing_units() {
        // Metre drawing (unit_scale 0.001): the 10 m link is 10 units, so a stray 5 km away no
        // longer hides inside a 10 km window, while 1 m steps still chain.
        let points = [pt(0.0, 0.0), pt(1.0, 0.0), pt(2.0, 0.0), pt(5000.0, 0.0)];
        let (verts, ..) = t7_compressed_run(&points, &anchor(Some([0.0, 0.0]), None), 0.001);
        assert_eq!(verts, vec![[0.0, 0.0], [1.0, 0.0], [2.0, 0.0]]);
        // The text-height floor converts too: 1000 mm is 1 unit in a metre drawing.
        let (verts, ..) = t7_compressed_run(&[pt(0.9, 0.0), pt(2.5, 0.0)], &anchor(Some([0.0, 0.0]), Some(0.0025)), 0.001);
        assert_eq!(verts, vec![[0.9, 0.0]]);
        // Invalid unit scales fall back to millimetres instead of collapsing the link.
        for unit in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let (verts, ..) = t7_compressed_run(&[pt(9000.0, 0.0)], &anchor(Some([0.0, 0.0]), None), unit);
            assert_eq!(verts, vec![[9000.0, 0.0]], "{unit}");
        }
    }

    #[test]
    fn t7_densest_search_is_sampled_on_huge_runs() {
        // 100k clustered vertices plus far strays: the sampled search still lands in the cluster.
        let mut verts: Vec<[f64; 2]> = (0..100_000).map(|i| [f64::from(i % 1000), f64::from(i / 1000)]).collect();
        verts.extend([[9.0e6, 9.0e6], [-9.0e6, 0.0]]);
        let r = t7_densest_vertex(&verts, 1.0e4).expect("non-empty");
        assert!(r[0].abs() < 1000.0 && r[1].abs() < 100.0, "{r:?}");
        assert_eq!(t7_densest_vertex(&[], 1.0e4), None);
    }

    #[test]
    fn t7_label_is_longest_nonblank_item_on_one_line() {
        let items = vec!["  ".to_string(), "A1".to_string(), " 卫生间\r\n详图\n2 ".to_string()];
        assert_eq!(t7_longest_text_label(&items).as_deref(), Some("卫生间 详图 2"));
        assert_eq!(t7_longest_text_label(&[" ".to_string(), String::new()]), None);
        assert_eq!(t7_longest_text_label(&[]), None);
    }

    #[test]
    fn undecoded_unknown_reason_reflects_which_payload_exists() {
        let trace = |raw: Option<Vec<u8>>| {
            let mut u = acadrust::entities::UnknownEntity::new("TCH_MTEXT");
            u.common.layer = "PUB_TEXT".to_string();
            u.raw_dwg_data = raw.map(Into::into);
            let ent = EntityType::Unknown(Box::new(u));
            let EntityType::Unknown(inner) = &ent else { unreachable!() };
            undecoded_unknown_entity(&ent, inner)
        };
        let binary = trace(Some(vec![0u8; 8]));
        assert_eq!((binary.reason, binary.dwg_bytes, binary.layer.as_str()), ("binary_no_semantic_record", Some(8), "PUB_TEXT"));
        let empty = trace(Some(Vec::new()));
        assert_eq!((empty.reason, empty.dwg_bytes), ("no_payload", Some(0)));
        let none = trace(None);
        assert_eq!((none.reason, none.dwg_bytes, none.has_proxy_graphics), ("no_payload", None, false));
    }

    #[test]
    fn kind_tally_counts_each_kind_once() {
        let mut t = KindTally::default();
        for k in [TarchEntityKind::Wall, TarchEntityKind::Wall, TarchEntityKind::Axis, TarchEntityKind::Text] {
            t.add(k);
        }
        assert_eq!((t.walls, t.openings, t.axes, t.others), (2, 0, 1, 1));
    }
}
