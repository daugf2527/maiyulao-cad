//! Deterministic T20 Tianzheng (`TCH_*`) class-specific payload decoders.
//!
//! Ported from the MIT-licensed Tangent reader in
//! `https://github.com/DomCR/ACadSharp/pull/1310` (`feat: read the remaining
//! Tianzheng classes`), reusing this crate's existing [`tarch_binary`]
//! bitstream, string-stream, and cipher helpers.
//!
//! Scope (PR-A): anchored T20 trailing-stream readers only (`TDBXDATAMAP`
//! payloads with verified `stream_offset` / `payload_start`). Legacy T8
//! brute-force bit-scan decoders are intentionally excluded here so every
//! reader in this module runs in linear bounded time with strict finiteness
//! validation on every decoded float.

use crate::domains::tarch::normalize_tarch_label_text;
use crate::domains::tarch_binary::{
    decode_cipher, decode_cipher_0c13_keyed, find_string_stream, is_ciphertext,
    is_ciphertext_0c13_keyed, is_text_content, lookup_0c13_key, parse_properties, TchBitReader,
    TchStringEntry, T20_0C13_GUID,
};
use crate::protocol::{TarchDecodedEntity, TarchEntityKind};
use std::collections::BTreeMap;

/// XOR applied to ciphertext characters in an object's own context
/// (`TgDataEncrypt.ObjectXor`).
pub const OBJECT_XOR: u8 = 0x0A;
/// Closing marker of the sparse property block.
pub const BLOCK_END_MARKER: &str = "TDBXDATAMAP_BLOCK_END_";
/// Maximum number of stream entries scanned while walking a property block.
const MAX_PROPERTY_ENTRIES: usize = 4096;
/// Maximum bit span searched for an inline `(y, z, x)` path ending at `stream_offset`.
const MAX_INLINE_PATH_SPAN_BITS: i64 = 16_384;
/// Upper bound on decoded segment / step counts in a single entity.
const MAX_ELEMENT_COUNT: f64 = 64.0;
const OPENING_SKIPPED_STRINGS: usize = 11;
const ELEVATION_SKIPPED_STRINGS: usize = 8;
const ELEVATION_RIGHT_PROP: &str = "标高注释在右侧";
const RADIUS_CENTER_OFFSET: i64 = 34;
const RADIUS_CIRCLE_OFFSET: i64 = 168;
const RADIUS_STRINGS_AFTER_BLOCK: usize = 2;
const DIM2_ANCHOR_OFFSET: i64 = 110;
const DIM2_SKIPPED_STRINGS: usize = 9;
const DIM2_LABEL_PAPER_HEIGHT_MM: f64 = 3.0;
const DIM2_MAX_STREAM_SEGMENTS: i64 = 256;
const MOUNTROOF_SKIPPED_STRINGS: usize = 15;
const MOUNTROOF_POSITION_OFFSET: i64 = 66;
const DRAWINGINDEX_CENTER_BITS: i64 = 128;
const DRAWINGINDEX_ENTRIES: usize = 12;
const T20_0C13_TAG: u64 = 0x0c13;
#[cfg(test)]
const T20_0C13_WALL_HDR34: u64 = 0x304e_0c13;
#[cfg(test)]
const T20_0C13_TEXT_HDR34: u64 = 0x304e_0413;
const T20_0C13_DRAWINGNAME_HDR34: u64 = 0x304e_4104;
const T20_0C13_OPENING_HDR34: u64 = 0x304d_0159;
const T20_0C13_OPENING_PLAIN_HDR34: u64 = 0x304d_0272;
const T20_0C13_OPENING_E0613_HDR34: u64 = 0x304e_0613;
const T20_0C13_OPENING_D0172_HDR34: u64 = 0x304d_0172;
const T20_0C13_ELEV_HDR34: u64 = 0x304d_0141;
const T20_0C13_ELEV_ALT_HDR34: u64 = 0x304d_01a0;
const T20_0C13_ELEV_E0413_HDR34: u64 = 0x304e_0413;
const T20_0C13_COLUMN_HDR34: u64 = 0x304e_0913;
const T20_0C13_EQUIP_HDR34: u64 = 0x304e_0101;
const T20_0C13_RUPTURE_HDR34: u64 = 0x304e_0213;
const T20_0C13_RECT_HDR34: u64 = 0x304e_0313;
const T20_0C13_RECT_TAIL6: u64 = 0b100110;
const T20_0C13_ARROW_HDR34: u64 = 0x304e_0413;
const T20_0C13_ARROW_ALT_HDR34: u64 = 0x304e_40e0;
const T20_0C13_ARROW_ALT_PFX12: u64 = 0x0413;
const T20_0C13_ARROW_TAG16: u64 = 0x0613;
const T20_0C13_AXIS_HDR34: u64 = 0x304d_0141;
const T20_0C13_AXIS_SINGLE_HDR34: u64 = 0x304e_0762;
const T20_0C13_AXIS_STUB_HDR34: u64 = 0x304d_0180;
const T20_0C13_AXIS_MARKER8: u64 = 0x13;
const T20_0C13_INDEX_0240_HDR34: u64 = 0x304d_0240;
const T20_0C13_INDEX_0372_HDR34: u64 = 0x304d_0372;
const T20_0C13_INDEX_0413_HDR34: u64 = 0x304e_0413;
const T20_0C13_INDEX_REM10: u64 = 0x2;
const MAX_ARROW_POINTS: usize = 32;
const MAX_AXIS_BUBBLES: usize = 128;
const MAX_POST_STRINGS: usize = 512;
const T20_0C13_HVACDIM_HDR34: u64 = 0x304e_4210;
const T20_0C13_HVACDIM_PT34_MARKER: u64 = 0x0540_0000;
const T20_0C13_HVACDIM_REAL_TAG10: u64 = 0x105;
const T20_0C13_HVACDUCT_TAIL30: u64 = 0x1031_3aaa;
/// Exact 12-bit encoding of two zero `BD3(0, 0, 0)` anchors (`6 x 0b10`) closing a `TCH_MULTILEADER`.
const T20_0C13_MLEADER_ZERO_BD3_TAIL12: u64 = 0xaaa;
const MAX_SHEET_DIM: usize = 512;
const MAX_SHEET_CELLS: usize = 4096;
const T20_0C13_ELEV_ALT_POS_OFFSET: i64 = 61;
const T20_0C13_ELEV_E0413_POS_OFFSET: i64 = 50;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TchWall {
    pub start: [f64; 3],
    pub end: [f64; 3],
    pub left: f64,
    pub right: f64,
    pub height: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TchOpening {
    pub position: [f64; 3],
    pub width: f64,
    pub half_thickness: f64,
    pub height: f64,
    pub usage: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TchElevation {
    pub position: [f64; 3],
    pub level: Option<String>,
    pub is_right_handed: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TchText {
    pub insertion_point: Option<[f64; 2]>,
    pub value: Option<String>,
    pub height: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TchRadiusDim {
    pub center: [f64; 3],
    pub circle_point: [f64; 3],
    pub leader_length: f64,
    pub radius: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TchDimension2 {
    pub anchor: [f64; 3],
    pub direction: f64,
    pub dimline_offset: f64,
    pub segments: Vec<f64>,
    pub is_angular: bool,
    pub dimension_arc_radius: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TchStairGeometry {
    pub position: [f64; 3],
    pub riser: f64,
    pub tread_depth: f64,
    pub handrail_offset: f64,
    pub first_step_offset: f64,
    pub tread_line_count: i64,
    pub width: f64,
    pub handrail_band: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TchMountRoof {
    pub position: [f64; 3],
    pub angle: f64,
    pub axial_length: f64,
    pub span: f64,
    pub step: f64,
    pub edge_distance: f64,
    pub stored_length: f64,
    pub height: f64,
    pub wall_height: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TchDrawingIndex {
    pub center: [f64; 3],
    pub scale: f64,
    pub rotation: f64,
    pub radius: f64,
    pub index_label: Option<String>,
    pub drawing_label: Option<String>,
    pub scale_text: Option<String>,
    pub scale_text_point: [f64; 2],
    pub text_height: f64,
}

#[derive(Clone, Copy)]
struct StairLayout {
    strings_after_block: usize,
    value_count: usize,
    riser: usize,
    tread_depth: usize,
    handrail_offset: usize,
    first_step_offset: usize,
    lines: usize,
    width: usize,
    handrail_band: usize,
}

const RECT_STAIR_LAYOUT: StairLayout = StairLayout {
    strings_after_block: 3,
    value_count: 12,
    riser: 0,
    tread_depth: 1,
    handrail_offset: 2,
    first_step_offset: 3,
    lines: 4,
    width: 6,
    handrail_band: 11,
};

const PARALLEL_STAIR_LAYOUT: StairLayout = StairLayout {
    strings_after_block: 2,
    value_count: 16,
    riser: 1,
    tread_depth: 2,
    handrail_offset: 3,
    first_step_offset: 7,
    lines: 8,
    width: 10,
    handrail_band: 15,
};

enum IndexEntry {
    Number(f64),
    Text(String),
}

use crate::domains::tarch_legacy_mleader::MAX_ABS_SITE_COORD;

#[inline]
fn is_valid_coord(value: f64) -> bool {
    value.is_finite() && (value == 0.0 || value.is_normal()) && value.abs() <= MAX_ABS_SITE_COORD
}

#[inline]
fn finite_pos(value: f64) -> bool {
    value.is_finite() && value.is_normal() && value > 0.0 && value <= MAX_ABS_SITE_COORD
}

#[inline]
fn finite_nonneg(value: f64) -> bool {
    value.is_finite() && (value == 0.0 || value.is_normal()) && value >= 0.0 && value <= MAX_ABS_SITE_COORD
}

#[inline]
fn finite_pt(pt: [f64; 3]) -> bool {
    is_valid_coord(pt[0]) && is_valid_coord(pt[1]) && is_valid_coord(pt[2])
}

fn is_content_string(value: &str, key_0c13: Option<u32>) -> bool {
    value.len() > 1
        && !is_ciphertext(value)
        && !key_0c13.is_some_and(|k| is_ciphertext_0c13_keyed(value, k))
        && !value.starts_with("TDBXDATAMAP")
        && !value.starts_with("T20")
        && !value.starts_with('{')
}

fn read_streamed_double(reader: &mut TchBitReader<'_>, xor: u8) -> Option<f64> {
    let cipher = reader.read_utf16_string_strict()?;
    let text = decode_cipher(&cipher, xor)?;
    let value = text.trim().parse::<f64>().ok()?;
    value.is_finite().then_some(value)
}

fn parse_0c13_number_keyed(raw_value: &str, key: (u32, u8)) -> Option<f64> {
    let decoded = if is_ciphertext_0c13_keyed(raw_value, key.0) {
        decode_cipher_0c13_keyed(raw_value, key.0, key.1)?
    } else if is_ciphertext(raw_value)
        || raw_value.chars().any(|c| (c as u32) >= 0x00c0)
    {
        return None;
    } else {
        raw_value.to_string()
    };
    let value = decoded.trim().parse::<f64>().ok()?;
    value.is_finite().then_some(value)
}

fn read_streamed_double_0c13(reader: &mut TchBitReader<'_>, key: (u32, u8)) -> Option<f64> {
    let raw_value = reader.read_utf16_string_strict()?;
    parse_0c13_number_keyed(&raw_value, key)
}

/// Strictly detect `T20` `0x0c 0x13` payload headers (never guesses between keys).
pub fn is_t20_0c13_header(payload: &[u8], payload_start: i64) -> bool {
    payload_start >= 0 && TchBitReader::new(payload, payload_start).read_bits(16) == Some(T20_0C13_TAG)
}

fn resolve_0c13_key(payload: &[u8], stream_offset: i64, payload_start: i64) -> Option<(u32, u8)> {
    if !is_t20_0c13_header(payload, payload_start) {
        return None;
    }
    let guid = TchBitReader::new(payload, stream_offset).read_utf16_string_strict()?;
    lookup_0c13_key(&guid)
}

/// Locate an exact `T20` `0x0c 0x13` geometry record matching
/// `<marker:16> + N * BD3(y, z, x) + [tail16] == stream_start`.
fn find_0c13_bd3_exact<const N: usize>(
    raw: &[u8],
    ps: i64,
    stream_start: i64,
    marker: u64,
    tail16: Option<u64>,
) -> Option<[[f64; 3]; N]> {
    let mut pos = ps.checked_add(18)?;
    let limit = stream_start.checked_sub(16)?;
    let tail_bits = if tail16.is_some() { 16 } else { 0 };
    while pos <= limit {
        if TchBitReader::new(raw, pos).read_bits(16) == Some(marker) {
            let mut r = TchBitReader::new(raw, pos + 16);
            let mut pts = [[0.0; 3]; N];
            let mut ok = true;
            for pt in &mut pts {
                let (Some((y, _)), Some((z, _)), Some((x, _))) = (
                    r.read_bit_double_strict(),
                    r.read_bit_double_strict(),
                    r.read_bit_double_strict(),
                ) else {
                    ok = false;
                    break;
                };
                if !finite_pt([x, y, z]) {
                    ok = false;
                    break;
                }
                *pt = [x, y, z];
            }
            if ok && r.position + tail_bits == stream_start {
                let tail_ok = match tail16 {
                    Some(expected) => r.read_bits(16) == Some(expected),
                    None => true,
                };
                if tail_ok {
                    return Some(pts);
                }
            }
        }
        pos += 1;
    }
    None
}

fn read_wall_baseline_0c13(
    payload: &[u8],
    stream_offset: i64,
    payload_start: i64,
) -> Option<([f64; 3], [f64; 3])> {
    let pts = find_0c13_bd3_exact::<2>(payload, payload_start, stream_offset, 0x0c13, None)?;
    Some((pts[0], pts[1]))
}

fn read_text_pos_0c13(
    dxf_name: &str,
    payload: &[u8],
    stream_offset: i64,
    payload_start: i64,
) -> Option<[f64; 2]> {
    if dxf_name.eq_ignore_ascii_case("TCH_DRAWINGNAME") {
        let hdr34 = TchBitReader::new(payload, payload_start).read_bits(34)?;
        if hdr34 != T20_0C13_DRAWINGNAME_HDR34 {
            return None;
        }
        let span = stream_offset - payload_start;
        let off = match span {
            176 | 240 => 42,
            304 | 368 => 170,
            _ => return None,
        };
        let mut r = TchBitReader::new(payload, payload_start.checked_add(off)?);
        let (y, _) = r.read_bit_double_strict()?;
        let (z, _) = r.read_bit_double_strict()?;
        let (x, _) = r.read_bit_double_strict()?;
        if !finite_pt([x, y, z]) || r.position != stream_offset {
            return None;
        }
        return Some([x, y]);
    }
    let tail = if dxf_name.eq_ignore_ascii_case("TCH_MTEXT") {
        Some(0x0213)
    } else {
        None
    };
    let [pt] = find_0c13_bd3_exact::<1>(payload, payload_start, stream_offset, 0x0413, tail)?;
    Some([pt[0], pt[1]])
}

fn skip_string(reader: &mut TchBitReader<'_>) -> bool {
    let Some(len) = reader.read_bit_short() else {
        return false;
    };
    if len < 0 || len > 4096 {
        return false;
    }
    let next = reader.position + len * 16;
    if next > reader.length_bits() {
        return false;
    }
    reader.position = next;
    true
}

fn skip_property_block<'a>(
    payload: &'a [u8],
    stream_offset: i64,
    fallback_skip: usize,
) -> Option<TchBitReader<'a>> {
    let mut reader = TchBitReader::new(payload, stream_offset);
    for _ in 0..512 {
        if reader.position >= reader.length_bits() - 16 {
            break;
        }
        let Some(value) = reader.read_utf16_string_strict() else {
            break;
        };
        if value == BLOCK_END_MARKER {
            return Some(reader);
        }
    }
    let mut reader = TchBitReader::new(payload, stream_offset);
    for _ in 0..fallback_skip {
        if !skip_string(&mut reader) {
            return None;
        }
    }
    Some(reader)
}

fn read_property_entries(payload: &[u8], stream_offset: i64) -> Vec<TchStringEntry> {
    let mut reader = TchBitReader::new(payload, stream_offset);
    let mut entries = Vec::new();
    for _ in 0..MAX_PROPERTY_ENTRIES {
        if reader.position >= reader.length_bits() - 16 {
            break;
        }
        let start_bit = reader.position;
        let Some(text) = reader.read_utf16_string_strict() else {
            break;
        };
        if text == BLOCK_END_MARKER {
            break;
        }
        if text.len() > 200 {
            break;
        }
        entries.push(TchStringEntry {
            start_bit,
            end_bit: reader.position,
            text,
        });
    }
    entries
}

fn read_stream_properties(payload: &[u8], stream_offset: i64) -> BTreeMap<String, Option<String>> {
    let entries = read_property_entries(payload, stream_offset);
    parse_properties(&entries)
}

/// Find a unique run of `count` inline `(y, z, x)` BitDoubles ending at
/// `end_bit`, bounded by `min_start` and `MAX_INLINE_PATH_SPAN_BITS`.
pub fn try_read_inline_path_from(
    payload: &[u8],
    count: usize,
    end_bit: i64,
    min_start: i64,
) -> Option<Vec<[f64; 3]>> {
    let bits = payload.len() as i64 * 8;
    if count == 0 || end_bit <= 0 || end_bit > bits {
        return None;
    }
    let lower = min_start.max(0).max(end_bit - MAX_INLINE_PATH_SPAN_BITS);
    let mut found: Option<Vec<[f64; 3]>> = None;
    for start in lower..end_bit {
        let mut reader = TchBitReader::new(payload, start);
        let mut points = Vec::with_capacity(count);
        let mut readable = true;
        for _ in 0..count {
            let (Some(y), Some(z), Some(x)) = (
                reader.read_bit_double_strict().map(|(v, _)| v),
                reader.read_bit_double_strict().map(|(v, _)| v),
                reader.read_bit_double_strict().map(|(v, _)| v),
            ) else {
                readable = false;
                break;
            };
            if !finite_pt([x, y, z]) {
                readable = false;
                break;
            }
            points.push([x, y, z]);
        }
        if !readable || reader.position != end_bit {
            continue;
        }
        if found.is_some() {
            return None;
        }
        found = Some(points);
    }
    found
}

fn read_inline_position(payload: &[u8], offset: i64) -> Option<[f64; 3]> {
    let mut r = TchBitReader::new(payload, offset);
    let (y, _) = r.read_bit_double_strict()?;
    let (z, _) = r.read_bit_double_strict()?;
    let (x, _) = r.read_bit_double_strict()?;
    let pt = [x, y, z];
    finite_pt(pt).then_some(pt)
}

fn read_inline_raw_position(payload: &[u8], offset: i64) -> Option<[f64; 3]> {
    let mut r = TchBitReader::new(payload, offset);
    let y = r.read_raw_double()?;
    let x = r.read_raw_double()?;
    let pt = [x, y, 0.0];
    finite_pt(pt).then_some(pt)
}

fn find_usage_text(
    reader: &mut TchBitReader<'_>,
    limit: usize,
    key_0c13: Option<u32>,
) -> Option<String> {
    for _ in 0..limit {
        let value = reader.read_utf16_string_strict()?;
        if !is_content_string(&value, key_0c13) {
            continue;
        }
        let following = reader.read_utf16_string_strict()?;
        return Some(if is_content_string(&following, key_0c13) {
            following
        } else {
            value
        });
    }
    None
}

/// For `0x0c13` opening variants whose stream starts with a property block,
/// scan for usage text only after `BLOCK_END_MARKER` so property labels are
/// never mistaken for visible door/window tags.
fn find_opening_usage_after_block_end(
    payload: &[u8],
    stream_offset: i64,
    key_0c13: u32,
) -> Option<String> {
    let mut reader = TchBitReader::new(payload, stream_offset);
    for _ in 0..512 {
        if reader.position >= reader.length_bits() - 16 {
            return None;
        }
        let value = reader.read_utf16_string_strict()?;
        if value == BLOCK_END_MARKER {
            return find_usage_text(&mut reader, OPENING_SKIPPED_STRINGS, Some(key_0c13));
        }
    }
    None
}

fn find_level_text(payload: &[u8], stream_offset: i64) -> Option<String> {
    let mut reader = TchBitReader::new(payload, stream_offset);
    let bits = payload.len() as i64 * 8;
    for _ in 0..24 {
        if reader.position >= bits {
            break;
        }
        let value = reader.read_utf16_string_strict()?;
        if value.len() > 1 && !is_ciphertext(&value) && value.trim().parse::<f64>().is_ok() {
            return Some(value);
        }
    }
    None
}

pub fn read_tch_wall(payload: &[u8], stream_offset: i64, payload_start: i64) -> Option<TchWall> {
    if stream_offset < 0 || payload_start < 0 {
        return None;
    }
    let key_0c13 = resolve_0c13_key(payload, stream_offset, payload_start);
    let (start, end) = if key_0c13.is_some() {
        read_wall_baseline_0c13(payload, stream_offset, payload_start)?
    } else {
        let baseline = try_read_inline_path_from(payload, 2, stream_offset, payload_start + 16)?;
        (baseline[0], baseline[1])
    };
    let mut reader = skip_property_block(payload, stream_offset, 28)?;
    for _ in 0..4 {
        if !skip_string(&mut reader) {
            return None;
        }
    }
    let (left, right, height) = if let Some(key) = key_0c13 {
        (
            read_streamed_double_0c13(&mut reader, key)?,
            read_streamed_double_0c13(&mut reader, key)?,
            read_streamed_double_0c13(&mut reader, key)?,
        )
    } else {
        (
            read_streamed_double(&mut reader, OBJECT_XOR)?,
            read_streamed_double(&mut reader, OBJECT_XOR)?,
            read_streamed_double(&mut reader, OBJECT_XOR)?,
        )
    };
    if !finite_nonneg(left) || !finite_nonneg(right) || !finite_pos(left + right) || !finite_pos(height) {
        return None;
    }
    Some(TchWall {
        start,
        end,
        left,
        right,
        height,
    })
}

pub fn tch_wall_outline(wall: &TchWall) -> Vec<[f64; 2]> {
    let (dx, dy) = (wall.end[0] - wall.start[0], wall.end[1] - wall.start[1]);
    let len = (dx * dx + dy * dy).sqrt();
    if !finite_pos(len) {
        return Vec::new();
    }
    let (nx, ny) = (-dy / len, dx / len);
    vec![
        [wall.start[0] + wall.left * nx, wall.start[1] + wall.left * ny],
        [wall.end[0] + wall.left * nx, wall.end[1] + wall.left * ny],
        [wall.end[0] - wall.right * nx, wall.end[1] - wall.right * ny],
        [wall.start[0] - wall.right * nx, wall.start[1] - wall.right * ny],
    ]
}

fn read_tch_opening_0c13(
    payload: &[u8],
    stream_offset: i64,
    payload_start: i64,
    key: (u32, u8),
) -> Option<TchOpening> {
    let hdr34 = TchBitReader::new(payload, payload_start).read_bits(34)?;
    let [position, _] =
        find_0c13_bd3_exact::<2>(payload, payload_start, stream_offset, 0x0613, None)?;
    let (mut r, usage) = match hdr34 {
        T20_0C13_OPENING_HDR34 => {
            let mut r_usage = TchBitReader::new(payload, stream_offset);
            let usage = find_usage_text(&mut r_usage, OPENING_SKIPPED_STRINGS, Some(key.0));
            let mut r = TchBitReader::new(payload, stream_offset);
            for _ in 0..=OPENING_SKIPPED_STRINGS {
                if !skip_string(&mut r) {
                    return None;
                }
            }
            (r, usage)
        }
        T20_0C13_OPENING_PLAIN_HDR34
        | T20_0C13_OPENING_E0613_HDR34
        | T20_0C13_OPENING_D0172_HDR34 => {
            let mut r = skip_property_block(payload, stream_offset, 0)?;
            let usage = find_opening_usage_after_block_end(payload, stream_offset, key.0);
            for _ in 0..2 {
                if !skip_string(&mut r) {
                    return None;
                }
            }
            (r, usage)
        }
        _ => return None,
    };
    let width = read_streamed_double_0c13(&mut r, key)?;
    let half_thickness = read_streamed_double_0c13(&mut r, key)?;
    let height = read_streamed_double_0c13(&mut r, key)?;
    if !finite_pos(width) || !finite_nonneg(half_thickness) || !finite_pos(height) {
        return None;
    }
    Some(TchOpening {
        position,
        width,
        half_thickness,
        height,
        usage,
    })
}

pub fn read_tch_opening(
    payload: &[u8],
    stream_offset: i64,
    payload_start: i64,
) -> Option<TchOpening> {
    if stream_offset < 0 || payload_start < 0 {
        return None;
    }
    if let Some(key) = resolve_0c13_key(payload, stream_offset, payload_start) {
        return read_tch_opening_0c13(payload, stream_offset, payload_start, key);
    }
    let mut r_usage = TchBitReader::new(payload, stream_offset);
    let usage = find_usage_text(&mut r_usage, OPENING_SKIPPED_STRINGS, None);
    let mut r = TchBitReader::new(payload, stream_offset);
    for _ in 0..OPENING_SKIPPED_STRINGS {
        if !skip_string(&mut r) {
            return None;
        }
    }
    let position = read_inline_position(payload, payload_start + 52)?;
    if !skip_string(&mut r) {
        return None;
    }
    let width = read_streamed_double(&mut r, OBJECT_XOR)?;
    let half_thickness = read_streamed_double(&mut r, OBJECT_XOR)?;
    let height = read_streamed_double(&mut r, OBJECT_XOR)?;
    if !finite_pos(width) || !finite_nonneg(half_thickness) || !finite_pos(height) {
        return None;
    }
    Some(TchOpening {
        position,
        width,
        half_thickness,
        height,
        usage,
    })
}

pub fn read_tch_elevation(
    payload: &[u8],
    stream_offset: i64,
    payload_start: i64,
) -> Option<TchElevation> {
    if stream_offset < 0 || payload_start < 0 {
        return None;
    }
    let key_0c13 = resolve_0c13_key(payload, stream_offset, payload_start);
    let position = if key_0c13.is_some() {
        let hdr34 = TchBitReader::new(payload, payload_start).read_bits(34)?;
        let pos_off = match hdr34 {
            T20_0C13_ELEV_HDR34 => 78,
            T20_0C13_ELEV_ALT_HDR34 => T20_0C13_ELEV_ALT_POS_OFFSET,
            T20_0C13_ELEV_E0413_HDR34 => T20_0C13_ELEV_E0413_POS_OFFSET,
            _ => return None,
        };
        read_inline_raw_position(payload, payload_start + pos_off)?
    } else {
        read_inline_raw_position(payload, payload_start + 78)?
    };
    let level = find_level_text(payload, stream_offset);
    let mut r = TchBitReader::new(payload, stream_offset);
    for _ in 0..ELEVATION_SKIPPED_STRINGS {
        if !skip_string(&mut r) {
            return None;
        }
    }
    let _ = if let Some(key) = key_0c13 {
        read_streamed_double_0c13(&mut r, key)
    } else {
        read_streamed_double(&mut r, OBJECT_XOR)
    };
    let entries = read_property_entries(payload, stream_offset);
    let is_right_handed = entries.iter().any(|e| e.text == ELEVATION_RIGHT_PROP);
    Some(TchElevation {
        position,
        level,
        is_right_handed,
    })
}

/// Read a T20 text-class payload strictly from its verified string stream
/// (linear walk after the property block; never scans arbitrary bit offsets).
pub fn read_tch_text(payload: &[u8], stream_offset: i64, payload_start: i64) -> Option<TchText> {
    if stream_offset < 0 || payload_start < 0 {
        return None;
    }
    let (_, stream_end) = find_string_stream(payload, payload.len() as i64 * 8)?;
    read_tch_text_with_end("TCH_TEXT", payload, (stream_offset, stream_end), payload_start)
}

fn read_tch_text_with_end(
    dxf_name: &str,
    payload: &[u8],
    stream: (i64, i64),
    payload_start: i64,
) -> Option<TchText> {
    let (stream_offset, stream_end) = stream;
    if stream_offset < 0 || stream_end <= stream_offset || payload_start < 0 {
        return None;
    }
    let key_0c13 = resolve_0c13_key(payload, stream_offset, payload_start);
    let mut insertion_point = None;
    if key_0c13.is_some() {
        insertion_point = read_text_pos_0c13(dxf_name, payload, stream_offset, payload_start);
    } else if payload.len() as i64 * 8 >= payload_start + 152 + 64 {
        let y = TchBitReader::new(payload, payload_start + 84).read_raw_double();
        let x = TchBitReader::new(payload, payload_start + 152).read_raw_double();
        if let (Some(x), Some(y)) = (x, y) {
            if is_valid_coord(x) && is_valid_coord(y) {
                insertion_point = Some([x, y]);
            }
        }
    }
    let mut head = TchBitReader::new(payload, stream_offset);
    let scale = if skip_string(&mut head) {
        if let Some(key) = key_0c13 {
            read_streamed_double_0c13(&mut head, key).filter(|s| finite_pos(*s))
        } else {
            read_streamed_double(&mut head, OBJECT_XOR).filter(|s| finite_pos(*s))
        }
    } else {
        None
    };
    let mut r = skip_property_block(payload, stream_offset, 0)?;
    if let Some(key) = key_0c13 {
        if !skip_string(&mut r) || !skip_string(&mut r) {
            return None;
        }
        let raw_text = r.read_utf16_string_strict()?;
        let value = (!raw_text.trim().is_empty()).then_some(raw_text);
        let height = if dxf_name.eq_ignore_ascii_case("TCH_DRAWINGNAME") {
            if !skip_string(&mut r) || !skip_string(&mut r) {
                None
            } else {
                scale.zip(read_streamed_double_0c13(&mut r, key)).and_then(|(s, h)| {
                    let v = h * s;
                    finite_pos(v).then_some(v)
                })
            }
        } else {
            scale.zip(read_streamed_double_0c13(&mut r, key)).and_then(|(s, h)| {
                let v = h * s;
                finite_pos(v).then_some(v)
            })
        };
        return Some(TchText {
            insertion_point,
            value,
            height,
        });
    }
    let mut best: Option<(String, i64)> = None;
    for _ in 0..MAX_PROPERTY_ENTRIES {
        if r.position >= stream_end {
            break;
        }
        let Some(text) = r.read_utf16_string_strict() else {
            break;
        };
        let end_bit = r.position;
        if is_text_content(&text)
            && best
                .as_ref()
                .is_none_or(|(b, _)| text.chars().count() > b.chars().count())
        {
            best = Some((text, end_bit));
        }
    }
    let (value, value_end) = match best {
        Some((v, e)) => (Some(v), Some(e)),
        None => (None, None),
    };
    let height = value_end.zip(scale).and_then(|(e, s)| {
        let mut hr = TchBitReader::new(payload, e);
        let scaled = read_streamed_double(&mut hr, OBJECT_XOR)?;
        let h = scaled * s;
        finite_pos(h).then_some(h)
    });
    Some(TchText {
        insertion_point,
        value,
        height,
    })
}

pub fn read_tch_radius_dim(
    payload: &[u8],
    stream_offset: i64,
    payload_start: i64,
) -> Option<TchRadiusDim> {
    if stream_offset < 0 || payload_start < 0 {
        return None;
    }
    let center = read_inline_position(payload, payload_start + RADIUS_CENTER_OFFSET)?;
    let circle_point = read_inline_raw_position(payload, payload_start + RADIUS_CIRCLE_OFFSET)?;
    let mut head = TchBitReader::new(payload, stream_offset);
    if !skip_string(&mut head) {
        return None;
    }
    let scale = read_streamed_double(&mut head, OBJECT_XOR)?;
    let mut r = skip_property_block(payload, stream_offset, 0)?;
    for _ in 0..RADIUS_STRINGS_AFTER_BLOCK {
        if !skip_string(&mut r) {
            return None;
        }
    }
    let flags = read_streamed_double(&mut r, OBJECT_XOR)?;
    let leader = read_streamed_double(&mut r, OBJECT_XOR)?;
    if !finite_pos(scale) || ((flags as i64) & 0x10) != 0 || leader == 0.0 {
        return None;
    }
    let radius = ((center[0] - circle_point[0]).powi(2) + (center[1] - circle_point[1]).powi(2))
        .sqrt();
    if !finite_pos(radius) {
        return None;
    }
    Some(TchRadiusDim {
        center,
        circle_point,
        leader_length: leader.abs() * scale,
        radius,
    })
}

pub fn read_tch_dimension2(
    payload: &[u8],
    stream_offset: i64,
    payload_start: i64,
) -> Option<TchDimension2> {
    if stream_offset < 0 || payload_start < 0 {
        return None;
    }
    let anchor = read_inline_position(payload, payload_start + DIM2_ANCHOR_OFFSET)?;
    let mut head = TchBitReader::new(payload, stream_offset);
    if !skip_string(&mut head) {
        return None;
    }
    let scale = read_streamed_double(&mut head, OBJECT_XOR)?;
    if !finite_pos(scale) {
        return None;
    }
    let mut r = TchBitReader::new(payload, stream_offset);
    for _ in 0..DIM2_SKIPPED_STRINGS {
        if !skip_string(&mut r) {
            return None;
        }
    }
    let direction = read_streamed_double(&mut r, OBJECT_XOR)?;
    let dimline_offset = read_streamed_double(&mut r, OBJECT_XOR)? * scale;
    let count = read_streamed_double(&mut r, OBJECT_XOR)?;
    if !dimline_offset.is_finite()
        || count < 1.0
        || count > MAX_ELEMENT_COUNT
        || count != count.floor()
    {
        return None;
    }
    let mut segments = Vec::with_capacity(count as usize);
    for _ in 0..(count as usize) {
        segments.push(read_streamed_double(&mut r, OBJECT_XOR)?);
    }
    let flags = read_streamed_double(&mut r, OBJECT_XOR)?;
    let is_angular = ((flags as i64) & 0x10) != 0;
    let dimension_arc_radius = if is_angular {
        let radius = read_streamed_double(&mut r, OBJECT_XOR)?;
        if !finite_pos(radius) || segments.len() != 1 {
            return None;
        }
        Some(radius)
    } else {
        None
    };
    Some(TchDimension2 {
        anchor,
        direction,
        dimline_offset,
        segments,
        is_angular,
        dimension_arc_radius,
    })
}

fn read_stair_geometry(
    payload: &[u8],
    stream_offset: i64,
    layout: StairLayout,
) -> Option<TchStairGeometry> {
    let pos = try_read_inline_path_from(payload, 1, stream_offset, 16)?;
    let mut r = skip_property_block(payload, stream_offset, 0)?;
    for _ in 0..layout.strings_after_block {
        if !skip_string(&mut r) {
            return None;
        }
    }
    let mut v = Vec::with_capacity(layout.value_count);
    for _ in 0..layout.value_count {
        v.push(read_streamed_double(&mut r, OBJECT_XOR)?);
    }
    let riser = v[layout.riser];
    let tread_depth = v[layout.tread_depth];
    let handrail_offset = v[layout.handrail_offset];
    let first_step_offset = v[layout.first_step_offset];
    let lines = v[layout.lines];
    let width = v[layout.width];
    let handrail_band = v[layout.handrail_band];
    if lines < 2.0 || lines > MAX_ELEMENT_COUNT || lines != lines.floor() {
        return None;
    }
    let dims_ok = finite_pos(width)
        && finite_pos(tread_depth)
        && finite_pos(handrail_offset)
        && finite_pos(riser)
        && finite_nonneg(first_step_offset)
        && finite_nonneg(handrail_band)
        && handrail_offset < width * 0.5
        && handrail_band < handrail_offset;
    dims_ok.then_some(TchStairGeometry {
        position: pos[0],
        riser,
        tread_depth,
        handrail_offset,
        first_step_offset,
        tread_line_count: lines as i64,
        width,
        handrail_band,
    })
}

pub fn read_tch_rect_stair(payload: &[u8], stream_offset: i64) -> Option<TchStairGeometry> {
    read_stair_geometry(payload, stream_offset, RECT_STAIR_LAYOUT)
}

pub fn read_tch_parallel_stair(payload: &[u8], stream_offset: i64) -> Option<TchStairGeometry> {
    read_stair_geometry(payload, stream_offset, PARALLEL_STAIR_LAYOUT)
}

pub fn read_tch_mount_roof(
    payload: &[u8],
    stream_offset: i64,
    payload_start: i64,
) -> Option<TchMountRoof> {
    if stream_offset < 0 || payload_start < 0 {
        return None;
    }
    let mut r = TchBitReader::new(payload, stream_offset);
    for _ in 0..MOUNTROOF_SKIPPED_STRINGS {
        if !skip_string(&mut r) {
            return None;
        }
    }
    let position = read_inline_position(payload, payload_start + MOUNTROOF_POSITION_OFFSET)?;
    let angle = read_streamed_double(&mut r, OBJECT_XOR)?;
    let axial_length = read_streamed_double(&mut r, OBJECT_XOR)?;
    let span = read_streamed_double(&mut r, OBJECT_XOR)?;
    let step = read_streamed_double(&mut r, OBJECT_XOR)?;
    let edge_distance = read_streamed_double(&mut r, OBJECT_XOR)?;
    let stored_length = read_streamed_double(&mut r, OBJECT_XOR)?;
    let height = read_streamed_double(&mut r, OBJECT_XOR)?;
    let wall_height = read_streamed_double(&mut r, OBJECT_XOR)?;
    if !finite_nonneg(axial_length)
        || !finite_pos(span)
        || !finite_nonneg(step)
        || !finite_nonneg(edge_distance)
        || !finite_nonneg(stored_length)
        || !finite_pos(height)
        || !finite_nonneg(wall_height)
    {
        return None;
    }
    Some(TchMountRoof {
        position,
        angle,
        axial_length,
        span,
        step,
        edge_distance,
        stored_length,
        height,
        wall_height,
    })
}

fn index_number(entries: &[IndexEntry], i: usize) -> Option<f64> {
    match entries.get(i) {
        Some(IndexEntry::Number(v)) if v.is_finite() => Some(*v),
        _ => None,
    }
}

fn index_text(entries: &[IndexEntry], i: usize) -> Option<String> {
    match entries.get(i) {
        Some(IndexEntry::Text(t)) => Some(t.clone()),
        _ => None,
    }
}

pub fn read_tch_drawing_index(payload: &[u8], stream_offset: i64) -> Option<TchDrawingIndex> {
    read_tch_drawing_index_mode(payload, stream_offset, None)
}

fn read_tch_drawing_index_mode(
    payload: &[u8],
    stream_offset: i64,
    key_0c13: Option<(u32, u8)>,
) -> Option<TchDrawingIndex> {
    let bits = payload.len() as i64 * 8;
    let offset = stream_offset - DRAWINGINDEX_CENTER_BITS;
    if stream_offset < 0 || offset <= 0 || stream_offset >= bits {
        return None;
    }
    let center = read_inline_raw_position(payload, offset)?;
    let mut head = TchBitReader::new(payload, stream_offset);
    if !skip_string(&mut head) {
        return None;
    }
    let (scale, rotation) = if let Some(key) = key_0c13 {
        (
            read_streamed_double_0c13(&mut head, key)?,
            read_streamed_double_0c13(&mut head, key)?,
        )
    } else {
        (
            read_streamed_double(&mut head, OBJECT_XOR)?,
            read_streamed_double(&mut head, OBJECT_XOR)?,
        )
    };
    if !finite_pos(scale) || !rotation.is_finite() {
        return None;
    }
    let mut r = skip_property_block(payload, stream_offset, 0)?;
    let mut entries = Vec::with_capacity(DRAWINGINDEX_ENTRIES);
    for idx in 0..DRAWINGINDEX_ENTRIES {
        let entry = r.read_utf16_string_strict()?;
        if let Some(key) = key_0c13 {
            if is_ciphertext_0c13_keyed(&entry, key.0) {
                let value = decode_cipher_0c13_keyed(&entry, key.0, key.1)
                    .and_then(|t| t.trim().parse::<f64>().ok())?;
                entries.push(IndexEntry::Number(value));
            } else if matches!(idx, 5 | 10 | 11) {
                let value = parse_0c13_number_keyed(&entry, key)?;
                entries.push(IndexEntry::Number(value));
            } else {
                entries.push(IndexEntry::Text(entry));
            }
        } else if is_ciphertext(&entry) {
            let value = decode_cipher(&entry, OBJECT_XOR)
                .and_then(|t| t.trim().parse::<f64>().ok())?;
            entries.push(IndexEntry::Number(value));
        } else {
            entries.push(IndexEntry::Text(entry));
        }
    }
    let radius = index_number(&entries, 5)? * scale;
    let x_distance = index_number(&entries, 11)? * scale;
    let text_height = index_number(&entries, 10)? * scale;
    if !finite_pos(radius) || !x_distance.is_finite() || !finite_nonneg(text_height) {
        return None;
    }
    let across = [
        center[0] + x_distance * rotation.cos(),
        center[1] + x_distance * rotation.sin(),
    ];
    let dir2 = rotation + std::f64::consts::FRAC_PI_2;
    let scale_text_point = [
        across[0] - radius * dir2.cos(),
        across[1] - radius * dir2.sin(),
    ];
    Some(TchDrawingIndex {
        center,
        scale,
        rotation,
        radius,
        index_label: index_text(&entries, 7),
        drawing_label: index_text(&entries, 8),
        scale_text: index_text(&entries, 9),
        scale_text_point,
        text_height,
    })
}

/// Recover the bit offset immediately following DWG common entity data using
/// `acadrust`'s own record reader. Returns `None` if record framing fails or
/// the resulting offset falls outside the record bounds.
pub fn common_payload_start(
    raw: &[u8],
    handle_bits: i64,
    version: acadrust::types::DxfVersion,
) -> Option<i64> {
    use acadrust::io::dwg::dwg_stream_readers::object_reader::DwgObjectReader;
    let objects = DwgObjectReader::new(Vec::new(), version, Default::default()).ok()?;
    let (type_code, mut reader) = objects.read_raw_record(raw, handle_bits).ok()?;
    let _common = objects.read_common_entity_data(&mut reader, type_code);
    let pos = reader.main().position_in_bits();
    let total_bits = raw.len() as i64 * 8;
    (pos > 0 && pos < total_bits).then_some(pos)
}

fn empty_decoded(
    dxf_name: &str,
    kind: TarchEntityKind,
    decoded_from: &'static str,
) -> TarchDecodedEntity {
    TarchDecodedEntity {
        handle: String::new(),
        dxf_class: dxf_name.to_string(),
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
        properties: BTreeMap::new(),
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

/// Compute the closed 4-corner roof outline polygon following MIT ACadSharp PR #1310
/// (`TchMountRoof.ToStandardEntities`). Returns `None` if derived dimensions are non-finite.
pub fn mount_roof_outline(roof: &TchMountRoof) -> Option<Vec<[f64; 2]>> {
    const TOL: f64 = 1e-6;
    let slope_len = if roof.height - roof.wall_height >= TOL {
        let step_tan = roof.step.tan();
        if step_tan.is_finite() && step_tan.abs() > TOL {
            let pitch = (2.0 * roof.height / roof.span).atan();
            roof.edge_distance * pitch.tan() / step_tan
        } else {
            roof.stored_length
        }
    } else {
        roof.stored_length
    };
    let along = roof.axial_length + 2.0 * slope_len;
    let across = roof.span + 2.0 * roof.edge_distance;
    if !(slope_len.is_finite() && finite_pos(along) && finite_pos(across)) {
        return None;
    }
    let polar = |p: [f64; 2], ang: f64, dist: f64| [p[0] + dist * ang.cos(), p[1] + dist * ang.sin()];
    let p0 = polar(
        polar([roof.position[0], roof.position[1]], roof.angle + std::f64::consts::PI, slope_len),
        roof.angle - std::f64::consts::FRAC_PI_2,
        roof.edge_distance,
    );
    let p1 = polar(p0, roof.angle, along);
    let p2 = polar(p1, roof.angle + std::f64::consts::FRAC_PI_2, across);
    let p3 = polar(p2, roof.angle + std::f64::consts::PI, along);
    let pts = vec![p0, p1, p2, p3];
    pts.iter().flatten().all(|v| v.is_finite()).then_some(pts)
}

/// Outer closed bounding rectangle for a decoded T20 stair (`TchStairOutline`),
/// bounded to prevent pathological tread counts from overflowing geometry.
pub fn stair_outer_outline(st: &TchStairGeometry) -> Option<Vec<[f64; 2]>> {
    if st.tread_line_count < 1 || st.tread_line_count > 512 {
        return None;
    }
    let run = st.first_step_offset + (st.tread_line_count - 1) as f64 * st.tread_depth;
    if !(finite_pos(st.width) && finite_pos(run)) {
        return None;
    }
    let [x, y, _] = st.position;
    let pts = vec![[x, y], [x + st.width, y], [x + st.width, y - run], [x, y - run]];
    pts.iter().flatten().all(|v| v.is_finite()).then_some(pts)
}

/// Outer U-frame, flight tread lines, and well rectangles for a decoded T20 stair
/// following MIT `ACadSharp#1310` `TchStairOutline.Lines`, using only stored fields
/// (omitting the unstored `100.0` mm handrail band). Bounded to `1..=512` treads.
pub fn stair_detail_polylines(
    st: &TchStairGeometry,
) -> Vec<crate::protocol::CustomPolyline> {
    use crate::protocol::CustomPolyline;
    if st.tread_line_count < 1 || st.tread_line_count > 512 {
        return Vec::new();
    }
    let flight = st.handrail_offset - st.handrail_band;
    let run = st.first_step_offset + (st.tread_line_count - 1) as f64 * st.tread_depth;
    if !(finite_pos(st.width)
        && finite_pos(st.tread_depth)
        && finite_nonneg(st.first_step_offset)
        && finite_nonneg(st.handrail_band)
        && finite_nonneg(st.handrail_offset)
        && finite_pos(flight)
        && flight < st.width
        && finite_pos(run))
    {
        return Vec::new();
    }
    let [x, y, _] = st.position;
    let well_top = st.first_step_offset - st.handrail_band;
    let well_bottom = run + st.handrail_band;
    let half = st.width * 0.5;
    let mut flights = Vec::with_capacity(3);
    let mut wells = Vec::with_capacity(2);
    if (half - 2.0 * flight) > 1e-9 {
        flights.push([0.0, flight]);
        flights.push([half - flight, half + flight]);
        flights.push([st.width - flight, st.width]);
        wells.push([flight, half - flight]);
        wells.push([half + flight, st.width - flight]);
    } else if (st.width - flight) > flight + 1e-9 {
        flights.push([0.0, flight]);
        flights.push([st.width - flight, st.width]);
        wells.push([flight, st.width - flight]);
    } else {
        flights.push([0.0, st.width]);
    }
    let mut out = Vec::with_capacity(1 + flights.len() * st.tread_line_count as usize + wells.len());
    let u_frame = vec![[x, y - run], [x, y], [x + st.width, y], [x + st.width, y - run]];
    if u_frame.iter().flatten().all(|v| v.is_finite()) {
        out.push(CustomPolyline { points: u_frame, closed: false });
    }
    for [fx0, fx1] in flights {
        for tread in 0..st.tread_line_count {
            let ty = y - st.first_step_offset - (tread as f64) * st.tread_depth;
            let seg = vec![[x + fx0, ty], [x + fx1, ty]];
            if seg.iter().flatten().all(|v| v.is_finite()) {
                out.push(CustomPolyline { points: seg, closed: false });
            }
        }
    }
    for [wx0, wx1] in wells {
        let rect = vec![
            [x + wx0, y - well_top],
            [x + wx1, y - well_top],
            [x + wx1, y - well_bottom],
            [x + wx0, y - well_bottom],
        ];
        if rect.iter().flatten().all(|v| v.is_finite()) {
            out.push(CustomPolyline { points: rect, closed: true });
        }
    }
    out
}

/// Decode a supported T20 trailing-stream entity using a verified `payload_start`.
pub fn decode_entity(
    dxf_name: &str,
    raw: &[u8],
    payload_start: Option<i64>,
) -> Option<TarchDecodedEntity> {
    let bits = raw.len() as i64 * 8;
    let stream = find_string_stream(raw, bits);
    decode_entity_with_stream(dxf_name, raw, payload_start, stream)
}

fn find_0c13_block_prop_value(raw: &[u8], stream: (i64, i64), key_name: &str) -> Option<String> {
    let mut r = TchBitReader::new(raw, stream.0);
    let mut in_block = false;
    for _ in 0..MAX_PROPERTY_ENTRIES {
        if r.position >= stream.1 {
            return None;
        }
        let tok = r.read_utf16_string_strict()?;
        if tok == "TDBXDATAMAP_BLOCK_BEGIN_" {
            in_block = true;
            continue;
        }
        if tok == BLOCK_END_MARKER {
            return None;
        }
        if in_block && tok == key_name && r.position < stream.1 {
            return r.read_utf16_string_strict();
        }
    }
    None
}

fn decode_0c13_hvacdim(
    dxf_name: &str,
    raw: &[u8],
    stream: (i64, i64),
    ps: i64,
    key: (u32, u8),
) -> Option<TarchDecodedEntity> {
    use crate::protocol::{upright_rotation_rad, CustomTextSpan};
    let stream_start = stream.0;
    if TchBitReader::new(raw, ps).read_bits(34)? != T20_0C13_HVACDIM_HDR34 {
        return None;
    }
    let mut pts = Vec::with_capacity(2);
    let mut after_p1 = 0i64;
    let mut pos = ps.checked_add(34)?;
    let limit = stream_start.checked_sub(40)?;
    while pos <= limit && pts.len() < 2 {
        if TchBitReader::new(raw, pos).read_bits(34) == Some(T20_0C13_HVACDIM_PT34_MARKER) {
            let mut r = TchBitReader::new(raw, pos + 34);
            if let (Some((x, _)), Some((y, _)), Some((z, _))) = (
                r.read_bit_double_strict(),
                r.read_bit_double_strict(),
                r.read_bit_double_strict(),
            ) {
                if r.position <= stream_start && finite_pt([x, y, z]) {
                    pts.push([x, y]);
                    after_p1 = r.position;
                    pos = r.position;
                    continue;
                }
            }
        }
        pos += 1;
    }
    if pts.len() < 2 {
        return None;
    }
    let mut r = TchBitReader::new(raw, after_p1);
    if r.read_bits(10)? != T20_0C13_HVACDIM_REAL_TAG10 {
        return None;
    }
    let (ht_paper, _) = r.read_bit_double_strict()?;
    if r.read_bits(10)? != T20_0C13_HVACDIM_REAL_TAG10 {
        return None;
    }
    let (rot_rad, _) = r.read_bit_double_strict()?;
    if r.position > stream_start || !finite_pos(ht_paper) || !rot_rad.is_finite() {
        return None;
    }
    let mut sr = TchBitReader::new(raw, stream_start);
    let _guid = (sr.position < stream.1).then(|| sr.read_utf16_string_strict())??;
    let scale_raw = (sr.position < stream.1).then(|| sr.read_utf16_string_strict())??;
    let scale = parse_0c13_number_keyed(&scale_raw, key).filter(|v| finite_pos(*v))?;
    let height = ht_paper * scale;
    if !finite_pos(height) {
        return None;
    }
    let props = read_stream_properties(raw, stream_start);
    let label_raw = find_0c13_block_prop_value(raw, stream, "S1")
        .or_else(|| props.get("S1").and_then(|v| v.clone()))
        .unwrap_or_default();
    let clean = normalize_tarch_label_text(label_raw.trim_end_matches('|')).trim().to_string();
    let [p0, p1] = [pts[0], pts[1]];
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Dimension, "tch_0c13_hvacdim");
    dec.start = Some(p0);
    dec.end = Some(p1);
    dec.center = Some(p0);
    dec.rotation_deg = Some(rot_rad.to_degrees());
    dec.height = Some(height);
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("stream_object_scale".to_string());
    dec.properties = props;
    if !clean.is_empty() {
        dec.text_items.push(clean.clone());
        dec.extra_texts.push(CustomTextSpan {
            text: clean,
            anchor: p0,
            height,
            rotation_rad: upright_rotation_rad(rot_rad),
            align_x: 0.5,
            align_y: 0.5,
            wrap_width: None,
            box_height: None,
            line_step: None,
            width_factor: None,
        });
    }
    Some(dec)
}

fn decode_0c13_rupture(
    dxf_name: &str,
    raw: &[u8],
    stream_start: i64,
    ps: i64,
) -> Option<TarchDecodedEntity> {
    let mut r = TchBitReader::new(raw, ps);
    if r.read_bits(34)? != T20_0C13_RUPTURE_HDR34 {
        return None;
    }
    let y0 = r.read_raw_double()?;
    let x0 = r.read_raw_double()?;
    let y1 = r.read_raw_double()?;
    let x1 = r.read_raw_double()?;
    if r.position != stream_start
        || ![x0, y0, x1, y1].into_iter().all(is_valid_coord)
    {
        return None;
    }
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Other, "tch_0c13_rupture");
    dec.start = Some([x0, y0]);
    dec.end = Some([x1, y1]);
    dec.center = Some([0.5 * (x0 + x1), 0.5 * (y0 + y1)]);
    dec.points = vec![[x0, y0], [x1, y1]];
    dec.properties = read_stream_properties(raw, stream_start);
    Some(dec)
}

fn decode_0c13_hvacduct(
    dxf_name: &str,
    raw: &[u8],
    stream_start: i64,
    ps: i64,
) -> Option<TarchDecodedEntity> {
    let mut pos = ps.checked_add(18)?;
    let limit = stream_start.checked_sub(46)?;
    while pos <= limit {
        if TchBitReader::new(raw, pos).read_bits(16) == Some(0x0413) {
            let mut r = TchBitReader::new(raw, pos + 16);
            let mut pts = [[0.0; 3]; 3];
            let mut ok = true;
            for pt in &mut pts {
                let (Some((y, _)), Some((z, _)), Some((x, _))) = (
                    r.read_bit_double_strict(),
                    r.read_bit_double_strict(),
                    r.read_bit_double_strict(),
                ) else {
                    ok = false;
                    break;
                };
                if !finite_pt([x, y, z]) {
                    ok = false;
                    break;
                }
                *pt = [x, y, z];
            }
            if ok && r.position + 30 == stream_start && r.read_bits(30) == Some(T20_0C13_HVACDUCT_TAIL30) {
                let [p0, p1, dir] = pts;
                let mut dec = empty_decoded(dxf_name, TarchEntityKind::Pipe, "tch_0c13_hvacduct");
                dec.start = Some([p0[0], p0[1]]);
                dec.end = Some([p1[0], p1[1]]);
                dec.center = Some([0.5 * (p0[0] + p1[0]), 0.5 * (p0[1] + p1[1])]);
                dec.properties = read_stream_properties(raw, stream_start);
                dec.properties.insert("p0_z".to_string(), Some(format!("{:.3}", p0[2])));
                dec.properties.insert("p1_z".to_string(), Some(format!("{:.3}", p1[2])));
                dec.properties.insert(
                    "dir".to_string(),
                    Some(format!("{:.4},{:.4},{:.4}", dir[0], dir[1], dir[2])),
                );
                return Some(dec);
            }
        }
        pos += 1;
    }
    None
}

struct Tch0c13Dim2Run {
    direction: f64,
    dimline_offset: f64,
    object_scale: f64,
    segments: Vec<f64>,
}

fn read_0c13_dim2_int(r: &mut TchBitReader<'_>, end: i64, key: (u32, u8)) -> Option<i64> {
    if r.position >= end {
        return None;
    }
    let raw = r.read_utf16_string_strict()?;
    let v = parse_0c13_number_keyed(&raw, key)?;
    let rounded = v.round();
    if !v.is_finite()
        || (v - rounded).abs() > 1e-6
        || rounded < i64::MIN as f64
        || rounded > i64::MAX as f64
    {
        return None;
    }
    Some(rounded as i64)
}

fn read_0c13_dim2_num(r: &mut TchBitReader<'_>, end: i64, key: (u32, u8)) -> Option<f64> {
    if r.position >= end {
        return None;
    }
    let raw = r.read_utf16_string_strict()?;
    parse_0c13_number_keyed(&raw, key)
}

fn read_0c13_dim2_stream(
    raw: &[u8],
    stream: (i64, i64),
    key: (u32, u8),
) -> Option<Tch0c13Dim2Run> {
    let mut r = TchBitReader::new(raw, stream.0);
    let end = stream.1;
    let _guid = (r.position < end).then(|| r.read_utf16_string_strict())??;
    let object_scale = read_0c13_dim2_num(&mut r, end, key).filter(|v| finite_pos(*v))?;
    let _ = (r.position < end).then(|| r.read_utf16_string_strict())??;
    let _ = (r.position < end).then(|| r.read_utf16_string_strict())??;
    let mut found_end = false;
    for _ in 0..MAX_PROPERTY_ENTRIES {
        if r.position >= end {
            return None;
        }
        if r.read_utf16_string_strict()? == BLOCK_END_MARKER {
            found_end = true;
            break;
        }
    }
    if !found_end || r.position >= end || !r.read_utf16_string_strict()?.starts_with('{') {
        return None;
    }
    if read_0c13_dim2_int(&mut r, end, key)? != 0 {
        return None;
    }
    let direction = read_0c13_dim2_num(&mut r, end, key).filter(|v| v.is_finite())?;
    let off_paper = read_0c13_dim2_num(&mut r, end, key).filter(|v| v.is_finite())?;
    let dimline_offset = off_paper * object_scale;
    if !dimline_offset.is_finite() {
        return None;
    }
    let n_seg = read_0c13_dim2_int(&mut r, end, key)?;
    if !(1..=DIM2_MAX_STREAM_SEGMENTS).contains(&n_seg) {
        return None;
    }
    let mut segments = Vec::with_capacity(n_seg as usize);
    for _ in 0..n_seg {
        let seg = read_0c13_dim2_num(&mut r, end, key).filter(|v| finite_pos(*v))?;
        segments.push(seg);
    }
    Some(Tch0c13Dim2Run {
        direction,
        dimline_offset,
        object_scale,
        segments,
    })
}

fn decode_0c13_dimension2(
    dxf_name: &str,
    raw: &[u8],
    stream: (i64, i64),
    ps: i64,
    key: (u32, u8),
) -> Option<TarchDecodedEntity> {
    let stream_start = stream.0;
    let mut pos = ps.checked_add(18)?;
    let limit = stream_start.checked_sub(16)?;
    while pos <= limit {
        if TchBitReader::new(raw, pos).read_bits(16) == Some(0x0213) {
            let mut r = TchBitReader::new(raw, pos + 16);
            if let (Some((y, _)), Some((z, _)), Some((x, _))) = (
                r.read_bit_double_strict(),
                r.read_bit_double_strict(),
                r.read_bit_double_strict(),
            ) {
                let rem = stream_start - r.position;
                if finite_pt([x, y, z]) && rem >= 0 && rem % 128 == 0 {
                    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Dimension, "tch_0c13_dimension2");
                    dec.center = Some([x, y]);
                    dec.start = Some([x, y]);
                    if let Some(run) = read_0c13_dim2_stream(raw, stream, key) {
                        dec.direction_rad = Some(run.direction);
                        dec.dimline_offset = Some(run.dimline_offset);
                        dec.object_scale = Some(run.object_scale);
                        dec.object_scale_source = Some("stream_object_scale".to_string());
                        dec.height = Some(DIM2_LABEL_PAPER_HEIGHT_MM * run.object_scale)
                            .filter(|h| finite_pos(*h));
                        dec.measurements = run.segments;
                    }
                    dec.properties = read_stream_properties(raw, stream_start);
                    return Some(dec);
                }
            }
        }
        pos += 1;
    }
    None
}

fn read_bd3_yxz_checked(r: &mut TchBitReader<'_>) -> Option<[f64; 3]> {
    let (y, _) = r.read_bit_double_strict()?;
    let (z, _) = r.read_bit_double_strict()?;
    let (x, _) = r.read_bit_double_strict()?;
    finite_pt([x, y, z]).then_some([x, y, z])
}

fn read_0c13_ml_num(r: &mut TchBitReader<'_>, end: i64, key: (u32, u8)) -> Option<f64> {
    if r.position >= end {
        return None;
    }
    let raw = r.read_utf16_string_strict()?;
    parse_0c13_number_keyed(&raw, key)
}

fn read_0c13_ml_str<'a>(r: &mut TchBitReader<'a>, end: i64) -> Option<String> {
    (r.position < end).then(|| r.read_utf16_string_strict())?
}

fn apply_0c13_multileader_stream(
    dec: &mut TarchDecodedEntity,
    raw: &[u8],
    stream: (i64, i64),
    key: (u32, u8),
) {
    use crate::protocol::{CustomPolyline, CustomTextSpan};
    let Some(p0) = dec.points.first().copied().filter(|p| p[0].is_finite() && p[1].is_finite()) else {
        return;
    };
    let mut r = TchBitReader::new(raw, stream.0);
    let end = stream.1;
    let Some(_guid) = read_0c13_ml_str(&mut r, end) else {
        return;
    };
    let Some(scale) = read_0c13_ml_num(&mut r, end, key).filter(|v| finite_pos(*v)) else {
        return;
    };
    if read_0c13_ml_str(&mut r, end).is_none() || read_0c13_ml_str(&mut r, end).is_none() {
        return;
    }
    let mut found_end = false;
    for _ in 0..MAX_PROPERTY_ENTRIES {
        let Some(tok) = read_0c13_ml_str(&mut r, end) else {
            return;
        };
        if tok == BLOCK_END_MARKER {
            found_end = true;
            break;
        }
    }
    if !found_end || !read_0c13_ml_str(&mut r, end).is_some_and(|s| s.starts_with('{')) {
        return;
    }
    let (Some(_p1), Some(ht_paper), Some(_p3), Some(_p4), Some(_p5), Some(landing_paper), Some(f7)) = (
        read_0c13_ml_num(&mut r, end, key),
        read_0c13_ml_num(&mut r, end, key),
        read_0c13_ml_num(&mut r, end, key),
        read_0c13_ml_num(&mut r, end, key),
        read_0c13_ml_num(&mut r, end, key),
        read_0c13_ml_num(&mut r, end, key),
        read_0c13_ml_num(&mut r, end, key),
    ) else {
        return;
    };
    if !finite_pos(ht_paper) || !landing_paper.is_finite() || f7.abs() > 1e-6 {
        return;
    }
    let (Some(top_raw), Some(bot_raw)) =
        (read_0c13_ml_str(&mut r, end), read_0c13_ml_str(&mut r, end))
    else {
        return;
    };
    let height = ht_paper * scale;
    let landing_len = landing_paper * scale;
    if !finite_pos(height) || !landing_len.is_finite() {
        return;
    }
    let top_clean = normalize_tarch_label_text(&top_raw).trim().to_string();
    let bot_clean = normalize_tarch_label_text(&bot_raw).trim().to_string();
    if top_clean.is_empty() && bot_clean.is_empty() && landing_len == 0.0 {
        return;
    }
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("stream_object_scale".to_string());
    dec.height = Some(height);
    if dec.points.len() >= 2 {
        dec.detail_polylines.push(CustomPolyline {
            points: dec.points.clone(),
            closed: false,
        });
    }
    if landing_len != 0.0 {
        dec.detail_polylines.push(CustomPolyline {
            points: vec![p0, [p0[0] + landing_len, p0[1]]],
            closed: false,
        });
    }
    let mid_x = p0[0] + 0.5 * landing_len;
    let gap = 0.2 * height;
    if !top_clean.is_empty() {
        dec.text_items.push(top_clean.clone());
        dec.extra_texts.push(CustomTextSpan {
            text: top_clean,
            anchor: [mid_x, p0[1] + gap],
            height,
            rotation_rad: 0.0,
            align_x: 0.5,
            align_y: 0.0,
            wrap_width: None,
            box_height: None,
            line_step: None,
            width_factor: None,
        });
    }
    if !bot_clean.is_empty() {
        dec.text_items.push(bot_clean.clone());
        dec.extra_texts.push(CustomTextSpan {
            text: bot_clean,
            anchor: [mid_x, p0[1] - gap],
            height,
            rotation_rad: 0.0,
            align_x: 0.5,
            align_y: 1.0,
            wrap_width: None,
            box_height: None,
            line_step: None,
            width_factor: None,
        });
    }
}

fn decode_0c13_multileader(
    dxf_name: &str,
    raw: &[u8],
    stream: (i64, i64),
    ps: i64,
    key: (u32, u8),
) -> Option<TarchDecodedEntity> {
    let stream_start = stream.0;
    let mut pos = ps.checked_add(18)?;
    let limit = stream_start.checked_sub(156)?;
    while pos <= limit {
        if TchBitReader::new(raw, pos).read_bits(16) == Some(0x0713) {
            let span = stream_start - (pos + 16);
            if span >= 140 && (span - 12) % 128 == 0 {
                let k_all = ((span - 12) / 128) as usize;
                if (1..=MAX_ELEMENT_COUNT as usize).contains(&k_all) {
                    let mut r = TchBitReader::new(raw, pos + 16);
                    let mut pts = Vec::with_capacity(k_all);
                    let mut valid_len = 0usize;
                    for _ in 0..k_all {
                        let (Some(y), Some(x)) = (r.read_raw_double(), r.read_raw_double()) else {
                            break;
                        };
                        if !is_valid_coord(x) || !is_valid_coord(y) {
                            break;
                        }
                        pts.push([x, y]);
                        valid_len += 1;
                    }
                    // Trailing 12 bits are always the end of two `BD3(y, z, x)` anchors.
                    // Only `0xaaa` (`6 x 0b10`) means both anchors are exact `(0, 0, 0)`; otherwise
                    // the raw bytes of non-zero `BD3` anchors can accidentally decode as tiny
                    // normal IEEE-754 doubles (causing spikes to `(0, 0)`), so never accept the
                    // pure `RD2` form without `0xaaa`.
                    let tail12 = TchBitReader::new(raw, stream_start - 12).read_bits(12);
                    if tail12 == Some(T20_0C13_MLEADER_ZERO_BD3_TAIL12)
                        && valid_len == k_all
                        && r.position + 12 == stream_start
                    {
                        let mut dec = empty_decoded(dxf_name, TarchEntityKind::Text, "tch_0c13_multileader");
                        dec.start = pts.first().copied();
                        dec.end = pts.last().copied();
                        dec.center = pts.last().copied();
                        dec.points = pts;
                        dec.properties = read_stream_properties(raw, stream_start);
                        apply_0c13_multileader_stream(&mut dec, raw, stream, key);
                        return Some(dec);
                    }
                    // Walk from the largest `k` downward so real leading vertices are never
                    // mis-consumed as bogus `BD3` anchors with accidental non-zero `z`.
                    for k in (1..=valid_len.min(k_all.saturating_sub(1))).rev() {
                        let mut r2 = TchBitReader::new(raw, pos + 16 + (k as i64) * 128);
                        if let (Some(a), Some(b)) =
                            (read_bd3_yxz_checked(&mut r2), read_bd3_yxz_checked(&mut r2))
                        {
                            if r2.position == stream_start {
                                pts.truncate(k);
                                let mut dec = empty_decoded(dxf_name, TarchEntityKind::Text, "tch_0c13_multileader_bd3");
                                dec.start = pts.first().copied();
                                dec.end = pts.last().copied();
                                dec.center = pts.last().copied();
                                dec.points = pts;
                                dec.properties = read_stream_properties(raw, stream_start);
                                dec.properties.insert("anchor_a".to_string(), Some(format!("{:.3},{:.3},{:.3}", a[0], a[1], a[2])));
                                dec.properties.insert("anchor_b".to_string(), Some(format!("{:.3},{:.3},{:.3}", b[0], b[1], b[2])));
                                apply_0c13_multileader_stream(&mut dec, raw, stream, key);
                                return Some(dec);
                            }
                        }
                    }
                }
            }
        }
        pos += 1;
    }
    None
}

struct SheetStreamReader<'a> {
    raw: &'a [u8],
    reader: TchBitReader<'a>,
    end: i64,
    outer_key: (u32, u8),
    inner_key: (u32, u8),
}

impl<'a> SheetStreamReader<'a> {
    fn new(raw: &'a [u8], stream: (i64, i64), key: (u32, u8)) -> Self {
        Self {
            raw,
            reader: TchBitReader::new(raw, stream.0),
            end: stream.1,
            outer_key: key,
            inner_key: key,
        }
    }

    fn read_raw(&mut self) -> Option<String> {
        if self.reader.position >= self.end {
            return None;
        }
        self.reader.read_utf16_string_strict()
    }

    fn read_num_with(&mut self, key: (u32, u8)) -> Option<f64> {
        let raw = self.read_raw()?;
        parse_0c13_number_keyed(&raw, key)
    }

    fn read_int_with(&mut self, key: (u32, u8)) -> Option<i64> {
        let v = self.read_num_with(key)?;
        let r = v.round();
        if !v.is_finite() || (v - r).abs() > 1e-6 || r < i64::MIN as f64 || r > i64::MAX as f64 {
            return None;
        }
        Some(r as i64)
    }

    fn read_num(&mut self) -> Option<f64> {
        self.read_num_with(self.inner_key)
    }

    fn read_int(&mut self) -> Option<i64> {
        self.read_int_with(self.inner_key)
    }

    fn read_outer_num(&mut self) -> Option<f64> {
        self.read_num_with(self.outer_key)
    }

    fn read_outer_int(&mut self) -> Option<i64> {
        self.read_int_with(self.outer_key)
    }

    /// Some re-keyed `0x0c13` `TCH_SHEET` entities keep their outer frame fields
    /// under `outer_key` while serializing the embedded table/style sub-object
    /// under the default `T20_0C13_GUID` key. Probe only those two exact keys.
    fn resolve_inner_key(&mut self) -> Option<()> {
        let saved = self.reader.position;
        let peek = self.read_raw()?;
        self.reader.position = saved;
        if parse_0c13_number_keyed(&peek, self.outer_key).is_some() {
            self.inner_key = self.outer_key;
            return Some(());
        }
        let default_key = lookup_0c13_key(T20_0C13_GUID)?;
        if self.outer_key != default_key && parse_0c13_number_keyed(&peek, default_key).is_some() {
            self.inner_key = default_key;
            return Some(());
        }
        None
    }

    /// Unified `T20` `0x0c13` `TCH_SHEET` style serializer (`m0`, `mt`, column,
    /// and cell styles): 7-bit mask (`0x01`/`0x02`/`0x08`/`0x10` int, `0x04` flag
    /// with 0 payload fields, `0x20` width factor, `0x40` text height), always
    /// followed by one trailing integer (`z` / `fb` / `c2`).
    fn read_style_obj(&mut self) -> Option<(i64, Option<f64>, i64)> {
        let mask = self.read_int()?;
        if !(0..=0x7f).contains(&mask) {
            return None;
        }
        if (mask & 0x01) != 0 {
            let _ = self.read_int()?;
        }
        if (mask & 0x02) != 0 {
            let _ = self.read_int()?;
        }
        if (mask & 0x08) != 0 {
            let _ = self.read_int()?;
        }
        if (mask & 0x10) != 0 {
            let _ = self.read_int()?;
        }
        if (mask & 0x20) != 0 {
            let _ = self.read_num()?;
        }
        let ht = if (mask & 0x40) != 0 {
            Some(self.read_num()?).filter(|v| finite_pos(*v))
        } else {
            None
        };
        let tail = self.read_int()?;
        Some((mask, ht, tail))
    }

    fn read_cell(&mut self) -> Option<(Option<String>, Option<f64>)> {
        if self.read_int()? != 0 {
            return None;
        }
        let (_mask, cell_ht, _c2) = self.read_style_obj()?;
        let raw = self.read_raw()?;
        let clean = normalize_tarch_label_text(&raw).trim().to_string();
        Some(((!clean.is_empty()).then_some(clean), cell_ht))
    }

    fn remaining_count(&self) -> Option<usize> {
        let mut r = TchBitReader::new(self.raw, self.reader.position);
        let mut count = 0usize;
        while r.position < self.end {
            let _ = r.read_utf16_string_strict()?;
            count += 1;
            if count > 16 {
                return None;
            }
        }
        (r.position == self.end).then_some(count)
    }
}

fn read_0c13_sheet_dims(sr: &mut SheetStreamReader<'_>) -> Option<(Vec<f64>, Vec<f64>)> {
    let n_cols = usize::try_from(sr.read_outer_int()?).ok()?;
    if !(1..=MAX_SHEET_DIM).contains(&n_cols) {
        return None;
    }
    let mut col_widths = Vec::with_capacity(n_cols);
    for _ in 0..n_cols {
        let _ = sr.read_style_obj()?;
        let (_x2, _x1) = (sr.read_int()?, sr.read_int()?);
        let cw = sr.read_num()?;
        if !finite_nonneg(cw) {
            return None;
        }
        col_widths.push(cw);
    }
    let n_rows = usize::try_from(sr.read_outer_int()?).ok()?;
    if !(1..=MAX_SHEET_DIM).contains(&n_rows) || n_rows.saturating_mul(n_cols) > MAX_SHEET_CELLS {
        return None;
    }
    let mut row_heights = Vec::with_capacity(n_rows);
    for ri in 0..n_rows {
        if ri > 0 {
            let _rz = sr.read_int()?;
        }
        if sr.read_int()? == 1 {
            let _ = (sr.read_int()?, sr.read_num()?);
        }
        let _rf = sr.read_int()?;
        let rh = sr.read_num()?;
        if !finite_pos(rh) {
            return None;
        }
        row_heights.push(rh);
    }
    let _rz_last = sr.read_int()?;
    Some((col_widths, row_heights))
}

fn read_0c13_sheet_body(
    sr: &mut SheetStreamReader<'_>,
    n_rows: usize,
    n_cols: usize,
) -> Option<(Vec<[usize; 4]>, Vec<Option<String>>, Vec<Option<f64>>, Vec<Option<String>>, Vec<(usize, usize, Option<f64>)>)> {
    let n_merged = usize::try_from(sr.read_outer_int()?).ok()?;
    if n_merged > MAX_SHEET_DIM {
        return None;
    }
    let mut merged = Vec::with_capacity(n_merged);
    let mut merged_texts = Vec::with_capacity(n_merged);
    let mut merged_hts = Vec::with_capacity(n_merged);
    for _ in 0..n_merged {
        let (txt, ht) = sr.read_cell()?;
        let r0 = usize::try_from(sr.read_int()?).ok()?;
        let c0 = usize::try_from(sr.read_int()?).ok()?;
        let r1 = usize::try_from(sr.read_int()?).ok()?;
        let c1 = usize::try_from(sr.read_int()?).ok()?;
        if r0 > r1 || c0 > c1 || r1 >= n_rows || c1 >= n_cols {
            return None;
        }
        merged.push([r0, c0, r1, c1]);
        merged_texts.push(txt);
        merged_hts.push(ht);
    }
    let mut owner = vec![0i64; n_rows * n_cols];
    for (mid, &[r0, c0, r1, c1]) in merged.iter().enumerate() {
        for ri in r0..=r1 {
            for ci in c0..=c1 {
                owner[ri * n_cols + ci] = (mid + 1) as i64;
            }
        }
    }
    let cap = n_rows * n_cols;
    let mut grid_texts = Vec::with_capacity(cap);
    let mut unmerged_cells = Vec::with_capacity(cap);
    for ri in 0..n_rows {
        for ci in 0..n_cols {
            let expected = owner[ri * n_cols + ci];
            if expected != 0 {
                if sr.read_int()? != expected {
                    return None;
                }
            } else {
                let (txt, ht) = sr.read_cell()?;
                grid_texts.push(txt);
                unmerged_cells.push((ri, ci, ht));
            }
        }
    }
    Some((merged, merged_texts, merged_hts, grid_texts, unmerged_cells))
}

fn decode_0c13_sheet_full(
    dxf_name: &str,
    raw: &[u8],
    stream: (i64, i64),
    origin: [f64; 3],
    key: (u32, u8),
) -> Option<TarchDecodedEntity> {
    use crate::domains::tarch_legacy_tail::{
        build_sheet_extra_texts, build_sheet_grid, build_sheet_polylines, SheetLayoutSpec,
        SheetTextSpec,
    };
    let mut sr = SheetStreamReader::new(raw, stream, key);
    let _guid = sr.read_raw()?;
    let scale = sr.read_outer_num()?;
    if !finite_pos(scale) {
        return None;
    }
    let (_ang, _flg) = (sr.read_outer_num()?, sr.read_outer_int()?);
    if sr.read_raw()? != "TDBXDATAMAP_BLOCK_BEGIN_" {
        return None;
    }
    loop {
        if sr.read_raw()? == BLOCK_END_MARKER {
            break;
        }
    }
    if !sr.read_raw()?.starts_with('{') {
        return None;
    }
    let _a0 = sr.read_outer_int()?;
    sr.resolve_inner_key()?;
    let (m0, default_ht_opt, _z0) = sr.read_style_obj()?;
    if m0 != 0x7f {
        return None;
    }
    let default_ht = default_ht_opt.unwrap_or(0.0);
    for _ in 0..3 {
        let _ = (sr.read_int()?, sr.read_int()?, sr.read_num()?);
    }
    let ext = sr.read_int()?;
    if ext == 1 {
        let _ = (sr.read_int()?, sr.read_num()?);
    }
    let mut x4 = sr.read_int()?;
    if x4 == 1 {
        let _ = (sr.read_int()?, sr.read_num()?);
        x4 = sr.read_int()?;
    }
    if x4 != 4 {
        return None;
    }
    let dh = sr.read_num()?;
    if sr.read_int()? != 2 || sr.read_int()? != 0 {
        return None;
    }
    let (mt, title_ht_opt, _zt) = sr.read_style_obj()?;
    if mt != 0x7f {
        return None;
    }
    let title_ht = title_ht_opt.unwrap_or(0.0);
    let raw_title = sr.read_raw()?;
    let title = {
        let clean = normalize_tarch_label_text(&raw_title).trim().to_string();
        (!clean.is_empty()).then_some(clean)
    };
    let f2 = sr.read_int()?;
    if !matches!(f2, 0 | 1) {
        return None;
    }
    let f2 = f2 as u64;
    let (col_widths, row_heights) = read_0c13_sheet_dims(&mut sr)?;
    let (merged, merged_texts, merged_hts, grid_texts, unmerged_cells) =
        read_0c13_sheet_body(&mut sr, row_heights.len(), col_widths.len())?;
    if sr.remaining_count()? != 4 {
        return None;
    }
    let (_dt, t_one, _t_zero, t_end) = (
        sr.read_outer_num()?,
        sr.read_outer_int()?,
        sr.read_outer_num()?,
        sr.read_outer_int()?,
    );
    if t_one != 1 || !matches!(t_end, 0 | 2) {
        return None;
    }
    let grid = build_sheet_grid(&SheetLayoutSpec {
        origin: [origin[0], origin[1]],
        scale,
        f2,
        dh,
        col_widths: &col_widths,
        row_heights: &row_heights,
        merged: &merged,
    })?;
    let detail_polylines = build_sheet_polylines(&grid, f2);
    let extra_texts = build_sheet_extra_texts(
        &grid,
        &SheetTextSpec {
            f2,
            dh,
            scale,
            default_ht: finite_pos(default_ht).then_some(default_ht),
            title_ht: finite_pos(title_ht).then_some(title_ht),
            title: title.as_deref(),
            row_heights: &row_heights,
            merged: &merged,
            merged_texts: &merged_texts,
            merged_hts: &merged_hts,
            grid_texts: &grid_texts,
            unmerged_cells: &unmerged_cells,
        },
    );
    let mut text_items: Vec<String> = merged_texts.into_iter().flatten().collect();
    text_items.extend(grid_texts.into_iter().flatten());
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Other, "tch_0c13_sheet_table");
    dec.center = Some([origin[0], origin[1]]);
    dec.start = Some([origin[0], origin[1]]);
    dec.label = title;
    dec.text_items = text_items;
    dec.detail_polylines = detail_polylines;
    dec.extra_texts = extra_texts;
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("stream_object_scale".to_string());
    dec.properties.insert("rows".to_string(), Some(row_heights.len().to_string()));
    dec.properties.insert("cols".to_string(), Some(col_widths.len().to_string()));
    dec.properties.insert("merged_count".to_string(), Some(merged.len().to_string()));
    dec.properties.insert("origin_corner_semantics".to_string(), Some("top_left".to_string()));
    Some(dec)
}

fn read_0c13_scale_and_post(
    raw: &[u8],
    stream: (i64, i64),
    key: (u32, u8),
) -> Option<(f64, Vec<String>)> {
    let mut r = TchBitReader::new(raw, stream.0);
    if r.position >= stream.1 {
        return None;
    }
    let _guid = r.read_utf16_string_strict()?;
    let scale_raw = r.read_utf16_string_strict()?;
    let scale = parse_0c13_number_keyed(&scale_raw, key).filter(|v| finite_pos(*v))?;
    let mut found_end = false;
    for _ in 0..MAX_PROPERTY_ENTRIES {
        if r.position >= stream.1 {
            return None;
        }
        if r.read_utf16_string_strict()? == BLOCK_END_MARKER {
            found_end = true;
            break;
        }
    }
    if !found_end {
        return None;
    }
    let mut post = Vec::new();
    while r.position < stream.1 && post.len() < MAX_POST_STRINGS {
        post.push(r.read_utf16_string_strict()?);
    }
    (r.position == stream.1).then_some((scale, post))
}

fn parse_0c13_int_keyed(raw_value: &str, key: (u32, u8)) -> Option<i64> {
    let v = parse_0c13_number_keyed(raw_value, key)?;
    let r = v.round();
    if !v.is_finite() || (v - r).abs() > 1e-6 || r < i64::MIN as f64 || r > i64::MAX as f64 {
        return None;
    }
    Some(r as i64)
}

fn circle_polyline_deterministic(center: [f64; 2], radius: f64) -> Option<crate::protocol::CustomPolyline> {
    if !(finite_pt([center[0], center[1], 0.0]) && finite_pos(radius)) {
        return None;
    }
    let segs = cad_kernel::curves::ArcStepPolicy::SceneDeterministic
        .steps(std::f64::consts::TAU, radius);
    let points = (0..segs)
        .map(|i| {
            let a = (i as f64) * std::f64::consts::TAU / (segs as f64);
            [center[0] + radius * a.cos(), center[1] + radius * a.sin()]
        })
        .collect();
    Some(crate::protocol::CustomPolyline { points, closed: true })
}

fn decode_0c13_rect(
    dxf_name: &str,
    raw: &[u8],
    stream: (i64, i64),
    ps: i64,
    key: (u32, u8),
) -> Option<TarchDecodedEntity> {
    let mut r = TchBitReader::new(raw, ps);
    if r.read_bits(34)? != T20_0C13_RECT_HDR34 {
        return None;
    }
    let center3 = read_bd3_yxz_checked(&mut r)?;
    if r.read_bits(6)? != T20_0C13_RECT_TAIL6 || r.position != stream.0 {
        return None;
    }
    let (scale, post) = read_0c13_scale_and_post(raw, stream, key)?;
    if post.len() < 8 {
        return None;
    }
    let rot_rad = parse_0c13_number_keyed(&post[3], key)?;
    let width = parse_0c13_number_keyed(&post[4], key)?;
    let height = parse_0c13_number_keyed(&post[5], key)?;
    if !(rot_rad.is_finite() && finite_pos(width) && finite_pos(height)) {
        return None;
    }
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Other, "tch_0c13_rect");
    dec.center = Some([center3[0], center3[1]]);
    dec.start = Some([center3[0], center3[1]]);
    dec.width = Some(width);
    dec.height = Some(height);
    dec.rotation_deg = Some(rot_rad.to_degrees());
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("stream_object_scale".to_string());
    dec.properties = read_stream_properties(raw, stream.0);
    Some(dec)
}

fn build_arrow_head_polyline(prev: [f64; 2], tip: [f64; 2], text_h: f64) -> Option<crate::protocol::CustomPolyline> {
    let (dx, dy) = (tip[0] - prev[0], tip[1] - prev[1]);
    let len = dx.hypot(dy);
    if !finite_pos(len) || !finite_pos(text_h) {
        return None;
    }
    let (ux, uy) = (dx / len, dy / len);
    let (nx, ny) = (-uy, ux);
    let head_len = (0.8 * text_h).min(len * 0.6);
    let half_w = 0.35 * head_len;
    let base = [tip[0] - ux * head_len, tip[1] - uy * head_len];
    Some(crate::protocol::CustomPolyline {
        points: vec![
            [base[0] + nx * half_w, base[1] + ny * half_w],
            tip,
            [base[0] - nx * half_w, base[1] - ny * half_w],
        ],
        closed: false,
    })
}

fn decode_0c13_arrow(
    dxf_name: &str,
    raw: &[u8],
    stream: (i64, i64),
    ps: i64,
    key: (u32, u8),
) -> Option<TarchDecodedEntity> {
    let mut r = TchBitReader::new(raw, ps);
    let hdr34 = r.read_bits(34)?;
    match hdr34 {
        T20_0C13_ARROW_HDR34 => {}
        T20_0C13_ARROW_ALT_HDR34 => {
            if r.read_bits(12)? != T20_0C13_ARROW_ALT_PFX12 {
                return None;
            }
        }
        _ => return None,
    }
    if r.read_bits(16)? != T20_0C13_ARROW_TAG16 {
        return None;
    }
    for _ in 0..3 {
        let (_, _) = r.read_bit_double_strict()?;
    }
    if r.read_bits(8)? != 0 {
        return None;
    }
    let n_pts = usize::try_from(r.read_bit_short()?).ok()?;
    if !(2..=MAX_ARROW_POINTS).contains(&n_pts) {
        return None;
    }
    let mut pts = Vec::with_capacity(n_pts);
    for _ in 0..n_pts {
        let x = r.read_raw_double()?;
        let y = r.read_raw_double()?;
        let (z, _) = r.read_bit_double_strict()?;
        if !finite_pt([x, y, z]) {
            return None;
        }
        pts.push([x, y]);
    }
    let _closing = read_bd3_yxz_checked(&mut r)?;
    if r.position != stream.0 {
        return None;
    }
    let (scale, post) = read_0c13_scale_and_post(raw, stream, key)?;
    if post.len() < 11 {
        return None;
    }
    let ht_paper = parse_0c13_number_keyed(&post[2], key)?;
    let kind_val = parse_0c13_int_keyed(&post[5], key)?;
    let text_h = ht_paper * scale;
    if !(finite_pos(ht_paper) && finite_pos(text_h)) {
        return None;
    }
    let label = normalize_tarch_label_text(&post[6]).trim().to_string();
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Symbol, "tch_0c13_arrow");
    dec.start = pts.first().copied();
    dec.end = pts.last().copied();
    dec.center = pts.last().copied();
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("stream_object_scale".to_string());
    dec.height = Some(text_h);
    dec.properties = read_stream_properties(raw, stream.0);
    dec.properties.insert("arrow_kind".to_string(), Some(kind_val.to_string()));
    dec.detail_polylines.push(crate::protocol::CustomPolyline {
        points: pts.clone(),
        closed: false,
    });
    if let Some(head) = build_arrow_head_polyline(pts[n_pts - 2], pts[n_pts - 1], text_h) {
        dec.detail_polylines.push(head);
    }
    if !label.is_empty() {
        let (p0, p1) = (pts[0], pts[1]);
        let (dx, dy) = (p1[0] - p0[0], p1[1] - p0[1]);
        let seg_len = dx.hypot(dy);
        if finite_pos(seg_len) {
            let dir = dy.atan2(dx);
            let rot = crate::protocol::upright_rotation_rad(dir);
            let (nx, ny) = (-rot.sin(), rot.cos());
            let mid = [0.5 * (p0[0] + p1[0]), 0.5 * (p0[1] + p1[1])];
            let anchor = [mid[0] + nx * 0.2 * text_h, mid[1] + ny * 0.2 * text_h];
            dec.extra_texts.push(crate::protocol::CustomTextSpan {
                text: label.clone(),
                anchor,
                height: text_h,
                rotation_rad: rot,
                align_x: 0.5,
                align_y: 0.0,
                wrap_width: None,
                box_height: None,
                line_step: None,
                width_factor: None,
            });
        }
        dec.text_items.push(label);
    }
    dec.points = pts;
    Some(dec)
}

struct AxisBubbleRecord {
    label: String,
    spacing: f64,
    trim_0x400: Option<f64>,
}

fn parse_0c13_axis_post(
    post: &[String],
    key: (u32, u8),
) -> Option<(Vec<AxisBubbleRecord>, f64, f64)> {
    if post.len() < 10 {
        return None;
    }
    let n_bubbles = usize::try_from(parse_0c13_int_keyed(&post[3], key)?).ok()?;
    if !(1..=MAX_AXIS_BUBBLES).contains(&n_bubbles) {
        return None;
    }
    let mut idx = 4usize;
    let mut bubbles = Vec::with_capacity(n_bubbles);
    for _ in 0..n_bubbles {
        let flags = parse_0c13_int_keyed(post.get(idx)?, key)?;
        let label = normalize_tarch_label_text(post.get(idx + 1)?).trim().to_string();
        let spacing = parse_0c13_number_keyed(post.get(idx + 2)?, key)?;
        if !spacing.is_finite() {
            return None;
        }
        idx += 3;
        if (flags & 0x80) != 0 {
            let _ = parse_0c13_number_keyed(post.get(idx)?, key)?;
            idx += 1;
        }
        if (flags & 0x100) != 0 {
            let _ = parse_0c13_number_keyed(post.get(idx)?, key)?;
            idx += 1;
        }
        let trim_0x400 = if (flags & 0x400) != 0 {
            let v = parse_0c13_number_keyed(post.get(idx)?, key)?;
            idx += 1;
            v.is_finite().then_some(v)
        } else {
            None
        };
        bubbles.push(AxisBubbleRecord { label, spacing, trim_0x400 });
    }
    let tail = post.get(idx..)?;
    if tail.len() < 6 {
        return None;
    }
    let leader_len = parse_0c13_number_keyed(&tail[1], key)?;
    let ht_paper = parse_0c13_number_keyed(&tail[3], key)?;
    if !(leader_len.is_finite() && finite_pos(ht_paper)) {
        return None;
    }
    Some((bubbles, leader_len, ht_paper))
}

fn push_axis_bubble(
    dec: &mut TarchDecodedEntity,
    center: [f64; 2],
    radius: f64,
    label: &str,
) {
    if let Some(circle) = circle_polyline_deterministic(center, radius) {
        dec.detail_polylines.push(circle);
    }
    if !label.is_empty() {
        dec.extra_texts.push(crate::protocol::CustomTextSpan {
            text: label.to_string(),
            anchor: center,
            height: radius,
            rotation_rad: 0.0,
            align_x: 0.5,
            align_y: 0.5,
            wrap_width: None,
            box_height: None,
            line_step: None,
            width_factor: None,
        });
        dec.text_items.push(label.to_string());
    }
}

fn decode_0c13_axis_label(
    dxf_name: &str,
    raw: &[u8],
    stream: (i64, i64),
    ps: i64,
    key: (u32, u8),
) -> Option<TarchDecodedEntity> {
    let hdr34 = TchBitReader::new(raw, ps).read_bits(34)?;
    let stream_start = stream.0;
    let span = stream_start.checked_sub(ps)?;
    let (scale, post) = read_0c13_scale_and_post(raw, stream, key)?;
    let (bubbles, leader_len, ht_paper) = parse_0c13_axis_post(&post, key)?;
    let radius = ht_paper * scale;
    if !finite_pos(radius) {
        return None;
    }
    // Leave `dec.object_scale = None` and `dec.label = None` so `tarch.rs` does not draw a
    // second bubble circle or label on top of bubble 0 from `detail_polylines`/`extra_texts`.
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Axis, "tch_0c13_axis_label");
    dec.properties = read_stream_properties(raw, stream_start);
    dec.properties.insert("object_scale".to_string(), Some(format!("{scale}")));
    dec.properties.insert("bubble_count".to_string(), Some(bubbles.len().to_string()));
    match hdr34 {
        T20_0C13_AXIS_HDR34 => {
            if !matches!(span, 312 | 320)
                || TchBitReader::new(raw, stream_start - 264).read_bits(8)? != T20_0C13_AXIS_MARKER8
            {
                return None;
            }
            let mut r = TchBitReader::new(raw, stream_start - 256);
            let (y0, x0, y1, x1) = (
                r.read_raw_double()?,
                r.read_raw_double()?,
                r.read_raw_double()?,
                r.read_raw_double()?,
            );
            if ![x0, y0, x1, y1].into_iter().all(is_valid_coord) {
                return None;
            }
            let (dx, dy) = (x1 - x0, y1 - y0);
            let len = dx.hypot(dy);
            if !finite_pos(len) {
                return None;
            }
            let (ux, uy) = (dx / len, dy / len);
            let (nx, ny) = (uy, -ux);
            let first_trim = bubbles[0].trim_0x400.unwrap_or(0.0);
            let raw_lead = leader_len * scale;
            let lead_world = if first_trim > 0.0 && first_trim <= raw_lead {
                raw_lead - first_trim
            } else {
                raw_lead.max(0.0)
            };
            let mut s_cum = 0.0;
            for (idx, bubble) in bubbles.iter().enumerate() {
                let cx = x0 + s_cum * nx - (lead_world + radius) * ux;
                let cy = y0 + s_cum * ny - (lead_world + radius) * uy;
                if !finite_pt([cx, cy, 0.0]) {
                    return None;
                }
                if idx == 0 {
                    dec.center = Some([cx, cy]);
                }
                push_axis_bubble(&mut dec, [cx, cy], radius, &bubble.label);
                s_cum += bubble.spacing;
            }
            dec.start = Some([x0, y0]);
            dec.end = Some([x1, y1]);
            Some(dec)
        }
        T20_0C13_AXIS_SINGLE_HDR34 => {
            if span != 300
                || TchBitReader::new(raw, stream_start - 264).read_bits(8)? != T20_0C13_AXIS_MARKER8
            {
                return None;
            }
            let mut r = TchBitReader::new(raw, stream_start - 256);
            let (y1, x, y0) = (r.read_raw_double()?, r.read_raw_double()?, r.read_raw_double()?);
            if ![x, y0, y1].into_iter().all(is_valid_coord) {
                return None;
            }
            let dir_y = if y1 >= y0 { 1.0 } else { -1.0 };
            let center = [x, y0 - dir_y * radius];
            dec.center = Some(center);
            dec.start = Some([x, y0]);
            dec.end = Some([x, y1]);
            push_axis_bubble(&mut dec, center, radius, &bubbles[0].label);
            Some(dec)
        }
        T20_0C13_AXIS_STUB_HDR34 => {
            if span != 303
                || TchBitReader::new(raw, stream_start - 264).read_bits(8)? != T20_0C13_AXIS_MARKER8
            {
                return None;
            }
            let mut r = TchBitReader::new(raw, stream_start - 256);
            let (y0, x0, y1, x1) = (
                r.read_raw_double()?,
                r.read_raw_double()?,
                r.read_raw_double()?,
                r.read_raw_double()?,
            );
            if ![x0, y0, x1, y1].into_iter().all(is_valid_coord) {
                return None;
            }
            dec.start = Some([x0, y0]);
            dec.end = Some([x1, y1]);
            dec.center = Some([x0, y0]);
            dec.detail_polylines.push(crate::protocol::CustomPolyline {
                points: vec![[x0, y0], [x1, y1]],
                closed: false,
            });
            Some(dec)
        }
        _ => None,
    }
}

fn push_index_span(
    dec: &mut TarchDecodedEntity,
    text: &str,
    anchor: [f64; 2],
    height: f64,
    align_x: f32,
    align_y: f32,
) {
    let clean = normalize_tarch_label_text(text).trim().to_string();
    if clean.is_empty() {
        return;
    }
    dec.text_items.push(clean.clone());
    dec.extra_texts.push(crate::protocol::CustomTextSpan {
        text: clean,
        anchor,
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

fn decode_0c13_indexpointer(
    dxf_name: &str,
    raw: &[u8],
    stream: (i64, i64),
    ps: i64,
    key: (u32, u8),
) -> Option<TarchDecodedEntity> {
    let hdr34 = TchBitReader::new(raw, ps).read_bits(34)?;
    if !matches!(
        hdr34,
        T20_0C13_INDEX_0240_HDR34 | T20_0C13_INDEX_0372_HDR34 | T20_0C13_INDEX_0413_HDR34
    ) {
        return None;
    }
    let stream_start = stream.0;
    let span = stream_start.checked_sub(ps)?;
    if span < 266 || TchBitReader::new(raw, stream_start - 10).read_bits(10)? != T20_0C13_INDEX_REM10
    {
        return None;
    }
    let mut r = TchBitReader::new(raw, stream_start - 266);
    let (y0, x0, y1, x1) = (
        r.read_raw_double()?,
        r.read_raw_double()?,
        r.read_raw_double()?,
        r.read_raw_double()?,
    );
    if ![x0, y0, x1, y1].into_iter().all(is_valid_coord) {
        return None;
    }
    let (scale, post) = read_0c13_scale_and_post(raw, stream, key)?;
    if post.len() < 13 {
        return None;
    }
    let ht_paper = parse_0c13_number_keyed(&post[2], key)?;
    let r_paper = parse_0c13_number_keyed(&post[6], key)?;
    let land_paper = parse_0c13_number_keyed(&post[7], key)?;
    let (h, radius, land_len) = (ht_paper * scale, r_paper * scale, land_paper * scale);
    if !(finite_pos(h) && finite_pos(radius) && land_len.is_finite()) {
        return None;
    }
    let sign = if land_len >= 0.0 { 1.0 } else { -1.0 };
    let land_end_x = x1 + land_len;
    let cx = land_end_x + sign * radius;
    if !finite_pt([cx, y1, 0.0]) {
        return None;
    }
    // Keep `object_scale = None`, `label = None`, and `points` empty so `tarch.rs`
    // emits only `detail_polylines` and `extra_texts` without duplicate circles.
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Other, "tch_0c13_indexpointer");
    dec.start = Some([x0, y0]);
    dec.end = Some([x1, y1]);
    dec.center = Some([cx, y1]);
    dec.height = Some(h);
    dec.width = Some(2.0 * radius);
    dec.properties = read_stream_properties(raw, stream_start);
    dec.properties
        .insert("object_scale".to_string(), Some(format!("{scale}")));
    dec.detail_polylines.push(crate::protocol::CustomPolyline {
        points: vec![[x0, y0], [x1, y1], [land_end_x, y1]],
        closed: false,
    });
    if let Some(circle) = circle_polyline_deterministic([cx, y1], radius) {
        dec.detail_polylines.push(circle);
    }
    dec.detail_polylines.push(crate::protocol::CustomPolyline {
        points: vec![[cx - radius, y1], [cx + radius, y1]],
        closed: false,
    });
    push_index_span(&mut dec, &post[9], [cx, y1 + 0.15 * h], h, 0.5, 0.0);
    push_index_span(&mut dec, &post[10], [cx, y1 - 0.15 * h], h, 0.5, 1.0);
    let (note_x, note_ax) = if land_len < 0.0 {
        (land_end_x + 0.3 * h, 0.0_f32)
    } else {
        (land_end_x - 0.3 * h, 1.0_f32)
    };
    push_index_span(&mut dec, &post[11], [note_x, y1 + 0.3 * h], h, note_ax, 0.0);
    push_index_span(&mut dec, &post[12], [note_x, y1 - 0.3 * h], h, note_ax, 1.0);
    Some(dec)
}

fn decode_0c13_mtext(
    dxf_name: &str,
    raw: &[u8],
    stream: (i64, i64),
    ps: i64,
    key: (u32, u8),
) -> Option<TarchDecodedEntity> {
    let stream_start = stream.0;
    let anchor = read_text_pos_0c13(dxf_name, raw, stream_start, ps)?;
    let mut head = TchBitReader::new(raw, stream_start);
    if !skip_string(&mut head) {
        return None;
    }
    let scale = read_streamed_double_0c13(&mut head, key).filter(|s| finite_pos(*s))?;
    let angle_ref = read_streamed_double_0c13(&mut head, key)
        .filter(|a| a.is_finite())
        .unwrap_or(0.0);
    let mut r = skip_property_block(raw, stream_start, 0)?;
    if !skip_string(&mut r) || !skip_string(&mut r) {
        return None;
    }
    let raw_text = r.read_utf16_string_strict()?;
    let clean = normalize_tarch_label_text(&raw_text.replace("\r\n", "\n").replace('\r', "\n"));
    let height_paper = read_streamed_double_0c13(&mut r, key).filter(|h| finite_pos(*h))?;
    let rot_rel = read_streamed_double_0c13(&mut r, key)
        .filter(|a| a.is_finite())
        .unwrap_or(0.0);
    if !skip_string(&mut r) || !skip_string(&mut r) {
        return None;
    }
    let wrap_w_paper = read_streamed_double_0c13(&mut r, key).filter(|w| finite_pos(*w))?;
    let line_gap_paper =
        read_streamed_double_0c13(&mut r, key).filter(|g| g.is_finite() && *g >= 0.0);
    let height = height_paper * scale;
    let wrap_width = wrap_w_paper * scale;
    if !(finite_pos(height) && finite_pos(wrap_width)) {
        return None;
    }
    let line_step = line_gap_paper
        .map(|g| (height_paper + g) * scale)
        .filter(|s| finite_pos(*s));
    let raw_rot = (angle_ref + rot_rel).rem_euclid(std::f64::consts::TAU);
    let deg = raw_rot.to_degrees();
    let rot_rad = if deg.abs() < 1e-3 || (360.0 - deg).abs() < 1e-3 {
        0.0
    } else {
        raw_rot
    };
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Text, "tch_0c13_mtext");
    dec.center = Some(anchor);
    dec.height = Some(height);
    dec.width = Some(wrap_width);
    dec.rotation_deg = (rot_rad != 0.0).then_some(rot_rad.to_degrees());
    if !clean.trim().is_empty() {
        dec.label = Some(clean.clone());
        dec.extra_texts.push(crate::protocol::CustomTextSpan {
            text: clean,
            anchor,
            height,
            rotation_rad: rot_rad,
            align_x: 0.0,
            align_y: 1.0,
            wrap_width: Some(wrap_width),
            box_height: None,
            line_step,
            width_factor: None,
        });
    }
    Some(dec)
}

fn estimate_drawingname_advance(text: &str, height: f64, width_factor: f64) -> f64 {
    text.chars()
        .map(|ch| {
            let em = if ch.is_ascii() { 0.55 } else { 1.0 };
            em * height * width_factor
        })
        .sum()
}

fn decode_0c13_drawingname(
    dxf_name: &str,
    raw: &[u8],
    stream: (i64, i64),
    ps: i64,
    key: (u32, u8),
) -> Option<TarchDecodedEntity> {
    let stream_start = stream.0;
    let anchor = read_text_pos_0c13(dxf_name, raw, stream_start, ps)?;
    let mut head = TchBitReader::new(raw, stream_start);
    if !skip_string(&mut head) {
        return None;
    }
    let scale = read_streamed_double_0c13(&mut head, key).filter(|s| finite_pos(*s))?;
    let mut r = skip_property_block(raw, stream_start, 0)?;
    if !skip_string(&mut r) || !skip_string(&mut r) {
        return None;
    }
    let title = normalize_tarch_label_text(&r.read_utf16_string_strict()?);
    let title_trimmed = title.trim().to_string();
    let scale_label = r
        .read_utf16_string_strict()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let _rot_rel = read_streamed_double_0c13(&mut r, key);
    let title_ht_paper = read_streamed_double_0c13(&mut r, key).filter(|h| finite_pos(*h))?;
    let scale_ht_paper = read_streamed_double_0c13(&mut r, key).filter(|h| finite_pos(*h));
    let wf = read_streamed_double_0c13(&mut r, key)
        .filter(|w| finite_pos(*w))
        .unwrap_or(1.0);
    let title_ht = title_ht_paper * scale;
    if !finite_pos(title_ht) || title_trimmed.is_empty() {
        return None;
    }
    let scale_ht = scale_ht_paper
        .map(|h| h * scale)
        .filter(|h| finite_pos(*h))
        .unwrap_or(title_ht);
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Text, "tch_0c13_drawingname");
    dec.center = Some(anchor);
    dec.height = Some(title_ht);
    dec.label = Some(title_trimmed.clone());
    if let Some(ref sl) = scale_label {
        dec.properties
            .insert("scale_label".to_string(), Some(sl.clone()));
    }
    let title_w = estimate_drawingname_advance(&title_trimmed, title_ht, wf);
    let (title_cx, scale_lx) = if let Some(ref sl) = scale_label {
        let gap = 0.5 * title_ht;
        let scale_w = estimate_drawingname_advance(sl, scale_ht, wf);
        let shift = 0.5 * (gap + scale_w);
        let cx = anchor[0] - shift;
        (cx, Some(cx + 0.5 * title_w + gap))
    } else {
        (anchor[0], None)
    };
    dec.extra_texts.push(crate::protocol::CustomTextSpan {
        text: title_trimmed,
        anchor: [title_cx, anchor[1]],
        height: title_ht,
        rotation_rad: 0.0,
        align_x: 0.5,
        align_y: 0.0,
        wrap_width: None,
        box_height: None,
        line_step: None,
        width_factor: Some(wf),
    });
    if let (Some(sl), Some(sx)) = (scale_label, scale_lx) {
        dec.extra_texts.push(crate::protocol::CustomTextSpan {
            text: sl,
            anchor: [sx, anchor[1]],
            height: scale_ht,
            rotation_rad: 0.0,
            align_x: 0.0,
            align_y: 0.0,
            wrap_width: None,
            box_height: None,
            line_step: None,
            width_factor: Some(wf),
        });
    }
    Some(dec)
}

fn decode_text_like_entity(
    dxf_name: &str,
    upper_name: &str,
    raw: &[u8],
    stream: (i64, i64),
    ps: i64,
) -> Option<TarchDecodedEntity> {
    if upper_name == "TCH_MTEXT" {
        if let Some(key) = resolve_0c13_key(raw, stream.0, ps) {
            if let Some(dec) = decode_0c13_mtext(dxf_name, raw, stream, ps, key) {
                return Some(dec);
            }
        }
    } else if upper_name == "TCH_DRAWINGNAME" {
        if let Some(key) = resolve_0c13_key(raw, stream.0, ps) {
            if let Some(dec) = decode_0c13_drawingname(dxf_name, raw, stream, ps, key) {
                return Some(dec);
            }
        }
    }
    let t = read_tch_text_with_end(dxf_name, raw, stream, ps)?;
    if t.value.is_none() && t.insertion_point.is_none() {
        return None;
    }
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Text, "tch_acadsharp_text");
    dec.center = t.insertion_point;
    dec.label = t.value.map(|s| normalize_tarch_label_text(&s));
    dec.height = t.height;
    Some(dec)
}

fn decode_0c13_ext_class(
    dxf_name: &str,
    raw: &[u8],
    stream: (i64, i64),
    ps: i64,
    key: (u32, u8),
) -> Option<TarchDecodedEntity> {
    let stream_start = stream.0;
    match dxf_name.to_ascii_uppercase().as_str() {
        "TCH_RUPTURE" => decode_0c13_rupture(dxf_name, raw, stream_start, ps),
        "TCH_SHEET" => {
            let [pt] = find_0c13_bd3_exact::<1>(raw, ps, stream_start, 0x0413, None)?;
            if let Some(full) = decode_0c13_sheet_full(dxf_name, raw, stream, pt, key) {
                return Some(full);
            }
            let mut dec = empty_decoded(dxf_name, TarchEntityKind::Other, "tch_0c13_sheet");
            dec.center = Some([pt[0], pt[1]]);
            dec.start = Some([pt[0], pt[1]]);
            dec.properties = read_stream_properties(raw, stream_start);
            Some(dec)
        }
        "TCH_DBHVACDUCT" => decode_0c13_hvacduct(dxf_name, raw, stream_start, ps),
        "TCH_HVACDIMENSION" => decode_0c13_hvacdim(dxf_name, raw, stream, ps, key),
        "TCH_DIMENSION2" => decode_0c13_dimension2(dxf_name, raw, stream, ps, key),
        "TCH_MULTILEADER" => decode_0c13_multileader(dxf_name, raw, stream, ps, key),
        "TCH_RECT" => decode_0c13_rect(dxf_name, raw, stream, ps, key),
        "TCH_ARROW" => decode_0c13_arrow(dxf_name, raw, stream, ps, key),
        "TCH_AXIS_LABEL" => decode_0c13_axis_label(dxf_name, raw, stream, ps, key),
        "TCH_INDEXPOINTER" => decode_0c13_indexpointer(dxf_name, raw, stream, ps, key),
        _ => None,
    }
}

fn decode_0c13_mep_or_col(
    dxf_name: &str,
    raw: &[u8],
    stream_start: i64,
    ps: i64,
    key: (u32, u8),
) -> Option<TarchDecodedEntity> {
    let hdr34 = TchBitReader::new(raw, ps).read_bits(34)?;
    let name = dxf_name.to_ascii_uppercase();
    match name.as_str() {
        "TCH_COLUMN" if hdr34 == T20_0C13_COLUMN_HDR34 => {
            let pt = read_inline_position(raw, ps.checked_add(34)?)?;
            let mut r = skip_property_block(raw, stream_start, 0)?;
            let height = if skip_string(&mut r) && skip_string(&mut r) {
                read_streamed_double_0c13(&mut r, key).filter(|v| finite_pos(*v))
            } else {
                None
            };
            let mut dec = empty_decoded(dxf_name, TarchEntityKind::Column, "tch_0c13_column");
            dec.center = Some([pt[0], pt[1]]);
            dec.height = height;
            dec.properties = read_stream_properties(raw, stream_start);
            Some(dec)
        }
        "TCH_EQUIPMENT" if hdr34 == T20_0C13_EQUIP_HDR34 => {
            let pt = read_inline_position(raw, ps.checked_add(58)?)?;
            let mut r = skip_property_block(raw, stream_start, 0)?;
            let label = if skip_string(&mut r) && skip_string(&mut r) && skip_string(&mut r) {
                r.read_utf16_string_strict().filter(|s| !s.trim().is_empty())
            } else {
                None
            };
            let mut dec = empty_decoded(dxf_name, TarchEntityKind::Equipment, "tch_0c13_equipment");
            dec.center = Some([pt[0], pt[1]]);
            dec.start = Some([pt[0], pt[1]]);
            dec.label = label.map(|s| normalize_tarch_label_text(&s));
            dec.properties = read_stream_properties(raw, stream_start);
            Some(dec)
        }
        "TCH_PIPEFITTING" => {
            let [pt] = find_0c13_bd3_exact::<1>(raw, ps, stream_start, 0x0213, None)?;
            let mut dec =
                empty_decoded(dxf_name, TarchEntityKind::PipeFitting, "tch_0c13_pipefitting");
            dec.center = Some([pt[0], pt[1]]);
            dec.start = Some([pt[0], pt[1]]);
            dec.properties = read_stream_properties(raw, stream_start);
            Some(dec)
        }
        "TCH_PIPEVALVE" => {
            let [pt, _] = find_0c13_bd3_exact::<2>(raw, ps, stream_start, 0x0213, Some(0x0313))?;
            let mut dec =
                empty_decoded(dxf_name, TarchEntityKind::PipeFitting, "tch_0c13_pipevalve");
            dec.center = Some([pt[0], pt[1]]);
            dec.start = Some([pt[0], pt[1]]);
            dec.properties = read_stream_properties(raw, stream_start);
            Some(dec)
        }
        "TCH_PIPE" => {
            let [p0, p1, _] =
                find_0c13_bd3_exact::<3>(raw, ps, stream_start, 0x0213, Some(0x0413))?;
            let mut dec = empty_decoded(dxf_name, TarchEntityKind::Pipe, "tch_0c13_pipe");
            dec.start = Some([p0[0], p0[1]]);
            dec.end = Some([p1[0], p1[1]]);
            dec.center = Some([(p0[0] + p1[0]) * 0.5, (p0[1] + p1[1]) * 0.5]);
            dec.properties = read_stream_properties(raw, stream_start);
            dec.properties
                .insert("p0_z".to_string(), Some(format!("{:.3}", p0[2])));
            dec.properties
                .insert("p1_z".to_string(), Some(format!("{:.3}", p1[2])));
            Some(dec)
        }
        "TCH_VPIPEDIM" => {
            let [p0, p1, _] = find_0c13_bd3_exact::<3>(raw, ps, stream_start, 0x0213, None)?;
            let mut dec = empty_decoded(dxf_name, TarchEntityKind::Dimension, "tch_0c13_vpipedim");
            dec.start = Some([p0[0], p0[1]]);
            dec.end = Some([p1[0], p1[1]]);
            dec.center = Some([(p0[0] + p1[0]) * 0.5, (p0[1] + p1[1]) * 0.5]);
            dec.properties = read_stream_properties(raw, stream_start);
            dec.label = dec
                .properties
                .get("VPIPE_DIM_TEXT")
                .and_then(|v| v.as_ref())
                .filter(|s| !s.trim().is_empty())
                .map(|s| normalize_tarch_label_text(s));
            Some(dec)
        }
        "TCH_LINESTAIR" => {
            let [pt] = find_0c13_bd3_exact::<1>(raw, ps, stream_start, 0x0313, None)?;
            let mut dec = empty_decoded(dxf_name, TarchEntityKind::Other, "tch_0c13_linestair");
            dec.center = Some([pt[0], pt[1]]);
            dec.start = Some([pt[0], pt[1]]);
            dec.properties = read_stream_properties(raw, stream_start);
            Some(dec)
        }
        _ => None,
    }
}

/// Same as [`decode_entity`], accepting a precomputed `find_string_stream` span so
/// callers that fall back to `tarch_binary` never scan for the stream twice.
pub fn decode_entity_with_stream(
    dxf_name: &str,
    raw: &[u8],
    payload_start: Option<i64>,
    stream: Option<(i64, i64)>,
) -> Option<TarchDecodedEntity> {
    let ps = payload_start?;
    let (stream_start, stream_end) = stream?;
    let name = dxf_name.to_ascii_uppercase();
    match name.as_str() {
        "TCH_WALL" => {
            let wall = read_tch_wall(raw, stream_start, ps)?;
            let mut dec = empty_decoded(dxf_name, TarchEntityKind::Wall, "tch_acadsharp_wall");
            dec.start = Some([wall.start[0], wall.start[1]]);
            dec.end = Some([wall.end[0], wall.end[1]]);
            dec.center = Some([
                (wall.start[0] + wall.end[0]) * 0.5,
                (wall.start[1] + wall.end[1]) * 0.5,
            ]);
            dec.thickness = Some(wall.left + wall.right);
            dec.height = Some(wall.height);
            dec.points = tch_wall_outline(&wall);
            dec.properties = read_stream_properties(raw, stream_start);
            Some(dec)
        }
        "TCH_OPENING" => {
            let op = read_tch_opening(raw, stream_start, ps)?;
            let mut dec =
                empty_decoded(dxf_name, TarchEntityKind::Opening, "tch_acadsharp_opening");
            dec.center = Some([op.position[0], op.position[1]]);
            dec.width = Some(op.width);
            dec.height = Some(op.height);
            dec.thickness = Some(2.0 * op.half_thickness);
            dec.label = op.usage.map(|s| normalize_tarch_label_text(&s));
            dec.properties = read_stream_properties(raw, stream_start);
            Some(dec)
        }
        "TCH_ELEVATION" => {
            let el = read_tch_elevation(raw, stream_start, ps)?;
            let mut dec =
                empty_decoded(dxf_name, TarchEntityKind::Elevation, "tch_acadsharp_elevation");
            dec.center = Some([el.position[0], el.position[1]]);
            dec.label = el.level.map(|s| normalize_tarch_label_text(&s));
            dec.properties = read_stream_properties(raw, stream_start);
            Some(dec)
        }
        "TCH_TEXT" | "TCH_MTEXT" | "TCH_DRAWINGNAME" => {
            decode_text_like_entity(dxf_name, &name, raw, (stream_start, stream_end), ps)
        }
        "TCH_RADIUSDIM" => {
            let rd = read_tch_radius_dim(raw, stream_start, ps)?;
            let mut dec =
                empty_decoded(dxf_name, TarchEntityKind::Dimension, "tch_acadsharp_radiusdim");
            dec.center = Some([rd.center[0], rd.center[1]]);
            dec.start = Some([rd.center[0], rd.center[1]]);
            dec.end = Some([rd.circle_point[0], rd.circle_point[1]]);
            dec.width = Some(rd.radius);
            dec.height = Some(rd.leader_length);
            Some(dec)
        }
        "TCH_RECTSTAIR" | "TCH_PARALLELSTAIR" => {
            let st = if name == "TCH_RECTSTAIR" {
                read_tch_rect_stair(raw, stream_start)?
            } else {
                read_tch_parallel_stair(raw, stream_start)?
            };
            let source = if name == "TCH_RECTSTAIR" {
                "tch_acadsharp_rectstair"
            } else {
                "tch_acadsharp_parallelstair"
            };
            let mut dec = empty_decoded(dxf_name, TarchEntityKind::Other, source);
            dec.start = Some([st.position[0], st.position[1]]);
            dec.center = Some([st.position[0], st.position[1]]);
            dec.width = Some(st.width);
            dec.height = Some(st.riser);
            if let Some(pts) = stair_outer_outline(&st) {
                dec.points = pts;
            }
            dec.detail_polylines = stair_detail_polylines(&st);
            Some(dec)
        }
        "TCH_MOUNTROOF" => {
            let roof = read_tch_mount_roof(raw, stream_start, ps)?;
            let mut dec =
                empty_decoded(dxf_name, TarchEntityKind::Other, "tch_acadsharp_mountroof");
            dec.start = Some([roof.position[0], roof.position[1]]);
            dec.center = Some([roof.position[0], roof.position[1]]);
            dec.width = Some(roof.span);
            dec.height = Some(roof.height);
            dec.thickness = Some(roof.wall_height);
            if let Some(pts) = mount_roof_outline(&roof) {
                dec.points = pts;
            }
            Some(dec)
        }
        "TCH_DRAWINGINDEX" => {
            let key_0c13 = resolve_0c13_key(raw, stream_start, ps);
            let di = read_tch_drawing_index_mode(raw, stream_start, key_0c13)?;
            let mut dec =
                empty_decoded(dxf_name, TarchEntityKind::Other, "tch_acadsharp_drawingindex");
            dec.start = Some([di.center[0], di.center[1]]);
            dec.center = Some([di.center[0], di.center[1]]);
            dec.width = Some(di.radius);
            dec.height = Some(di.text_height);
            dec.label = di.scale_text.map(|s| normalize_tarch_label_text(&s));
            dec.properties.insert("index_label".to_string(), di.index_label);
            dec.properties
                .insert("drawing_label".to_string(), di.drawing_label);
            Some(dec)
        }
        "TCH_COLUMN"
        | "TCH_EQUIPMENT"
        | "TCH_PIPEFITTING"
        | "TCH_PIPEVALVE"
        | "TCH_PIPE"
        | "TCH_VPIPEDIM"
        | "TCH_LINESTAIR" => {
            let key = resolve_0c13_key(raw, stream_start, ps)?;
            decode_0c13_mep_or_col(dxf_name, raw, stream_start, ps, key)
        }
        "TCH_RUPTURE"
        | "TCH_SHEET"
        | "TCH_DBHVACDUCT"
        | "TCH_HVACDIMENSION"
        | "TCH_DIMENSION2"
        | "TCH_MULTILEADER"
        | "TCH_RECT"
        | "TCH_ARROW"
        | "TCH_AXIS_LABEL"
        | "TCH_INDEXPOINTER" => {
            let key = resolve_0c13_key(raw, stream_start, ps)?;
            decode_0c13_ext_class(dxf_name, raw, (stream_start, stream_end), ps, key)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    // Fixtures below are derived from MIT-licensed DomCR/ACadSharp PR #1310
    // (`src/ACadSharp.Tests/IO/Tangent/TchObjectTests.cs`).
    const WALL_B64: &str = r#"ChGQOQOQUAAAAAAAAWUBBQAAAAAAABZQEIQhCEDkIQMAAEAAEVQMAAEAAAwRCSC4AP/XtxAjkZsiqwNPhQAkguAD/17cQISLnXOR7X50BJnsARgA4AEYAMABGADEAMgBGAC0AOQAzADgAOQAtADQAOQBGAEMALQA4ADMANQBEAC0AOABDADgANgBDADYARQBFAEUARQBEAEIAfQBLOEA5gDhAOYA4QDoAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBKOEA6gDhAOUA4QDnAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUAQbgAPcA4QDkAOEA4wBBuEA6ADhAOoA4QDqAEG4QDjAOEA5ADgAPgARhUAEQAQgBYAEQAQQBUAEEATQBBAFAAXwBCAEwATwBDAEsAXwBCAEUARwBJAE4AXwBBVQAMgAwAGIAMgBBVQAMgAwAGIAMwBBlQAMgAwAGQAMQAyAEFVAAyADAAZAA3AEFVAAyADAAcwAxAECQQCnfkGVAAyADAAcwAxADQAQEWeEFVAAyADAAcwA0AEDbmYakBZ4QVUADIAMABzADgAQVUADIAMABzADkAQPdTyluQlxBlQAMgAwAHUAMQAxAEGVAAyADAAdQAxADYAQVUADIAMAB1ADYARZUAEQAQgBYAEQAQQBUAEEATQBBAFAAXwBCAEwATwBDAEsAXwBFAE4ARABfAEmewBCADAANwAxADMARQA2AEIALQBBAEYARgA2AC0ANAA4ADcAMQAtAEEAMgA3ADMALQA3ADgAOQA2ADgAMwA0AEQANgA2ADcANgB9AEG4QDqAOEA5QDhAOQASjhAOUA4QDlAOEA6ADgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEG4AD4AOEA5QDhAOQASzhAOYA4QDmAOAA+ADhAOUA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASzhAOkA4QDmAOEA5ADhAOUA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUAS7hAOgA4QDkAOEA6gDhAOUA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEG4QDqAOEA5QDhAOcAQbhAOgA4QDjAOEA6QBCOEA6ADhAOkA4AD4AOEA5QBBuEA4wDhAOUA4QDpAEq4QDmAOAA9wDhAOYA4QDlAOAA6QDhAOUA4AD3AOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5gDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5gDgAPgASjhAOYA4QDlAOAA9wDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEo4QDmAOEA5QDgAPgA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBKOEA5QDhAOUA4QDoAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASjhAOoA4QDlAOEA6QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEG4QDmAOEA5QDhAOgAQbhAOgA4QDlAOEA5ACSjgAPcA4QDlAOEA5gDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEG4QDlAOEA5QDhAOcAyjGpATOpAVkhAZ2gIQHWIQHWICAhAa6hAcuoKCkBRykBNqAgICB0A=="#;
    const OPENING_B64: &str = r#"ChFAVlBhEJILgA/9e3ECCnUKe7V2uVACSC4AM/AdxAgp1Cnu1drlQEmewBEAEYANwAwADgAQgAwADEALQBFAEYAOQAwAC0ANAA5ADkAMgAtAEIAOABDADUALQAyAEIAOAA2AEEANwBGADkARAA1ADEANgB9AEs4QDkAOEA5gDgAPcA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEo4QDpAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBBuEA6ADhAOQA4QDlAEG4QDnAOEA6gDhAOUAQbhAOUA4QDkAOEA5wBBOiVl3oodRSQQNuZhqQ6JVGFQARABCAFgARABBAFQAQQBNAEEAUABfAEIATABPAEMASwBfAEIARQBHAEkATgBfAEWVABEAEIAWABEAEEAVABBAE0AQQBQAF8AQgBMAE8AQwBLAF8ARQBOAEQAXwBJnsAQgAwADcAMQAzAEUANgBCAC0AQQBGAEYANgAtADQAOAA3ADEALQBBADIANwAzAC0ANwA4ADkANgA4ADMANABEADYANgA3ADYAfQBBuEA5QDhAOUA4AD3AEs4QDnAOAA9wDhAOcA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEs4QDmAOEA5gDhAOMA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEu4AD3AOEA4wDhAOQA4QDmAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBKOEA4wDhAOUA4QDqAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUAQbgAPcA4QDmAOAA+ABBuEA6gDhAOUA4QDmAEo4QDnAOEA5QDhAOcA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QCQbgAPcA4QDlAOAA+ABKOEA5QDhAOQA4QDoAOAA6QDhAOoA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASzhAOoA4QDmAOEA5gDhAOUA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASrhAOkA4QDpAOEA6gDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBKuEA4wDhAOkA4QDqAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEG4AD3AOEA5QDhAOoAQbhAOcA4QDlAOAA+ABBuEA6ADhAOgA4AD4AEG4QDmAOEA5QDhAOUAko4QDnAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBKOEA4wDhAOUA4QDkAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASjhAOgA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEo4QDlAOEA5QDgAPgA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBLOAA+ADhAOYA4QDoAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBeN6kBKykBn6kBbqEBXikBYykBSCkBZCkBY6kBM/r"#;
    const ELEVATION_B64: &str = r#"ChFAUGQEEEQURmHQlgt1YwECEUOXj+z/kQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAASZ7ADgAMAA2ADAARAAyADgAMgAtADMARABGADIALQA0ADkARQBEAC0AOABCADAAMQAtAEQAQwA0ADEAOAA0AEUAMQBEADMAMQA3AH0ASzgAPgA4QDmAOEA5wDhAOUA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASjhAOkA4QDlAOAA9wDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEG4QDoAOEA5QDhAOkAQcHaNia6GzKkShX81OnT0YVABEAEIAWABEAEEAVABBAE0AQQBQAF8AQgBMAE8AQwBLAF8AQgBFAEcASQBOAF8ARZUAEQAQgBYAEQAQQBUAEEATQBBAFAAXwBCAEwATwBDAEsAXwBFAE4ARABfAEmewBCADAANwAxADMARQA2AEIALQBBAEYARgA2AC0ANAA4ADcAMQAtAEEAMgA3ADMALQA3ADgAOQA2ADgAMwA0AEQANgA2ADcANgB9AEG4QDjAOEA5QDhAOkASjhAOMA4QDkAOEA5QDgAOkA4QDqAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEo4QDkAOEA5QDhAOgA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBBuEA5gDhAOgA4AD3AEG4AD4AOEA5QDhAOUAQgyADIALgA2ADYANgA2ADkASrhAOQA4QDmAOEA5ADhAOMA4ADpAOEA6QDgAPcA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA6QBMOEA6gDgAOwA4QDmAOEA5gDhAOUA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEK4AD3AOEA5gDgAPcA4QDnAOEA6ACQbhAOQA4QDlAOEA4wCmG6kBQikBWCkBQnyQ=="#;
    const TEXT_B64: &str = r#"ChGQVQWQOQOBBEwC9uR0z13ECPgOLDkLIeNASZ7AEYAOABGADAARgAxADIARgAtADkAMwA4ADkALQA0ADkARgBDAC0AOAAzADUARAAtADgAQwA4ADYAQwA2AEUARQBFAEUARABCAH0ASzhAOgA4QDmAOEA5wDhAOUA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASjhAOkA4QDlAOAA+ADgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEG4QDmAOEA5QDhAOQARhUAEQAQgBYAEQAQQBUAEEATQBBAFAAXwBCAEwATwBDAEsAXwBCAEUARwBJAE4AXwBBVQAMgAwAGQAMQBBVQAMgAwAGQAMgBBVQAMgAwAGQAMwBBVQAMgAwAGQANABFlQARABCAFgARABBAFQAQQBNAEEAUABfAEIATABPAEMASwBfAEUATgBEAF8ASZ7AEIAMAA3ADEAMwBFADYAQgAtAEEARgBGADYALQA0ADgANwAxAC0AQQAyADcAMwAtADcAOAA5ADYAOAAzADQARAA2ADYANwA2AH0AQbhAOUA4QDlAOEA5gBFFcAYQBsAGwAIAAmACAAVwBpAG4AZABvAHcAIAAmACAARABvAG8AcgBKOEA6ADhAOQA4QDmAOAA6QDhAOoA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASjhAOYA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEG4QDpAOEA6ADhAOYAQbhAOMA4QDlAOEA4wCKFqkBRSiIoCB/f"#;
    const RADIUSDIM_B64: &str = r#"ChGAhEFqaDAvDb00CMxKlgfVSulA3tTE14Ht00AtJRLy6lbqQEmewBGADgARgAwAEYAMQAyAEYALQA5ADMAOAA5AC0ANAA5AEYAQwAtADgAMwA1AEQALQA4AEMAOAA2AEMANgBFAEUARQBFAEQAQgB9AEs4AD4AOEA5gDhAOQA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEo4QDpAOEA5QDhAOcA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBBuEA5wDhAOUA4QDoAEYVABEAEIAWABEAEEAVABBAE0AQQBQAF8AQgBMAE8AQwBLAF8AQgBFAEcASQBOAF8ARZUAEQAQgBYAEQAQQBUAEEATQBBAFAAXwBCAEwATwBDAEsAXwBFAE4ARABfAEmewBCADAANwAxADMARQA2AEIALQBBAEYARgA2AC0ANAA4ADcAMQAtAEEAMgA3ADMALQA3ADgAOQA2ADgAMwA0AEQANgA2ADcANgB9AEG4QDpAOEA5QDgAPcAQbhAOkA4QDlAOEA6gBLOAA9wDgAOwA4QDqAOEA4wDhAOcA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QAkEakBQakB2/6g=="#;
    const DIMENSION_B64: &str = r#"ChGQUQDIiGcFBiMACEQkguAD/0XcQIqI/r/2H34kBJnsAMgBFADAAMABDADIARgA4AC0ARgA2ADUANAAtADQAOQAyADgALQBBAEYAMwBEAC0AMABFAEUANgA0ADUANQA1ADgANAAyADMAfQBLOEA6QDhAOYA4QDmAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBKOEA5wDhAOUA4QDmAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUAQbhAOYA4QDlAOAA9wBGFQARABCAFgARABBAFQAQQBNAEEAUABfAEIATABPAEMASwBfAEIARQBHAEkATgBfAEXVAAyADAAVgA5AF8AZABSAGUAYQBsAEQAaQBzAHQAMgBEAGkAbQBMAGkAbgBlAEWVABEAEIAWABEAEEAVABBAE0AQQBQAF8AQgBMAE8AQwBLAF8ARQBOAEQAXwBJnsAQgAwADcAMQAzAEUANgBCAC0AQQBGAEYANgAtADQAOAA3ADEALQBBADIANwAzAC0ANwA4ADkANgA4ADMANABEADYANgA3ADYAfQBBuEA6gDhAOUA4QDjAEo4AD3AOEA5wDhAOoA4ADpAOEA4wDgAPcA4QDkAOEA5gDgAPcA4QDqAOEA5ADhAOUA4QDoAOEA5gDhAOgA4AD4AOEA6gDgAPcA4QDnAOEA4wBKuEA4wDgAOwA4QDpAOEA6ADgAOkA4QDoAOEA5wDhAOMA4QDmAOAA+ADhAOMA4AD3AOEA5wDhAOMA4QDmAOAA+ADhAOgA4QDpAOAA9wDhAOUA4QDkAEG4QDjAOEA6gDhAOkAS7hAOMA4QDmAOEA5ADhAOYA4QDnAOEA5ADgAOkA4QDjAOEA6gDhAOYA4QDoAOEA5QDhAOgA4QDmAOEA5ADgAPcA4QDkAOEA5gDgAPgA4QDlAOEA5ADhAOkA4QDmAEu4QDlAOEA5gDhAOMA4QDjAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBLuEA6QDhAOQA4QDlAOEA5gDhAOQA4QDnAOAA6QDhAOMA4QDqAOEA5wDhAOQA4QDoAOEA6QDhAOUA4QDpAOEA6QDhAOoA4QDoAOEA5wDhAOcA4QDqAOAA+ADgAPcASzhAOcA4AD3AOEA6QDhAOYA4QDnAOAA6QDhAOYA4QDmAOEA6QDhAOgA4QDpAOEA5wDhAOUA4QDoAOEA6QDgAPcA4AD4AOEA6ADgAPgA4AD4AOEA5ADgAPcAS7gAPgA4QDkAOEA6gDhAOcA4QDnAOEA5wDgAOkA4QDjAOEA6gDgAPgA4QDjAOEA6QDhAOQA4QDkAOEA5wDhAOYA4QDmAOEA5gDhAOQA4QDpAOEA6ADhAOcA4QDnAEG4QDmAOEA5QDhAOYA5COpAUGpAcxy"#;
    const RECTSTAIR_B64: &str = r#"ChFAUHAkAAMMDEQcRObK2JiQ59xAjAYfPrhXnwQEmewA4ADAANgAwAEQAMgA4ADIALQAzAEQARgAyAC0ANAA5AEUARAAtADgAQgAwADEALQBEAEMANAAxADgANABFADEARAAzADEANwB9AEs4QDpAOEA5gDhAOoA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEo4QDoAOEA5QDhAOYA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBBuEA6QDhAOYA4AD3AEG4QDmAOEA6gDgAPgAQZrWEVRH3dpX5yYcoJGFQARABCAFgARABBAFQAQQBNAEEAUABfAEIATABPAEMASwBfAEIARQBHAEkATgBfAEWVABEAEIAWABEAEEAVABBAE0AQQBQAF8AQgBMAE8AQwBLAF8ARQBOAEQAXwBJnsAQgAwADcAMQAzAEUANgBCAC0AQQBGAEYANgAtADQAOAA3ADEALQBBADIANwAzAC0ANwA4ADkANgA4ADMANABEADYANgA3ADYAfQBBuEA6ADhAOUA4QDpAEo4QDpAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBLOEA6ADhAOYA4QDpAOEA6gDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBLOEA5wDhAOMA4QDmAOEA6ADhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBLuAA9wDhAOYA4QDnAOEA4wDhAOQA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUAS7hAOYA4QDmAOEA5wDhAOMA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEI4QDpAOEA5gDhAOUA4QDlAEI4QDqAOEA5gDhAOQA4QDlAEu4QDjAOEA4wDhAOcA4QDqAOEA5wDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBLOEA6ADgAPgA4QDmAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBBuEA6QDhAOYA4QDoAEG4QDmAOEA5QDhAOUAQbhAOkA4QDjAOEA5ABKuEA5wDhAOcA4QDqAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEo4QDjAOEA5QDhAOcA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBEOEA6gDhAOQA4QDpAOAA+ADhAOkA4QDoAOEA6gDhAOgASzhAOMA4QDjAOEA5gDhAOUA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASzhAOUA4QDmAOEA5QDhAOMA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASzhAOcA4QDmAOEA6gDhAOMA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASzhAOYA4QDpAOEA6gDhAOgA4QDoAOAA6QDhAOgA4QDkAOAA9wDhAOcA4QDqAOAA9wDhAOUA4QDjAOEA5wDgAPcA4QDoAOEA6ADgAPcA4QDjAOAA9wDgAPgASzhAOcA4AD3AOEA6gDhAOgA4QDjAOAA6QDhAOMA4QDnAOEA5gDhAOQA4QDpAOEA5gDgAPgA4QDoAOEA5ADhAOYA4QDjAOEA4wDhAOYA4QDoAOEA5gDhAOYAQbhAOUA4QDlAOEA5wBKuEA4wDhAOcA4QDpAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEq4QDoAOEA5wDhAOkA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASzhAOkA4QDnAOAA9wDhAOgA4QDqAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASjhAOYA4QDlAOAA+ADgAOkA4QDqAOEA4wDhAOQA4QDqAOAA+ADgAPcA4QDoAOEA6ADhAOoA4QDqAOAA+ADgAPcA4QDjAOAA+ADgAPcA4AD3AEo4AD4AOEA5ADhAOMA4ADpAOEA6gDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBLuEA6ADhAOYA4QDnAOEA4wDhAOUA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUAS7gAPgA4QDmAOAA9wDhAOMA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEu4QDmAOEA5gDgAPcA4QDjAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBLuEA6QDhAOYA4QDjAOEA4wDhAOUA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUAQbhAOkA4AD4AOEA5ACaUqkBOCApATqoKCkBOikBRSkBWCkBRH6"#;
    const PARALLELSTAIR_B64: &str = r#"ChGQOAxEBETG+f668tXhQIyEFd24xF8kBJnsAOAAwADYAMABEADIAOAAyAC0AMwBEAEYAMgAtADQAOQBFAEQALQA4AEIAMAAxAC0ARABDADQAMQA4ADQARQAxAEQAMwAxADcAfQBLOEA6gDhAOYA4AD4AOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBKOEA4wDhAOUA4AD4AOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUAQbgAPgA4QDmAOEA6gBBuEA5ADhAOoA4QDpAEYVABEAEIAWABEAEEAVABBAE0AQQBQAF8AQgBMAE8AQwBLAF8AQgBFAEcASQBOAF8AQVUADIAMABkADEARZUAEQAQgBYAEQAQQBUAEEATQBBAFAAXwBCAEwATwBDAEsAXwBFAE4ARABfAEmewBCADAANwAxADMARQA2AEIALQBBAEYARgA2AC0ANAA4ADcAMQAtAEEAMgA3ADMALQA3ADgAOQA2ADgAMwA0AEQANgA2ADcANgB9AEG4QDpAOEA5QDhAOMASjhAOQA4QDlAOAA9wDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEs4QDqAOEA5gDhAOQA4QDqAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEs4QDkAOEA4wDgAPcA4QDoAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEu4QDpAOEA5gDhAOgA4QDjAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBLuAA9wDhAOMA4AD3AOEA6QDhAOUA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUAS7hAOMA4QDmAOEA5gDhAOMA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEu4QDjAOEA5gDgAPgA4QDjAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBLuEA5ADhAOYA4AD4AOEA4wDhAOUA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUAQjhAOcA4QDmAOEA5QDhAOUAQjgAPcA4QDmAOEA6gDhAOUAS7hAOUA4QDqAOAA9wDhAOUA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEs4QDqAOAA+ADhAOUA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEG4QDmAOEA5gDhAOoAQbgAPcA4QDlAOEA5QBBuEA6QDhAOUA4QDkAEq4QDmAOEA5wDhAOgA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASjhAOYA4QDlAOEA5ADgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEq4AD4AOEA5wDgAPcA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASrhAOkA4QDnAOEA6gDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBBuEA5gDhAOoA4QDoAEo4QDkAOEA5QDgAPgA4ADpAOEA6gDhAOMA4QDkAOEA6gDgAPgA4AD3AOEA6ADhAOgA4QDqAOEA6gDgAPgA4AD3AOEA4wDgAPgA4AD3AOAA9wBKOEA6ADhAOQA4QDlAOAA6QDhAOoA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUARDhAOoA4QDjAOEA4wDhAOcA4QDkAOEA6ADhAOUA4QDmAEs4QDoAOEA4wDhAOoA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEs4AD4AOEA5gDhAOkA4QDjAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEs4QDkAOEA5gDhAOQA4QDjAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEG4QDjAOEA5QDhAOgAQkepATggKQE6qCgpATopAUUpAVgpAUR2A=="#;
    const MOUNTROOF_B64: &str = r#"ChGAxECAxERLLGn5rBGuJAjs7mtJ8hn4QEmewAyAEUAMAAwAEMAMgBGADgALQBGADYANQA0AC0ANAA5ADIAOAAtAEEARgAzAEQALQAwAEUARQA2ADQANQA1ADUAOAA0ADIAMwB9AEs4QDmAOEA5gDhAOQA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEo4QDoAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBBuEA5QDhAOYA4QDlAEG4QDlAOEA6gDhAOoARhUAEQAQgBYAEQAQQBUAEEATQBBAFAAXwBCAEwATwBDAEsAXwBCAEUARwBJAE4AXwBFlQARABCAFgARABBAFQAQQBNAEEAUABfAEIATABPAEMASwBfAEUATgBEAF8ASZ7AEIAMAA3ADEAMwBFADYAQgAtAEEARgBGADYALQA0ADgANwAxAC0AQQAyADcAMwAtADcAOAA5ADYAOAAzADQARAA2ADYANwA2AH0AQbhAOMA4QDlAOEA5wBLOEA6QDhAOYA4QDnAOEA5ADhAOQA4ADsAOEA5ADhAOQA4QDkAOEA5ADhAOQA4QDkAOEA5ADhAOQA4QDkAOEA5ADhAOQA4QDkAOEA5ADhAOQA4QDkAOEA5ABKOEA4wDhAOQA4QDlAOAA7ADhAOQA4QDkAOEA5ADhAOQA4QDkAOEA5ADhAOQA4QDkAOEA5ADhAOQA4QDkAOEA5ADhAOQA4QDkAOEA5ADhAOQASjhAOgA4QDkAOAA9QDgAOwA4QDkAOEA5ADhAOQA4QDkAOEA5ADhAOQA4QDkAOEA5ADhAOQA4QDkAOEA5ADhAOQA4QDkAOEA5ADhAOQA4QDkAEG4AD1AOEA5ADhAOMAQbhAOUA4QDkAOAA9gBBuEA5wDhAOQA4QDnAEo4QDoAOEA5QDhAOkA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBLuAA9wDhAOgA4AD3AOEA4wDhAOgA4QDlAOAA6QDhAOoA4QDjAOEA6QDhAOoA4QDnAOAA+ADhAOMA4QDqAOEA4wDgAPgA4QDoAOEA5gDhAOoA4QDqAOAA+ADgAPcAS7hAOYA4QDkAOEA6gDhAOMA4QDlAOAA+ADgAOkA4QDoAOEA6ADhAOQA4QDmAOAA+ADhAOoA4AD4AOEA5gDhAOQA4QDlAOAA+ADhAOUA4QDnAOEA5QDhAOQA4QDpAEo4AD4AOEA5gDhAOUA4ADpAOEA5QDgAPcA4QDlAOAA+ADhAOgA4AD4AOEA5gDhAOUA4QDqAOEA5wDhAOoA4QDjAOEA5ADhAOQA4QDmAOAA+ABLOEA6gDhAOcA4QDjAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBKOEA5gDhAOUA4QDpAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUAS7hAOQA4QDkAOEA6QDhAOUA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEu4QDmAOEA5gDhAOcA4QDmAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBBuEA4wDhAOUA4QDkAPAtqQE3ICgoKChI"#;
    const DRAWINGINDEX_B64: &str = r#"ChFAXIAAAAAAAABzAQORVA5CEFAAAAAAAACRAQUAAAAAAAAIkBBQAAAAAAAAcwEDQFA5A4EEQMRFPT7DLFl2kAAudgrRQ70QEmewBGADgARgAwAEYAMQAyAEYALQA5ADMAOAA5AC0ANAA5AEYAQwAtADgAMwA1AEQALQA4AEMAOAA2AEMANgBFAEUARQBFAEQAQgB9AEs4QDlAOEA5gDhAOQA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEo4QDoAOEA5QDgAPgA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBBuEA5wDhAOUA4AD4AEFWQC5ZRFU3Y27eUYVABEAEIAWABEAEEAVABBAE0AQQBQAF8AQgBMAE8AQwBLAF8AQgBFAEcASQBOAF8AQVUADIAMABkADEAQVUADIAMABkADIAQZUADIAMABkADIANwBBVQAMgAwAGQAMwBBP5WDVSTj2VRQVUADIAMABkADQAQVUADIAMABkADUAQVUADIAMABkADYAQVUADIAMABkADcAQVUADIAMABkADgAQVUADIAMABkADkARZUAEQAQgBYAEQAQQBUAEEATQBBAFAAXwBCAEwATwBDAEsAXwBFAE4ARABfAEmewBCADAANwAxADMARQA2AEIALQBBAEYARgA2AC0ANAA4ADcAMQAtAEEAMgA3ADMALQA3ADgAOQA2ADgAMwA0AEQANgA2ADcANgB9AEG4QDnAOEA5QDhAOcASjhAOgA4QDkAOAA+ADgAOkA4QDqAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEo4QDkAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBBuEA6gDhAOgA4QDpAEo4AD4AOEA6ADhAOgA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBKOEA5ADhAOUA4AD4AOAA6QDhAOoA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUAQExAJBDEAOgAyADAASjhAOUA4QDkAOAA9wDgAOkA4QDqAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEo4AD3AOAA+ADhAOQA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBBuEA5gDhAOYA4QDoAEG4QDoAOEA4wDhAOkASjgAPcA4QDlAOAA+ADgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEo4QDnAOEA5wDgAPgA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QAcKKkBQykBWCkB0ikBQykBWHJ"#;

    fn decode_b64(s: &str) -> (Vec<u8>, i64) {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(s)
            .expect("base64");
        let (stream_start, _) =
            find_string_stream(&bytes, bytes.len() as i64 * 8).expect("stream");
        (bytes, stream_start)
    }

    #[test]
    fn acadsharp_t20_wall_opening_elevation_and_text_decode() {
        let (raw, s) = decode_b64(WALL_B64);
        let w = read_tch_wall(&raw, s, 0).expect("wall");
        assert!((w.start[0] - 36510.020847512205).abs() < 1e-6);
        assert!((w.end[0] - 48824.944560872915).abs() < 1e-6);
        assert!((w.left - 100.0).abs() < 1e-9);
        assert!((w.height - 3000.0).abs() < 1e-9);

        let (raw, s) = decode_b64(OPENING_B64);
        let op = read_tch_opening(&raw, s, 0).expect("opening");
        assert!((op.position[0] - 44758.68532267988).abs() < 1e-6);
        assert!((op.width - 800.0).abs() < 1e-6);
        assert!((op.height - 2100.0).abs() < 1e-6);
        assert_eq!(op.usage.as_deref(), Some("普通门"));

        let (raw, s) = decode_b64(ELEVATION_B64);
        let el = read_tch_elevation(&raw, s, 0).expect("elevation");
        assert!((el.position[0] - 41471.871569).abs() < 1e-3);
        assert_eq!(el.level.as_deref(), Some("22.66669"));

        let (raw, s) = decode_b64(TEXT_B64);
        let t = read_tch_text(&raw, s, 0).expect("text");
        assert!((t.insertion_point.expect("pt")[0] - 39176.3507).abs() < 1e-3);
        assert_eq!(t.value.as_deref(), Some("Wall & Window & Door"));
        assert!((t.height.expect("height") - 350.0).abs() < 1e-6);
    }

    #[test]
    fn acadsharp_t20_dims_stairs_roof_and_index_decode() {
        let (raw, s) = decode_b64(RADIUSDIM_B64);
        let rd = read_tch_radius_dim(&raw, s, 0).expect("radius dim");
        assert!((rd.radius - 2145.83603615261).abs() < 1e-3);
        assert!((rd.leader_length - 2600.0).abs() < 1e-3);

        let (raw, s) = decode_b64(DIMENSION_B64);
        let d = read_tch_dimension2(&raw, s, 0).expect("dim2");
        assert_eq!(d.segments.len(), 5);
        assert!((d.segments[1] - 1200.0).abs() < 1e-6);

        let (raw, s) = decode_b64(RECTSTAIR_B64);
        let rs = read_tch_rect_stair(&raw, s).expect("rect stair");
        assert_eq!(rs.tread_line_count, 10);
        assert!((rs.width - 2560.0).abs() < 1e-6);

        let (raw, s) = decode_b64(PARALLELSTAIR_B64);
        let ps = read_tch_parallel_stair(&raw, s).expect("parallel stair");
        assert_eq!(ps.tread_line_count, 10);
        assert!((ps.width - 5000.0).abs() < 1e-6);

        let (raw, s) = decode_b64(MOUNTROOF_B64);
        let roof = read_tch_mount_roof(&raw, s, 0).expect("mount roof");
        assert!((roof.span - 3209.7731959130906).abs() < 1e-3);
        assert!((roof.height - 3000.0).abs() < 1e-6);

        let (raw, s) = decode_b64(DRAWINGINDEX_B64);
        let di = read_tch_drawing_index(&raw, s).expect("drawing index");
        assert!((di.radius - 700.0).abs() < 1e-6);
        assert_eq!(di.scale_text.as_deref(), Some("1:20"));
    }

    #[test]
    fn negative_cases_reject_empty_truncated_and_invalid_inputs() {
        assert!(read_tch_wall(&[], 0, 0).is_none());
        assert!(read_tch_opening(&[0u8; 8], 4, 0).is_none());
        assert!(read_tch_elevation(&[0xffu8; 16], 8, 0).is_none());
        assert!(read_tch_text(&[0u8; 8], 0, 0).is_none());
        assert!(read_tch_mount_roof(&[0u8; 8], 0, 0).is_none());
        assert!(read_tch_drawing_index(&[0u8; 16], 8).is_none());
        assert!(read_tch_rect_stair(&[0xffu8; 32], 128).is_none());
        assert!(read_tch_parallel_stair(&[0xffu8; 32], 128).is_none());
        assert!(decode_entity("TCH_WALL", &[0u8; 32], None).is_none());
        assert!(decode_entity("TCH_DIMENSION2", &[0u8; 32], Some(0)).is_none());
        assert!(common_payload_start(&[], 0, acadrust::types::DxfVersion::AC1027).is_none());
        assert!(common_payload_start(&[0xffu8; 4], 8, acadrust::types::DxfVersion::AC1027).is_none());
        let bad_wall = TchWall {
            start: [0.0, 0.0, 0.0],
            end: [0.0, 0.0, 0.0],
            left: 100.0,
            right: 100.0,
            height: 3000.0,
        };
        assert!(tch_wall_outline(&bad_wall).is_empty());
    }

    #[test]
    fn t20_roof_stair_index_and_radius_dim_emit_outlines() {
        let (raw, s) = decode_b64(MOUNTROOF_B64);
        let roof_dec = decode_entity_with_stream(
            "TCH_MOUNTROOF",
            &raw,
            Some(0),
            Some((s, raw.len() as i64 * 8)),
        )
        .expect("mountroof entity");
        assert_eq!(roof_dec.points.len(), 4);
        assert!(roof_dec.points.iter().flatten().all(|v| v.is_finite()));
        assert!(crate::domains::tarch::outline(&roof_dec).is_some_and(|o| o.closed && o.points.len() == 4));

        let (raw, s) = decode_b64(RECTSTAIR_B64);
        let stair_dec = decode_entity_with_stream(
            "TCH_RECTSTAIR",
            &raw,
            Some(0),
            Some((s, raw.len() as i64 * 8)),
        )
        .expect("rectstair entity");
        assert_eq!(stair_dec.points.len(), 4);
        assert!(stair_dec.points[1][0] > stair_dec.points[0][0]);
        assert!(stair_dec.points[2][1] < stair_dec.points[0][1]);
        assert!(crate::domains::tarch::outline(&stair_dec).is_some_and(|o| o.closed && o.points.len() == 4));
        // 2-flight U-stair: 1 U-frame + 2*10 treads + 1 closed well rectangle = 22 polylines.
        assert_eq!(stair_dec.detail_polylines.len(), 22);
        assert_eq!(stair_dec.detail_polylines.iter().filter(|p| p.closed).count(), 1);
        let min_y_rect = stair_dec
            .detail_polylines
            .iter()
            .flat_map(|p| p.points.iter().map(|pt| pt[1]))
            .fold(f64::INFINITY, f64::min);
        assert!((min_y_rect - 25908.259329031127).abs() < 1e-4, "min_y={min_y_rect}");

        let (raw, s) = decode_b64(PARALLELSTAIR_B64);
        let pstair_dec = decode_entity_with_stream(
            "TCH_PARALLELSTAIR",
            &raw,
            Some(0),
            Some((s, raw.len() as i64 * 8)),
        )
        .expect("parallelstair entity");
        // 3-flight parallel stair: 1 U-frame + 3*10 treads + 2 closed well rectangles = 33 polylines.
        assert_eq!(pstair_dec.detail_polylines.len(), 33);
        assert_eq!(pstair_dec.detail_polylines.iter().filter(|p| p.closed).count(), 2);
        let min_y_par = pstair_dec
            .detail_polylines
            .iter()
            .flat_map(|p| p.points.iter().map(|pt| pt[1]))
            .fold(f64::INFINITY, f64::min);
        assert!((min_y_par - 32837.58532666).abs() < 1e-4, "min_y={min_y_par}");

        let (raw, s) = decode_b64(DRAWINGINDEX_B64);
        let idx_dec = decode_entity_with_stream(
            "TCH_DRAWINGINDEX",
            &raw,
            Some(0),
            Some((s, raw.len() as i64 * 8)),
        )
        .expect("drawingindex entity");
        assert!(crate::domains::tarch::outline(&idx_dec).is_some_and(|o| o.closed && o.points.len() == 64));

        let (raw, s) = decode_b64(RADIUSDIM_B64);
        let rad_dec = decode_entity_with_stream(
            "TCH_RADIUSDIM",
            &raw,
            Some(0),
            Some((s, raw.len() as i64 * 8)),
        )
        .expect("radiusdim entity");
        assert!(crate::domains::tarch::outline(&rad_dec).is_some_and(|o| !o.closed && o.points.len() == 2));
    }

    #[test]
    fn tch_text_rejects_extreme_and_subnormal_insertion_points() {
        let (base, s) = decode_b64(TEXT_B64);
        let overwrite_raw_f64 = |buf: &mut [u8], bit_off: usize, val: f64| {
            let bits = val.to_le_bytes();
            let byte_off = bit_off / 8;
            let shift = bit_off % 8;
            if shift == 0 {
                buf[byte_off..byte_off + 8].copy_from_slice(&bits);
                return;
            }
            for (k, &b) in bits.iter().enumerate() {
                let lo_mask = (1u8 << shift) - 1;
                buf[byte_off + k] = (buf[byte_off + k] & (0xffu8 << (8 - shift))) | (b >> shift);
                buf[byte_off + k + 1] =
                    (buf[byte_off + k + 1] & (0xffu8 >> shift)) | ((b & lo_mask) << (8 - shift));
            }
        };
        for bad in [8.09e67_f64, 5.37e229_f64, f64::from_bits(1), f64::INFINITY, f64::NAN] {
            let mut mutated = base.clone();
            overwrite_raw_f64(&mut mutated, 84, bad);
            let t = read_tch_text(&mutated, s, 0).expect("text body stays readable");
            assert_eq!(t.insertion_point, None, "must reject bad coord {bad:e}");
        }
        assert!(is_valid_coord(4.0e7));
        assert!(is_valid_coord(0.0));
        assert!(!is_valid_coord(f64::from_bits(1)));
        assert!(!is_valid_coord(8.09e67));
    }

    struct BW(Vec<u8>);
    impl BW {
        fn push_bits(&mut self, v: u64, n: usize) {
            for i in (0..n).rev() {
                self.0.push(((v >> i) & 1) as u8);
            }
        }
        fn push_bd(&mut self, v: f64) {
            if v == 0.0 {
                self.push_bits(2, 2);
            } else if v == 1.0 {
                self.push_bits(1, 2);
            } else {
                self.push_bits(0, 2);
                for b in v.to_le_bytes() {
                    self.push_bits(b as u64, 8);
                }
            }
        }
        fn push_utf16(&mut self, s: &str) {
            let units: Vec<u16> = s.encode_utf16().collect();
            if units.is_empty() {
                self.push_bits(2, 2);
            } else if units.len() <= 255 {
                self.push_bits(1, 2);
                self.push_bits(units.len() as u64, 8);
            } else {
                self.push_bits(0, 2);
                self.push_bits(units.len() as u64, 16);
            }
            for u in units {
                self.push_bits((u & 0xff) as u64, 8);
                self.push_bits((u >> 8) as u64, 8);
            }
        }
        fn into_bytes(self) -> Vec<u8> {
            let mut out = vec![0u8; self.0.len().div_ceil(8)];
            for (i, b) in self.0.into_iter().enumerate() {
                if b != 0 {
                    out[i / 8] |= 0x80 >> (i % 8);
                }
            }
            out
        }
    }

    #[test]
    fn t20_0c13_wall_and_text_decode_b570_and_preserve_flush_walls() {
        let enc = |raw: &str| -> String {
            raw.bytes()
                .map(|b| {
                    format!(
                        "{}{}",
                        char::from_u32((b / 26) as u32 + 0xda).unwrap(),
                        char::from_u32((b % 26) as u32 + 0xda).unwrap()
                    )
                })
                .collect()
        };
        let mut bw = BW(Vec::new());
        bw.push_bits(T20_0C13_WALL_HDR34, 34);
        bw.push_bd(242_786.837);
        bw.push_bd(0.0);
        bw.push_bd(660_501.291);
        bw.push_bd(242_786.837);
        bw.push_bd(0.0);
        bw.push_bd(664_001.29);
        let ss = bw.0.len() as i64;
        bw.push_utf16("{B57091A6-F071-40A1-90B5-CF05B09C431A}");
        bw.push_utf16(&enc("001000.0"));
        bw.push_utf16(&enc("0000.0"));
        bw.push_utf16(&enc("001"));
        bw.push_utf16("TDBXDATAMAP_BLOCK_BEGIN_");
        bw.push_utf16(BLOCK_END_MARKER);
        for _ in 0..4 {
            bw.push_utf16("0");
        }
        bw.push_utf16(&enc("0000.0"));
        bw.push_utf16(&enc("001000.0"));
        bw.push_utf16(&enc("0030000.0"));
        let end = bw.0.len() as i64;
        let raw = bw.into_bytes();
        let wall = decode_entity_with_stream("TCH_WALL", &raw, Some(0), Some((ss, end)))
            .expect("0c13 flush wall");
        assert_eq!(wall.start, Some([660_501.291, 242_786.837]));
        assert_eq!(wall.end, Some([664_001.29, 242_786.837]));
        assert_eq!(wall.thickness, Some(100.0));
        assert_eq!(wall.height, Some(3000.0));

        // 0c13 text: [y, z, x] -> [x=385854.766, y=466342.089] matches ground truth.
        let mut bt = BW(Vec::new());
        bt.push_bits(T20_0C13_TEXT_HDR34, 34);
        bt.push_bd(466_342.089);
        bt.push_bd(0.0);
        bt.push_bd(385_854.766);
        let tss = bt.0.len() as i64;
        bt.push_utf16("{B57091A6-F071-40A1-90B5-CF05B09C431A}");
        bt.push_utf16(&enc("001000.0"));
        bt.push_utf16("TDBXDATAMAP_BLOCK_BEGIN_");
        bt.push_utf16(BLOCK_END_MARKER);
        bt.push_utf16("{2143F26C-50DE-40D1-8DC1-33A8F24F5E74}");
        bt.push_utf16(&enc("0000"));
        bt.push_utf16("建施");
        bt.push_utf16(&enc("0050.0000000000000000"));
        let tend = bt.0.len() as i64;
        let traw = bt.into_bytes();
        let txt = decode_entity_with_stream("TCH_TEXT", &traw, Some(0), Some((tss, tend)))
            .expect("0c13 text");
        assert_eq!(txt.center, Some([385_854.766, 466_342.089]));
        assert_eq!(txt.label.as_deref(), Some("建施"));
        assert_eq!(txt.height, Some(500.0));

        // Negative: unknown GUID in 0c13 wall must fail cleanly instead of guessing K.
        let mut bad = BW(Vec::new());
        bad.push_bits(T20_0C13_WALL_HDR34, 34);
        bad.push_bd(1000.0);
        bad.push_bd(0.0);
        bad.push_bd(2000.0);
        bad.push_bd(1000.0);
        bad.push_bd(0.0);
        bad.push_bd(3000.0);
        let bss = bad.0.len() as i64;
        bad.push_utf16("{00000000-0000-0000-0000-000000000000}");
        let bend = bad.0.len() as i64;
        assert!(decode_entity_with_stream("TCH_WALL", &bad.into_bytes(), Some(0), Some((bss, bend))).is_none());

        // 0c13 MEP & column: TCH_COLUMN, TCH_PIPE, TCH_PIPEVALVE (0xc0 vs 0xb9), TCH_OPENING (0x304e0613).
        let mut bc = BW(Vec::new());
        bc.push_bits(T20_0C13_COLUMN_HDR34, 34);
        bc.push_bd(20_000.0);
        bc.push_bd(0.0);
        bc.push_bd(50_000.0);
        let css = bc.0.len() as i64;
        bc.push_utf16("{2940BED2-C5E2-469B-9F69-CCAFD2FBAEFD}");
        bc.push_utf16("TDBXDATAMAP_BLOCK_BEGIN_");
        bc.push_utf16(BLOCK_END_MARKER);
        bc.push_utf16("{2143F26C-50DE-40D1-8DC1-33A8F24F5E74}");
        bc.push_utf16("0");
        bc.push_utf16("3000.0000000000000000");
        let cend = bc.0.len() as i64;
        let col = decode_entity_with_stream("TCH_COLUMN", &bc.into_bytes(), Some(0), Some((css, cend)))
            .expect("0c13 column");
        assert_eq!(col.center, Some([50_000.0, 20_000.0]));
        assert_eq!(col.height, Some(3000.0));

        // 0c13 MEP, stair, vpipedim & column using exact 0xXX13 + tail16 == stream_start.
        let mut bp = BW(Vec::new());
        bp.push_bits(0x304d_0259, 34);
        bp.push_bits(0, 12);
        bp.push_bits(0x0213, 16);
        bp.push_bd(40_651.16);
        bp.push_bd(0.0);
        bp.push_bd(651_221.94);
        bp.push_bd(40_651.16);
        bp.push_bd(3000.0);
        bp.push_bd(651_221.94);
        bp.push_bd(40_651.16);
        bp.push_bd(1500.0);
        bp.push_bd(651_221.94);
        bp.push_bits(0x0413, 16);
        let pss = bp.0.len() as i64;
        bp.push_utf16("{B57091A6-F071-40A1-90B5-CF05B09C431A}");
        let pend = bp.0.len() as i64;
        let pipe = decode_entity_with_stream("TCH_PIPE", &bp.into_bytes(), Some(0), Some((pss, pend)))
            .expect("0c13 pipe");
        assert_eq!(pipe.start, Some([651_221.94, 40_651.16]));
        assert_eq!(pipe.properties.get("p1_z").and_then(|v| v.as_deref()), Some("3000.000"));

        // Negative: wrong tail16 in TCH_PIPE must be rejected.
        let mut bp_bad = BW(Vec::new());
        bp_bad.push_bits(0x304d_0259, 34);
        bp_bad.push_bits(0, 12);
        bp_bad.push_bits(0x0213, 16);
        bp_bad.push_bd(40_651.16);
        bp_bad.push_bd(0.0);
        bp_bad.push_bd(651_221.94);
        bp_bad.push_bd(40_651.16);
        bp_bad.push_bd(3000.0);
        bp_bad.push_bd(651_221.94);
        bp_bad.push_bd(40_651.16);
        bp_bad.push_bd(1500.0);
        bp_bad.push_bd(651_221.94);
        bp_bad.push_bits(0x0313, 16);
        let pbss = bp_bad.0.len() as i64;
        bp_bad.push_utf16("{B57091A6-F071-40A1-90B5-CF05B09C431A}");
        let pbend = bp_bad.0.len() as i64;
        assert!(decode_entity_with_stream("TCH_PIPE", &bp_bad.into_bytes(), Some(0), Some((pbss, pbend))).is_none());

        let mut bv = BW(Vec::new());
        bv.push_bits(0x304d_0240, 34);
        bv.push_bits(0, 22);
        bv.push_bits(0x0213, 16);
        bv.push_bd(240_238.59);
        bv.push_bd(0.0);
        bv.push_bd(1_322_572.9);
        bv.push_bd(0.0);
        bv.push_bd(0.0);
        bv.push_bd(1.0);
        bv.push_bits(0x0313, 16);
        let vss = bv.0.len() as i64;
        bv.push_utf16("{B57091A6-F071-40A1-90B5-CF05B09C431A}");
        let vend = bv.0.len() as i64;
        let valve = decode_entity_with_stream("TCH_PIPEVALVE", &bv.into_bytes(), Some(0), Some((vss, vend)))
            .expect("0c13 valve");
        assert_eq!(valve.center, Some([1_322_572.9, 240_238.59]));

        let mut bl = BW(Vec::new());
        bl.push_bits(0x304e_0413, 34);
        bl.push_bits(0x0313, 16);
        bl.push_bd(248_316.8);
        bl.push_bd(0.0);
        bl.push_bd(654_201.3);
        let lss = bl.0.len() as i64;
        bl.push_utf16("{B57091A6-F071-40A1-90B5-CF05B09C431A}");
        let lend = bl.0.len() as i64;
        let stair = decode_entity_with_stream("TCH_LINESTAIR", &bl.into_bytes(), Some(0), Some((lss, lend)))
            .expect("0c13 linestair");
        assert_eq!(stair.center, Some([654_201.3, 248_316.8]));

        let mut bvp = BW(Vec::new());
        bvp.push_bits(0x304d_09a8, 34);
        bvp.push_bits(0x0213, 16);
        bvp.push_bd(158_241.55);
        bvp.push_bd(3000.0);
        bvp.push_bd(895_394.58);
        bvp.push_bd(159_333.49);
        bvp.push_bd(3000.0);
        bvp.push_bd(895_394.76);
        bvp.push_bd(0.0);
        bvp.push_bd(0.0);
        bvp.push_bd(-1.0);
        let vpss = bvp.0.len() as i64;
        bvp.push_utf16("{B57091A6-F071-40A1-90B5-CF05B09C431A}");
        let vpend = bvp.0.len() as i64;
        let vp = decode_entity_with_stream("TCH_VPIPEDIM", &bvp.into_bytes(), Some(0), Some((vpss, vpend)))
            .expect("0c13 vpipedim");
        assert_eq!(vp.start, Some([895_394.58, 158_241.55]));
        assert_eq!(vp.end, Some([895_394.76, 159_333.49]));
    }

    #[test]
    fn t20_0c13_ext_five_classes_decode_and_reject_bad_tails() {
        let guid = "{B57091A6-F071-40A1-90B5-CF05B09C431A}";
        // 1. TCH_RUPTURE (exact 0x304e0213 + 4xRD(y0,x0,y1,x1))
        let mut br = BW(Vec::new());
        br.push_bits(T20_0C13_RUPTURE_HDR34, 34);
        for v in [-12_595_968.45_f64, -2_882_841.02, -12_595_489.61, -2_882_841.02] {
            for b in v.to_le_bytes() {
                br.push_bits(b as u64, 8);
            }
        }
        let rss = br.0.len() as i64;
        br.push_utf16(guid);
        let rend = br.0.len() as i64;
        let rup = decode_entity_with_stream("TCH_RUPTURE", &br.into_bytes(), Some(0), Some((rss, rend)))
            .expect("0c13 rupture");
        assert_eq!(rup.start, Some([-2_882_841.02, -12_595_968.45]));
        assert_eq!(rup.end, Some([-2_882_841.02, -12_595_489.61]));

        // Negative: extra trailing bit breaks stream_start match.
        let mut br_bad = BW(Vec::new());
        br_bad.push_bits(T20_0C13_RUPTURE_HDR34, 34);
        for v in [1.0_f64, 2.0, 3.0, 4.0] {
            for b in v.to_le_bytes() {
                br_bad.push_bits(b as u64, 8);
            }
        }
        br_bad.push_bits(0, 1);
        let rbss = br_bad.0.len() as i64;
        br_bad.push_utf16(guid);
        let rbend = br_bad.0.len() as i64;
        assert!(decode_entity_with_stream("TCH_RUPTURE", &br_bad.into_bytes(), Some(0), Some((rbss, rbend))).is_none());

        // 2. TCH_SHEET (0x0413 + BD3(y,z,x) == stream_start)
        let mut bs = BW(Vec::new());
        bs.push_bits(T20_0C13_TAG, 16);
        bs.push_bits(0, 2);
        bs.push_bits(0x0413, 16);
        bs.push_bd(-12_274_483.44);
        bs.push_bd(0.0);
        bs.push_bd(-2_849_636.36);
        let sss = bs.0.len() as i64;
        bs.push_utf16(guid);
        let send = bs.0.len() as i64;
        let sh = decode_entity_with_stream("TCH_SHEET", &bs.into_bytes(), Some(0), Some((sss, send)))
            .expect("0c13 sheet");
        assert_eq!(sh.center, Some([-2_849_636.36, -12_274_483.44]));

        // 3. TCH_DBHVACDUCT (0x0413 + 3xBD3 + tail30 0x10313aaa)
        let mut bd = BW(Vec::new());
        bd.push_bits(T20_0C13_TAG, 16);
        bd.push_bits(0, 2);
        bd.push_bits(0x0413, 16);
        for v in [-12_595_728.6_f64, -1360.0, -2_884_146.5, -12_595_728.6, -1360.0, -2_883_994.0, 0.0, 0.0, 1.0] {
            bd.push_bd(v);
        }
        bd.push_bits(T20_0C13_HVACDUCT_TAIL30, 30);
        let dss = bd.0.len() as i64;
        bd.push_utf16(guid);
        let dend = bd.0.len() as i64;
        let duct = decode_entity_with_stream("TCH_DBHVACDUCT", &bd.into_bytes(), Some(0), Some((dss, dend)))
            .expect("0c13 hvacduct");
        assert_eq!(duct.start, Some([-2_884_146.5, -12_595_728.6]));
        assert_eq!(duct.end, Some([-2_883_994.0, -12_595_728.6]));

        // Negative: wrong 30-bit tail in TCH_DBHVACDUCT rejected.
        let mut bd_bad = BW(Vec::new());
        bd_bad.push_bits(T20_0C13_TAG, 16);
        bd_bad.push_bits(0, 2);
        bd_bad.push_bits(0x0413, 16);
        for v in [10.0_f64, 0.0, 20.0, 30.0, 0.0, 40.0, 0.0, 0.0, 1.0] {
            bd_bad.push_bd(v);
        }
        bd_bad.push_bits(T20_0C13_HVACDUCT_TAIL30 ^ 1, 30);
        let dbss = bd_bad.0.len() as i64;
        bd_bad.push_utf16(guid);
        let dbend = bd_bad.0.len() as i64;
        assert!(decode_entity_with_stream("TCH_DBHVACDUCT", &bd_bad.into_bytes(), Some(0), Some((dbss, dbend))).is_none());

        // 4. TCH_DIMENSION2 (0x0213 + BD3 + rem % 128 == 0)
        let mut bdim = BW(Vec::new());
        bdim.push_bits(T20_0C13_TAG, 16);
        bdim.push_bits(0, 2);
        bdim.push_bits(0x0213, 16);
        bdim.push_bd(-24_552.8);
        bdim.push_bd(0.0);
        bdim.push_bd(33_607.9);
        for _ in 0..128 {
            bdim.push_bits(0, 1);
        }
        let dimss = bdim.0.len() as i64;
        bdim.push_utf16(guid);
        let dimend = bdim.0.len() as i64;
        let dim = decode_entity_with_stream("TCH_DIMENSION2", &bdim.into_bytes(), Some(0), Some((dimss, dimend)))
            .expect("0c13 dimension2");
        assert_eq!(dim.center, Some([33_607.9, -24_552.8]));

        // Negative: non-multiple-of-128 remainder rejected.
        let mut bdim_bad = BW(Vec::new());
        bdim_bad.push_bits(T20_0C13_TAG, 16);
        bdim_bad.push_bits(0, 2);
        bdim_bad.push_bits(0x0213, 16);
        bdim_bad.push_bd(10.0);
        bdim_bad.push_bd(0.0);
        bdim_bad.push_bd(20.0);
        for _ in 0..64 {
            bdim_bad.push_bits(0, 1);
        }
        let dimbss = bdim_bad.0.len() as i64;
        bdim_bad.push_utf16(guid);
        let dimbend = bdim_bad.0.len() as i64;
        assert!(decode_entity_with_stream("TCH_DIMENSION2", &bdim_bad.into_bytes(), Some(0), Some((dimbss, dimbend))).is_none());

        // 5a. TCH_MULTILEADER Form A (k*RD2 + 12-bit tail)
        let mut bml = BW(Vec::new());
        bml.push_bits(T20_0C13_TAG, 16);
        bml.push_bits(0, 2);
        bml.push_bits(0x0713, 16);
        for v in [15_009.8_f64, -3_239.7, 15_009.8, -2_200.0] {
            for b in v.to_le_bytes() {
                bml.push_bits(b as u64, 8);
            }
        }
        bml.push_bits(0b1010_1010_1010, 12);
        let mlss = bml.0.len() as i64;
        bml.push_utf16(guid);
        let mlend = bml.0.len() as i64;
        let ml = decode_entity_with_stream("TCH_MULTILEADER", &bml.into_bytes(), Some(0), Some((mlss, mlend)))
            .expect("0c13 multileader form A");
        assert_eq!(ml.points, vec![[-3_239.7, 15_009.8], [-2_200.0, 15_009.8]]);

        // 5b. TCH_MULTILEADER Form B (k*RD2 + 2*BD3)
        let mut bmlb = BW(Vec::new());
        bmlb.push_bits(T20_0C13_TAG, 16);
        bmlb.push_bits(0, 2);
        bmlb.push_bits(0x0713, 16);
        for v in [-1_008_032.8_f64, -205_720.6, -1_008_710.9, -205_720.6] {
            for b in v.to_le_bytes() {
                bmlb.push_bits(b as u64, 8);
            }
        }
        for _ in 0..2 {
            bmlb.push_bd(-1_977_787.55);
            bmlb.push_bd(0.0);
            bmlb.push_bd(491_642.46);
        }
        let mlbss = bmlb.0.len() as i64;
        bmlb.push_utf16(guid);
        let mlbend = bmlb.0.len() as i64;
        let mlb = decode_entity_with_stream("TCH_MULTILEADER", &bmlb.into_bytes(), Some(0), Some((mlbss, mlbend)))
            .expect("0c13 multileader form B");
        assert_eq!(mlb.points, vec![[-205_720.6, -1_008_032.8], [-205_720.6, -1_008_710.9]]);
        assert_eq!(mlb.properties.get("anchor_a").and_then(|v| v.as_deref()), Some("491642.460,-1977787.550,0.000"));

        // 5c. Regression: non-0xaaa BD3 anchors whose raw bytes happen to parse as tiny normal
        // IEEE-754 floats (like real `TCH_MULTILEADER` spikes to `(0, 0)`) must decode as Form B,
        // never as extra `RD2` vertices.
        let mut bml_spike = BW(Vec::new());
        bml_spike.push_bits(T20_0C13_TAG, 16);
        bml_spike.push_bits(0, 2);
        bml_spike.push_bits(0x0713, 16);
        for v in [247_237.79135016515_f64, -1_311_786.9861288883, 247_237.79135016515, -1_311_786.9861288883] {
            for b in v.to_le_bytes() {
                bml_spike.push_bits(b as u64, 8);
            }
        }
        for _ in 0..2 {
            bml_spike.push_bd(-3.0);
            bml_spike.push_bd(0.0);
            bml_spike.push_bd(9_270.36);
        }
        let mlsss = bml_spike.0.len() as i64;
        bml_spike.push_utf16(guid);
        let mlssend = bml_spike.0.len() as i64;
        let mls = decode_entity_with_stream("TCH_MULTILEADER", &bml_spike.into_bytes(), Some(0), Some((mlsss, mlssend)))
            .expect("0c13 multileader non-0xaaa bd3");
        assert_eq!(mls.decoded_from, "tch_0c13_multileader_bd3");
        assert_eq!(mls.points.len(), 2);
        assert_eq!(mls.points[0], [-1_311_786.9861288883, 247_237.79135016515]);
        assert_eq!(mls.properties.get("anchor_a").and_then(|v| v.as_deref()), Some("9270.360,-3.000,0.000"));
    }

    #[test]
    fn t20_0c13_sheet_decodes_grid_merged_cells_and_caret_text() {
        let enc_0c13 = |s: &str| -> String {
            let bytes = s.as_bytes();
            let mut full = Vec::with_capacity(bytes.len() + 2);
            full.extend_from_slice(b"12");
            full.push(bytes[0]);
            full.push(b'7');
            full.extend_from_slice(&bytes[1..]);
            let mut out = String::with_capacity(full.len() * 2);
            for b in full {
                out.push(char::from_u32(u32::from(b / 26) + 0xda).expect("hi"));
                out.push(char::from_u32(u32::from(b % 26) + 0xda).expect("lo"));
            }
            out
        };
        let guid = "{B57091A6-F071-40A1-90B5-CF05B09C431A}";
        let mut bw = BW(Vec::new());
        bw.push_bits(T20_0C13_TAG, 16);
        bw.push_bits(0, 2);
        bw.push_bits(0x0413, 16);
        bw.push_bd(5000.0);
        bw.push_bd(0.0);
        bw.push_bd(1000.0);
        let ss = bw.0.len() as i64;
        bw.push_utf16(guid);
        for n in ["100.0", "0.0", "0"] {
            bw.push_utf16(&enc_0c13(n));
        }
        bw.push_utf16("TDBXDATAMAP_BLOCK_BEGIN_");
        bw.push_utf16(BLOCK_END_MARKER);
        bw.push_utf16("{209943AA-4212-4AFA-BB0C-AB88470D5E81}");
        for n in [
            "0", "127", "1", "2", "0", "1", "0.4", "5.0", "0",
            "1", "0", "0.2", "1", "0", "0.0", "1", "0", "0.0", "0",
            "4", "10.0", "2", "0", "127", "0", "1", "0", "1", "0.4", "5.0", "0",
        ] {
            bw.push_utf16(&enc_0c13(n));
        }
        bw.push_utf16("T");
        bw.push_utf16(&enc_0c13("1"));
        bw.push_utf16(&enc_0c13("2"));
        for cw in ["20.0", "30.0"] {
            for n in ["0", "0", "2", "1", cw] {
                bw.push_utf16(&enc_0c13(n));
            }
        }
        bw.push_utf16(&enc_0c13("2"));
        for n in ["2", "4", "10.0", "0", "2", "4", "12.0", "0"] {
            bw.push_utf16(&enc_0c13(n));
        }
        // 1 merged header spanning row 0 cols 0..1 with c1 = 0x23 (0x01|0x02|0x20 cell_ht=4.0)
        for n in ["1", "0", "35", "0", "2", "4.0", "0"] {
            bw.push_utf16(&enc_0c13(n));
        }
        bw.push_utf16("1000m^U3^U/h");
        for n in ["0", "0", "0", "1", "1", "1", "0", "0", "0"] {
            bw.push_utf16(&enc_0c13(n));
        }
        bw.push_utf16("A");
        for n in ["0", "0", "0"] {
            bw.push_utf16(&enc_0c13(n));
        }
        bw.push_utf16("B");
        for n in ["10.0", "1", "0.0", "2"] {
            bw.push_utf16(&enc_0c13(n));
        }
        let end = bw.0.len() as i64;
        let dec = decode_entity_with_stream("TCH_SHEET", &bw.into_bytes(), Some(0), Some((ss, end)))
            .expect("0c13 full sheet");
        assert_eq!(dec.decoded_from, "tch_0c13_sheet_table");
        assert_eq!(dec.label.as_deref(), Some("T"));
        assert_eq!(dec.text_items, vec!["1000m³/h", "A", "B"]);
        assert_eq!(dec.properties.get("rows").and_then(|v| v.as_deref()), Some("2"));
        assert_eq!(dec.properties.get("cols").and_then(|v| v.as_deref()), Some("2"));
        assert!(!dec.detail_polylines.is_empty());
        assert_eq!(dec.extra_texts.len(), 4);
    }

    #[test]
    fn opening_usage_rejects_keyed_0c13_ciphertext_and_property_labels() {
        let key_f3: u32 = 0x00f3;
        let cipher_100 = "õóôĊôĊôĊôĉôĉôćôĉôĉôĉ";
        assert!(!is_content_string(cipher_100, Some(key_f3)));
        assert!(is_content_string("MC2924", Some(key_f3)));
        assert!(is_content_string("普通门", Some(key_f3)));

        let mut bw = BW(Vec::new());
        bw.push_utf16("PropertyLabel");
        bw.push_utf16(BLOCK_END_MARKER);
        bw.push_utf16("{2143F26C-50DE-40D1-8DC1-33A8F24F5E74}");
        bw.push_utf16(cipher_100);
        bw.push_utf16("MC2924");
        bw.push_utf16(cipher_100);
        let raw = bw.into_bytes();
        assert_eq!(
            find_opening_usage_after_block_end(&raw, 0, key_f3).as_deref(),
            Some("MC2924")
        );

        let mut no_end = BW(Vec::new());
        no_end.push_utf16("PropertyLabel");
        no_end.push_utf16(cipher_100);
        assert_eq!(find_opening_usage_after_block_end(&no_end.into_bytes(), 0, key_f3), None);
    }

    #[test]
    fn t20_0c13_elevation_e0413_reads_xy_at_offset_50_and_rejects_bad_hdr() {
        let enc_0c13 = |s: &str| -> String {
            let bytes = s.as_bytes();
            let mut full = Vec::with_capacity(bytes.len() + 2);
            full.extend_from_slice(b"12");
            full.push(bytes[0]);
            full.push(b'7');
            full.extend_from_slice(&bytes[1..]);
            let mut out = String::with_capacity(full.len() * 2);
            for b in full {
                out.push(char::from_u32(u32::from(b / 26) + 0xda).expect("hi"));
                out.push(char::from_u32(u32::from(b % 26) + 0xda).expect("lo"));
            }
            out
        };
        let build = |hdr34: u64, y: f64, x: f64| {
            let mut bw = BW(Vec::new());
            bw.push_bits(hdr34, 34);
            bw.push_bits(0, 16); // offset 34..50
            for v in [y, x] {
                for b in v.to_le_bytes() {
                    bw.push_bits(u64::from(b), 8);
                }
            }
            let ss = bw.0.len() as i64;
            bw.push_utf16(T20_0C13_GUID);
            for _ in 0..7 {
                bw.push_utf16(&enc_0c13("0"));
            }
            bw.push_utf16(&enc_0c13("1.0"));
            (bw.into_bytes(), ss)
        };
        let (raw, ss) = build(T20_0C13_ELEV_E0413_HDR34, -530_882.901, 6_511_050.934);
        let elev = read_tch_elevation(&raw, ss, 0).expect("0x304e0413 elevation");
        assert!((elev.position[0] - 6_511_050.934).abs() < 1e-6);
        assert!((elev.position[1] - (-530_882.901)).abs() < 1e-6);

        let (bad, bad_ss) = build(T20_0C13_ELEV_E0413_HDR34 ^ (1 << 16), -530_882.901, 6_511_050.934);
        assert!(read_tch_elevation(&bad, bad_ss, 0).is_none());
    }

    #[test]
    fn t20_0c13_sheet_supports_0x57_0x7f_style_masks_and_mixed_outer_default_key() {
        let enc_key = |s: &str, key: u32, xor: u8| -> String {
            let bytes = s.as_bytes();
            let mut full = Vec::with_capacity(bytes.len() + 2);
            full.extend_from_slice(b"12");
            full.push(bytes[0]);
            full.push(b'7');
            full.extend_from_slice(&bytes[1..]);
            let mut out = String::with_capacity(full.len() * 2);
            for b in full {
                let enc = b ^ xor;
                out.push(char::from_u32(u32::from(enc / 26) + key).expect("hi"));
                out.push(char::from_u32(u32::from(enc % 26) + key).expect("lo"));
            }
            out
        };
        let outer_guid = "{7370C43E-0E2F-41DD-800B-E11C788E3C8E}";
        let (ok_k, ok_x) = lookup_0c13_key(outer_guid).expect("outer key");
        let (ik_k, ik_x) = lookup_0c13_key(T20_0C13_GUID).expect("default key");
        let build = |use_bad_inner: bool| {
            let (in_k, in_x) = if use_bad_inner { (0x00f3, 0) } else { (ik_k, ik_x) };
            let mut bw = BW(Vec::new());
            bw.push_bits(T20_0C13_TAG, 16);
            bw.push_bits(0, 2);
            bw.push_bits(0x0413, 16);
            bw.push_bd(1000.0);
            bw.push_bd(0.0);
            bw.push_bd(2000.0);
            let ss = bw.0.len() as i64;
            bw.push_utf16(outer_guid);
            for n in ["100.0", "0.0", "0"] {
                bw.push_utf16(&enc_key(n, ok_k, ok_x));
            }
            bw.push_utf16("TDBXDATAMAP_BLOCK_BEGIN_");
            bw.push_utf16(BLOCK_END_MARKER);
            bw.push_utf16("{209943AA-4212-4AFA-BB0C-AB88470D5E81}");
            bw.push_utf16(&enc_key("0", ok_k, ok_x)); // a0 uses outer key
            for n in [
                "127", "1", "2", "0", "1", "0.4", "4.5", "0",
                "1", "0", "0.2", "1", "0", "0.0", "1", "0", "0.0", "0",
                "4", "7.0", "2", "0", "127", "0", "1", "0", "1", "0.4", "5.0", "0",
            ] {
                bw.push_utf16(&enc_key(n, in_k, in_x));
            }
            bw.push_utf16("M");
            bw.push_utf16(&enc_key("1", in_k, in_x)); // f2
            bw.push_utf16(&enc_key("2", ok_k, ok_x)); // n_cols (outer key)
            // col 0: mask = 0x57 (87), 4 payload fields + fb=0 + x2,x1,cw
            for n in ["87", "1", "1", "1", "4.5", "0", "2", "1", "30.0"] {
                bw.push_utf16(&enc_key(n, in_k, in_x));
            }
            // col 1: mask = 0x7f (127), 6 payload fields + fb=0 + x2,x1,cw
            for n in ["127", "0", "0", "0", "1", "0.4", "3.5", "0", "2", "1", "20.0"] {
                bw.push_utf16(&enc_key(n, in_k, in_x));
            }
            bw.push_utf16(&enc_key("2", ok_k, ok_x)); // n_rows (outer key)
            for n in ["2", "4", "10.0", "0", "2", "4", "10.0", "0"] {
                bw.push_utf16(&enc_key(n, in_k, in_x));
            }
            bw.push_utf16(&enc_key("0", ok_k, ok_x)); // n_merged (outer key)
            // cell (0,0): c1=0x04 (0 payload fields)
            for n in ["0", "4", "0"] {
                bw.push_utf16(&enc_key(n, in_k, in_x));
            }
            bw.push_utf16("C00");
            // cell (0,1): c1=0x50 (80 = 0x40|0x10), cell_ht=4.0
            for n in ["0", "80", "0", "4.0", "0"] {
                bw.push_utf16(&enc_key(n, in_k, in_x));
            }
            bw.push_utf16("C01");
            // cell (1,0): c1=0x7f (127), wf=0.4, cell_ht=3.5
            for n in ["0", "127", "1", "2", "0", "1", "0.4", "3.5", "0"] {
                bw.push_utf16(&enc_key(n, in_k, in_x));
            }
            bw.push_utf16("C10");
            // cell (1,1): c1=0x23 (35 = 0x01|0x02|0x20), wf=1.0 (NOT cell_ht)
            for n in ["0", "35", "0", "2", "1.0", "0"] {
                bw.push_utf16(&enc_key(n, in_k, in_x));
            }
            bw.push_utf16("C11");
            for n in ["13.5", "1", "0.0", "2"] {
                bw.push_utf16(&enc_key(n, ok_k, ok_x));
            }
            let end = bw.0.len() as i64;
            (bw.into_bytes(), ss, end)
        };
        let (raw, ss, end) = build(false);
        let dec = decode_entity_with_stream("TCH_SHEET", &raw, Some(0), Some((ss, end)))
            .expect("mixed-key masked sheet");
        assert_eq!(dec.decoded_from, "tch_0c13_sheet_table");
        assert_eq!(dec.label.as_deref(), Some("M"));
        assert_eq!(dec.text_items, vec!["C00", "C01", "C10", "C11"]);
        // Verify bit 0x40 sets cell text height (scaled by object_scale=100), while 0x20 does not.
        let c01 = dec.extra_texts.iter().find(|t| t.text == "C01").expect("C01");
        let c10 = dec.extra_texts.iter().find(|t| t.text == "C10").expect("C10");
        let c11 = dec.extra_texts.iter().find(|t| t.text == "C11").expect("C11");
        assert!((c01.height - 400.0).abs() < 1e-6);
        assert!((c10.height - 350.0).abs() < 1e-6);
        assert!((c11.height - 450.0).abs() < 1e-6);

        // Negative: arbitrary third key in inner sub-object must be rejected (no key guessing).
        let (bad_raw, bss, bend) = build(true);
        let bad = decode_entity_with_stream("TCH_SHEET", &bad_raw, Some(0), Some((bss, bend)))
            .expect("falls back to anchor-only tch_0c13_sheet");
        assert_eq!(bad.decoded_from, "tch_0c13_sheet");
    }

    #[test]
    fn t20_0c13_dimension2_decodes_full_chain_and_degrades_on_invalid_stream() {
        let enc_0c13 = |s: &str| -> String {
            let bytes = s.as_bytes();
            let mut full = Vec::with_capacity(bytes.len() + 2);
            full.extend_from_slice(b"12");
            full.push(bytes[0]);
            full.push(b'7');
            full.extend_from_slice(&bytes[1..]);
            let mut out = String::with_capacity(full.len() * 2);
            for b in full {
                out.push(char::from_u32(u32::from(b / 26) + 0xda).expect("hi"));
                out.push(char::from_u32(u32::from(b % 26) + 0xda).expect("lo"));
            }
            out
        };
        let build = |scale: &str, kind: &str, seg0: &str, include_end: bool| {
            let mut bw = BW(Vec::new());
            bw.push_bits(T20_0C13_TAG, 16);
            bw.push_bits(0, 2);
            bw.push_bits(0x0213, 16);
            bw.push_bd(-347_577.54);
            bw.push_bd(0.0);
            bw.push_bd(6_486_485.64);
            let ss = bw.0.len() as i64;
            bw.push_utf16(crate::domains::tarch_binary::T20_0C13_GUID);
            bw.push_utf16(&enc_0c13(scale));
            bw.push_utf16(&enc_0c13("0.0"));
            bw.push_utf16(&enc_0c13("0"));
            bw.push_utf16("TDBXDATAMAP_BLOCK_BEGIN_");
            if include_end {
                bw.push_utf16(BLOCK_END_MARKER);
            }
            bw.push_utf16("{2143F26C-50DE-40D1-8DC1-33A8F24F5E74}");
            bw.push_utf16(&enc_0c13(kind));
            bw.push_utf16(&enc_0c13("4.71238898038469"));
            bw.push_utf16(&enc_0c13("-5.254"));
            bw.push_utf16(&enc_0c13("3"));
            for s in [seg0, "160.0", "3240.0"] {
                bw.push_utf16(&enc_0c13(s));
            }
            bw.push_utf16(&enc_0c13("0"));
            let end = bw.0.len() as i64;
            (bw.into_bytes(), ss, end)
        };

        let (raw, ss, end) = build("100.0", "0", "100.0", true);
        let dec = decode_entity_with_stream("TCH_DIMENSION2", &raw, Some(0), Some((ss, end)))
            .expect("0c13 dim2");
        assert_eq!(dec.decoded_from, "tch_0c13_dimension2");
        assert_eq!(dec.start, Some([6_486_485.64, -347_577.54]));
        assert_eq!(dec.object_scale, Some(100.0));
        assert_eq!(dec.object_scale_source.as_deref(), Some("stream_object_scale"));
        assert_eq!(dec.measurements, vec![100.0, 160.0, 3240.0]);
        assert!((dec.dimline_offset.expect("offset") - (-525.4)).abs() < 1e-6);
        assert!((dec.height.expect("height") - 300.0).abs() < 1e-6);
        let chain = dec.dimension_chain().expect("renderable chain");
        assert_eq!(chain.dimline.len(), 4);
        assert!((chain.dimline[0][0] - (6_486_485.64 - 525.4)).abs() < 1e-4);
        assert!((chain.dimline[3][1] - (-347_577.54 - 3500.0)).abs() < 1e-4);
        assert_eq!(chain.labels.len(), 3);

        // Negative guards: unknown kind, non-positive scale, negative segment, missing block end
        // all degrade cleanly to anchor-only instead of fabricating geometry.
        for (sc, kd, sg, has_end) in [
            ("100.0", "1", "100.0", true),
            ("0.0", "0", "100.0", true),
            ("100.0", "0", "-50.0", true),
            ("100.0", "0", "100.0", false),
        ] {
            let (bad_raw, bss, bend) = build(sc, kd, sg, has_end);
            let bad = decode_entity_with_stream("TCH_DIMENSION2", &bad_raw, Some(0), Some((bss, bend)))
                .expect("anchor-only fallback");
            assert!(bad.measurements.is_empty());
            assert!(bad.dimline_offset.is_none());
            assert!(bad.dimension_chain().is_none());
        }
    }

    #[test]
    fn t20_0c13_multileader_decodes_landing_and_dual_labels_and_fails_closed() {
        let enc_0c13 = |s: &str| -> String {
            let bytes = s.as_bytes();
            let mut full = Vec::with_capacity(bytes.len() + 2);
            full.extend_from_slice(b"12");
            full.push(bytes[0]);
            full.push(b'7');
            full.extend_from_slice(&bytes[1..]);
            let mut out = String::with_capacity(full.len() * 2);
            for b in full {
                out.push(char::from_u32(u32::from(b / 26) + 0xda).expect("hi"));
                out.push(char::from_u32(u32::from(b % 26) + 0xda).expect("lo"));
            }
            out
        };
        let build = |landing: &str, f7: &str, top: &str, bot: &str| {
            let mut bw = BW(Vec::new());
            bw.push_bits(T20_0C13_TAG, 16);
            bw.push_bits(0, 2);
            bw.push_bits(0x0713, 16);
            for v in [-543_251.16_f64, 6_514_586.92, -542_276.07, 6_513_002.40] {
                for b in v.to_le_bytes() {
                    bw.push_bits(u64::from(b), 8);
                }
            }
            bw.push_bits(T20_0C13_MLEADER_ZERO_BD3_TAIL12, 12);
            let ss = bw.0.len() as i64;
            bw.push_utf16(crate::domains::tarch_binary::T20_0C13_GUID);
            bw.push_utf16(&enc_0c13("100.0"));
            bw.push_utf16(&enc_0c13("0.0"));
            bw.push_utf16(&enc_0c13("0"));
            bw.push_utf16("TDBXDATAMAP_BLOCK_BEGIN_");
            bw.push_utf16(BLOCK_END_MARKER);
            bw.push_utf16("{2143F26C-50DE-40D1-8DC1-33A8F24F5E74}");
            bw.push_utf16(&enc_0c13("0"));
            bw.push_utf16(&enc_0c13("3.5"));
            bw.push_utf16(&enc_0c13("0.0"));
            bw.push_utf16(&enc_0c13("7"));
            bw.push_utf16(&enc_0c13("0"));
            bw.push_utf16(&enc_0c13(landing));
            bw.push_utf16(&enc_0c13(f7));
            bw.push_utf16(top);
            bw.push_utf16(bot);
            let end = bw.0.len() as i64;
            (bw.into_bytes(), ss, end)
        };

        // Positive right landing + dual labels (verifies %%C normalization and exact 0.2*h baseline offset)
        let (raw, ss, end) = build("41.4662", "0", "TOP", "%%C114x3.5");
        let dec = decode_entity_with_stream("TCH_MULTILEADER", &raw, Some(0), Some((ss, end)))
            .expect("0c13 multileader");
        assert_eq!(dec.label, None);
        assert_eq!(dec.text_items, vec!["TOP", "%%C114x3.5"]);
        assert_eq!(dec.detail_polylines.len(), 2);
        assert!((dec.detail_polylines[1].points[1][0] - (6_514_586.92 + 4146.62)).abs() < 1e-4);
        assert_eq!(dec.extra_texts.len(), 2);
        assert!((dec.extra_texts[0].height - 350.0).abs() < 1e-6);
        assert!((dec.extra_texts[0].anchor[1] - (-543_251.16 + 70.0)).abs() < 1e-6);
        assert!((dec.extra_texts[1].anchor[1] - (-543_251.16 - 70.0)).abs() < 1e-6);

        // Negative left landing extends left
        let (lraw, lss, lend) = build("-21.2377", "0", "LEFT", "");
        let ldec = decode_entity_with_stream("TCH_MULTILEADER", &lraw, Some(0), Some((lss, lend)))
            .expect("left landing");
        assert!((ldec.detail_polylines[1].points[1][0] - (6_514_586.92 - 2123.77)).abs() < 1e-4);
        assert_eq!(ldec.extra_texts.len(), 1);

        // Negative guard: non-zero sentinel f7 fails closed to shaft-only geometry.
        let (bad_raw, bss, bend) = build("20.0", "1", "BAD", "");
        let bad = decode_entity_with_stream("TCH_MULTILEADER", &bad_raw, Some(0), Some((bss, bend)))
            .expect("shaft-only fallback");
        assert!(bad.detail_polylines.is_empty());
        assert!(bad.extra_texts.is_empty());
        assert!(bad.text_items.is_empty());
    }

    fn enc_0c13_default(s: &str) -> String {
        let bytes = s.as_bytes();
        let mut full = Vec::with_capacity(bytes.len() + 2);
        full.extend_from_slice(b"12");
        full.push(bytes[0]);
        full.push(b'7');
        full.extend_from_slice(&bytes[1..]);
        let mut out = String::with_capacity(full.len() * 2);
        for b in full {
            out.push(char::from_u32(u32::from(b / 26) + 0xda).expect("hi"));
            out.push(char::from_u32(u32::from(b % 26) + 0xda).expect("lo"));
        }
        out
    }

    #[test]
    fn t20_0c13_rect_arrow_and_axis_label_decode_and_reject_bad_framing() {
        let push_f64 = |bw: &mut BW, v: f64| {
            for b in v.to_le_bytes() {
                bw.push_bits(u64::from(b), 8);
            }
        };

        // 1. TCH_RECT (center, width, height, rotation, outline reuse, bad tail6 rejected)
        let build_rect = |tail6: u64| {
            let mut bw = BW(Vec::new());
            bw.push_bits(T20_0C13_RECT_HDR34, 34);
            bw.push_bd(-339_956.04);
            bw.push_bd(0.0);
            bw.push_bd(6_501_367.83);
            bw.push_bits(tail6, 6);
            let ss = bw.0.len() as i64;
            bw.push_utf16(T20_0C13_GUID);
            bw.push_utf16(&enc_0c13_default("100.0"));
            bw.push_utf16("TDBXDATAMAP_BLOCK_BEGIN_");
            bw.push_utf16(BLOCK_END_MARKER);
            bw.push_utf16("{209943AA-4212-4AFA-BB0C-AB88470D5E81}");
            for n in ["0", "3", "1.5707963267948966", "300.0", "200.0", "0.0", "0"] {
                bw.push_utf16(&enc_0c13_default(n));
            }
            let end = bw.0.len() as i64;
            (bw.into_bytes(), ss, end)
        };
        let (r_raw, rss, rend) = build_rect(T20_0C13_RECT_TAIL6);
        let rect = decode_entity_with_stream("TCH_RECT", &r_raw, Some(0), Some((rss, rend)))
            .expect("0c13 rect");
        assert_eq!(rect.center, Some([6_501_367.83, -339_956.04]));
        assert_eq!(rect.width, Some(300.0));
        assert_eq!(rect.height, Some(200.0));
        assert!((rect.rotation_deg.expect("rot") - 90.0).abs() < 1e-6);
        assert!(crate::domains::tarch::renderable(&rect, 100.0, false).strokes.len() == 1);
        let (rb_raw, rbss, rbend) = build_rect(T20_0C13_RECT_TAIL6 ^ 1);
        assert!(decode_entity_with_stream("TCH_RECT", &rb_raw, Some(0), Some((rbss, rbend))).is_none());

        // 2. TCH_ARROW (both 0x304e0413 and 0x304e40e0 forms, bad rc rejected)
        let build_arrow = |alt: bool, rc: u64| {
            let mut bw = BW(Vec::new());
            if alt {
                bw.push_bits(T20_0C13_ARROW_ALT_HDR34, 34);
                bw.push_bits(T20_0C13_ARROW_ALT_PFX12, 12);
            } else {
                bw.push_bits(T20_0C13_ARROW_HDR34, 34);
            }
            bw.push_bits(T20_0C13_ARROW_TAG16, 16);
            bw.push_bd(0.0);
            bw.push_bd(0.0);
            bw.push_bd(0.0);
            bw.push_bits(rc, 8);
            bw.push_bits(1, 2);
            bw.push_bits(2, 8);
            for (x, y) in [(6_494_462.07, -552_768.32), (6_495_749.20, -552_768.32)] {
                push_f64(&mut bw, x);
                push_f64(&mut bw, y);
                bw.push_bd(0.0);
            }
            bw.push_bd(0.0);
            bw.push_bd(0.0);
            bw.push_bd(0.0);
            let ss = bw.0.len() as i64;
            bw.push_utf16(T20_0C13_GUID);
            bw.push_utf16(&enc_0c13_default("100.0"));
            bw.push_utf16("TDBXDATAMAP_BLOCK_BEGIN_");
            bw.push_utf16(BLOCK_END_MARKER);
            bw.push_utf16("{209943AA-4212-4AFA-BB0C-AB88470D5E81}");
            for n in ["0", "3.5", "0", "7", "2"] {
                bw.push_utf16(&enc_0c13_default(n));
            }
            bw.push_utf16("i=0.003");
            for n in ["0", "0", "0", "0", "0"] {
                bw.push_utf16(&enc_0c13_default(n));
            }
            let end = bw.0.len() as i64;
            (bw.into_bytes(), ss, end)
        };
        for alt in [false, true] {
            let (a_raw, ass, aend) = build_arrow(alt, 0);
            let arr = decode_entity_with_stream("TCH_ARROW", &a_raw, Some(0), Some((ass, aend)))
                .expect("0c13 arrow");
            assert_eq!(arr.detail_polylines.len(), 2);
            assert_eq!(arr.extra_texts.len(), 1);
            assert_eq!(arr.extra_texts[0].text, "i=0.003");
            assert!((arr.extra_texts[0].anchor[1] - (-552_768.32 + 70.0)).abs() < 1e-6);
            assert!(arr.label.is_none());
            assert_eq!(crate::domains::tarch::renderable(&arr, 100.0, false).texts.len(), 1);
        }
        let (ab_raw, abss, abend) = build_arrow(false, 1);
        assert!(decode_entity_with_stream("TCH_ARROW", &ab_raw, Some(0), Some((abss, abend))).is_none());

        // 3a. TCH_AXIS_LABEL multi-bubble 0x304d0141 (span 312 & 320, leader_len + 0x400 trim)
        let build_axis = |span320: bool, with_trim: bool, bad_hdr: bool| {
            let mut bw = BW(Vec::new());
            bw.push_bits(if bad_hdr { T20_0C13_AXIS_HDR34 ^ 1 } else { T20_0C13_AXIS_HDR34 }, 34);
            bw.push_bits(0, if span320 { 22 } else { 14 });
            bw.push_bits(T20_0C13_AXIS_MARKER8, 8);
            if with_trim {
                for v in [-659.1647106927121, 6_486_545.521225577, 16_640.835269622912, 6_486_545.521225577] {
                    push_f64(&mut bw, v);
                }
            } else {
                for v in [1590.835269622796, 6_485_568.029079821, 1590.835269622796, 6_564_445.521225577] {
                    push_f64(&mut bw, v);
                }
            }
            let ss = bw.0.len() as i64;
            bw.push_utf16(T20_0C13_GUID);
            bw.push_utf16(&enc_0c13_default("50.0"));
            bw.push_utf16("TDBXDATAMAP_BLOCK_BEGIN_");
            bw.push_utf16(BLOCK_END_MARKER);
            bw.push_utf16("{209943AA-4212-4AFA-BB0C-AB88470D5E81}");
            for n in ["0", "0.0", "2"] {
                bw.push_utf16(&enc_0c13_default(n));
            }
            if with_trim {
                bw.push_utf16(&enc_0c13_default("1024"));
                bw.push_utf16("1");
                bw.push_utf16(&enc_0c13_default("3300.0"));
                bw.push_utf16(&enc_0c13_default("1125.8466803613119"));
                bw.push_utf16(&enc_0c13_default("1024"));
                bw.push_utf16("2");
                bw.push_utf16(&enc_0c13_default("0.0"));
                bw.push_utf16(&enc_0c13_default("1125.8466803613119"));
                for n in ["0.0", "24.0", "24.0", "4.0", "7.0", "121.0"] {
                    bw.push_utf16(&enc_0c13_default(n));
                }
            } else {
                bw.push_utf16(&enc_0c13_default("517"));
                bw.push_utf16("1/0A");
                bw.push_utf16(&enc_0c13_default("-1800.0"));
                bw.push_utf16(&enc_0c13_default("4"));
                bw.push_utf16("A");
                bw.push_utf16(&enc_0c13_default("0.0"));
                for n in ["0.0", "32.0", "32.0", "4.0", "7.0", "101.0"] {
                    bw.push_utf16(&enc_0c13_default(n));
                }
            }
            let end = bw.0.len() as i64;
            (bw.into_bytes(), ss, end)
        };
        let (ax1_raw, ax1ss, ax1end) = build_axis(false, false, false);
        let ax1 = decode_entity_with_stream("TCH_AXIS_LABEL", &ax1_raw, Some(0), Some((ax1ss, ax1end)))
            .expect("0c13 axis 5FD91");
        assert_eq!(ax1.detail_polylines.len(), 2);
        assert_eq!(ax1.extra_texts.len(), 2);
        assert!((ax1.extra_texts[0].anchor[0] - 6_483_768.029079821).abs() < 1e-4);
        assert!((ax1.extra_texts[1].anchor[1] - 3390.835269622796).abs() < 1e-4);
        // Ensure tarch::renderable does not emit a duplicate circle on top of bubble 0.
        assert_eq!(crate::domains::tarch::renderable(&ax1, 50.0, false).strokes.len(), 2);

        let (ax2_raw, ax2ss, ax2end) = build_axis(true, true, false);
        let ax2 = decode_entity_with_stream("TCH_AXIS_LABEL", &ax2_raw, Some(0), Some((ax2ss, ax2end)))
            .expect("0c13 axis 5FD94 span320");
        assert!((ax2.extra_texts[0].anchor[1] - (-933.3180303314002)).abs() < 1e-4);
        assert!((ax2.extra_texts[1].anchor[0] - 6_489_845.521225577).abs() < 1e-4);

        let (axb_raw, axbss, axbend) = build_axis(false, false, true);
        assert!(decode_entity_with_stream("TCH_AXIS_LABEL", &axb_raw, Some(0), Some((axbss, axbend))).is_none());

        // 3b. TCH_AXIS_LABEL single-bubble 0x304e0762 (span 300)
        let mut bs = BW(Vec::new());
        bs.push_bits(T20_0C13_AXIS_SINGLE_HDR34, 34);
        bs.push_bits(0, 2);
        bs.push_bits(T20_0C13_AXIS_MARKER8, 8);
        for v in [85_858_018.46906003, 78_866_397.50768314, 85_819_680.13913627, 0.0] {
            push_f64(&mut bs, v);
        }
        let sss = bs.0.len() as i64;
        bs.push_utf16(T20_0C13_GUID);
        bs.push_utf16(&enc_0c13_default("100.0"));
        bs.push_utf16("TDBXDATAMAP_BLOCK_BEGIN_");
        bs.push_utf16(BLOCK_END_MARKER);
        bs.push_utf16("{209943AA-4212-4AFA-BB0C-AB88470D5E81}");
        for n in ["0", "0.0", "1", "128"] {
            bs.push_utf16(&enc_0c13_default(n));
        }
        bs.push_utf16("12");
        for n in ["0.0", "17.234765", "0.0", "17.234765", "40.0", "4.0", "7.0", "51.0"] {
            bs.push_utf16(&enc_0c13_default(n));
        }
        let send = bs.0.len() as i64;
        let single = decode_entity_with_stream("TCH_AXIS_LABEL", &bs.into_bytes(), Some(0), Some((sss, send)))
            .expect("0c13 axis single 0762");
        assert_eq!(single.detail_polylines.len(), 1);
        assert_eq!(single.extra_texts.len(), 1);
        assert_eq!(single.extra_texts[0].text, "12");
        assert!((single.extra_texts[0].anchor[1] - (85_819_680.13913627 - 400.0)).abs() < 1e-4);
        assert_eq!(crate::domains::tarch::renderable(&single, 100.0, false).strokes.len(), 1);
    }

    #[test]
    fn t20_0c13_hvacdim_decodes_s1_height_and_rotation_and_rejects_bad_tags() {
        let enc_0c13 = |s: &str| -> String {
            let bytes = s.as_bytes();
            let mut full = Vec::with_capacity(bytes.len() + 2);
            full.extend_from_slice(b"12");
            full.push(bytes[0]);
            full.push(b'7');
            full.extend_from_slice(&bytes[1..]);
            let mut out = String::with_capacity(full.len() * 2);
            for b in full {
                out.push(char::from_u32(u32::from(b / 26) + 0xda).expect("hi"));
                out.push(char::from_u32(u32::from(b % 26) + 0xda).expect("lo"));
            }
            out
        };
        let build = |hdr34: u64, tag: u64, rot: f64, s1: &str| {
            let mut bw = BW(Vec::new());
            bw.push_bits(hdr34, 34);
            for pt in [
                [6_492_440.81_f64, -336_844.56, 0.0],
                [6_492_815.81, -336_844.56, 0.0],
            ] {
                bw.push_bits(T20_0C13_HVACDIM_PT34_MARKER, 34);
                for v in pt {
                    bw.push_bd(v);
                }
            }
            bw.push_bits(T20_0C13_HVACDIM_REAL_TAG10, 10);
            bw.push_bd(3.5);
            bw.push_bits(tag, 10);
            bw.push_bd(rot);
            let ss = bw.0.len() as i64;
            bw.push_utf16(T20_0C13_GUID);
            bw.push_utf16(&enc_0c13("100.0"));
            bw.push_utf16(&enc_0c13("0.0"));
            bw.push_utf16(&enc_0c13("0"));
            bw.push_utf16("TDBXDATAMAP_BLOCK_BEGIN_");
            bw.push_utf16("S1");
            bw.push_utf16(s1);
            bw.push_utf16(BLOCK_END_MARKER);
            let end = bw.0.len() as i64;
            (bw.into_bytes(), ss, end)
        };

        let (raw, ss, end) = build(
            T20_0C13_HVACDIM_HDR34,
            T20_0C13_HVACDIM_REAL_TAG10,
            3.0 * std::f64::consts::FRAC_PI_2,
            "PF 200×120|||",
        );
        let dec = decode_entity_with_stream("TCH_HVACDIMENSION", &raw, Some(0), Some((ss, end)))
            .expect("0c13 hvacdim");
        assert_eq!(dec.decoded_from, "tch_0c13_hvacdim");
        assert_eq!(dec.label, None);
        assert_eq!(dec.text_items, vec!["PF 200×120"]);
        assert_eq!(dec.center, Some([6_492_440.81, -336_844.56]));
        assert_eq!(dec.height, Some(350.0));
        assert_eq!(dec.extra_texts.len(), 1);
        assert!((dec.extra_texts[0].rotation_rad - std::f64::consts::FRAC_PI_2).abs() < 1e-6);

        let (bad_hdr, bss, bend) = build(T20_0C13_HVACDIM_HDR34 ^ 1, T20_0C13_HVACDIM_REAL_TAG10, 0.0, "X|||");
        assert!(decode_entity_with_stream("TCH_HVACDIMENSION", &bad_hdr, Some(0), Some((bss, bend))).is_none());

        let (bad_tag, tss, tend) = build(T20_0C13_HVACDIM_HDR34, T20_0C13_HVACDIM_REAL_TAG10 ^ 1, 0.0, "X|||");
        assert!(decode_entity_with_stream("TCH_HVACDIMENSION", &bad_tag, Some(0), Some((tss, tend))).is_none());
    }

    #[test]
    fn decode_0c13_mtext_extracts_wrap_width_line_step_and_combined_rotation() {
        let build = |scale: &str, ang_ref: &str, text: &str, h: &str, rot_rel: &str, wrap_w: &str, gap: &str| {
            let mut bw = BW(Vec::new());
            bw.push_bits(0x304e_0413, 34);
            bw.push_bits(0x0413, 16);
            bw.push_bd(1000.0);
            bw.push_bd(2000.0);
            bw.push_bd(0.0);
            bw.push_bits(0x0213, 16);
            let ss = bw.0.len() as i64;
            bw.push_utf16(T20_0C13_GUID);
            bw.push_utf16(&enc_0c13_default(scale));
            bw.push_utf16(&enc_0c13_default(ang_ref));
            bw.push_utf16(&enc_0c13_default("0"));
            bw.push_utf16("TDBXDATAMAP_BLOCK_BEGIN_");
            bw.push_utf16(BLOCK_END_MARKER);
            bw.push_utf16(T20_0C13_GUID);
            bw.push_utf16(&enc_0c13_default("0"));
            bw.push_utf16(text);
            bw.push_utf16(&enc_0c13_default(h));
            bw.push_utf16(&enc_0c13_default(rot_rel));
            bw.push_utf16(&enc_0c13_default("10"));
            bw.push_utf16(&enc_0c13_default("0"));
            bw.push_utf16(&enc_0c13_default(wrap_w));
            bw.push_utf16(&enc_0c13_default(gap));
            let end = bw.0.len() as i64;
            (bw.into_bytes(), ss, end)
        };

        let (raw, ss, end) = build(
            "100",
            "0",
            "第一行\r\n第二行",
            "4.5",
            "0",
            "114",
            "2.475",
        );
        let dec = decode_entity_with_stream("TCH_MTEXT", &raw, Some(0), Some((ss, end)))
            .expect("0c13 mtext");
        assert_eq!(dec.decoded_from, "tch_0c13_mtext");
        assert_eq!(dec.width, Some(11400.0));
        assert_eq!(dec.height, Some(450.0));
        assert_eq!(dec.label.as_deref(), Some("第一行\n第二行"));
        assert_eq!(dec.extra_texts.len(), 1);
        let sp = &dec.extra_texts[0];
        assert_eq!(sp.align_y, 1.0);
        assert_eq!(sp.wrap_width, Some(11400.0));
        assert!((sp.line_step.unwrap() - 697.5).abs() < 1e-6);

        // strs[2] = pi/2 + post[4] = 3*pi/2 => 0 rad horizontal (matches T3).
        let (rraw, rss, rend) = build(
            "150",
            "1.5707963267948966",
            "DN50\r\n",
            "3.5",
            "4.71238898038469",
            "7.6",
            "0.49",
        );
        let rdec = decode_entity_with_stream("TCH_MTEXT", &rraw, Some(0), Some((rss, rend)))
            .expect("rotated cancelling to 0");
        assert_eq!(rdec.extra_texts[0].rotation_rad, 0.0);
        assert_eq!(rdec.rotation_deg, None);

        // Negative case: zero wrap_width returns None from decode_0c13_mtext.
        let (zraw, zss, zend) = build("100", "0", "X", "4.5", "0", "0", "2.475");
        let k = resolve_0c13_key(&zraw, zss, 0).expect("key");
        assert!(decode_0c13_mtext("TCH_MTEXT", &zraw, (zss, zend), 0, k).is_none());
    }

    #[test]
    fn decode_0c13_drawingname_centers_title_and_emits_scale_label_with_width_factor() {
        let build = |hdr: u64, title: &str, scale_label: &str, ht: &str, sht: &str, wf: &str| {
            let mut bw = BW(Vec::new());
            bw.push_bits(hdr, 34);
            bw.push_bits(0, 8);
            bw.push_bd(3000.0); // y
            bw.push_bd(0.0); // z
            bw.push_bd(10000.0); // x
            let ss = bw.0.len() as i64;
            // span == 176 required by read_text_pos_0c13
            assert_eq!(ss, 176);
            bw.push_utf16(T20_0C13_GUID);
            bw.push_utf16(&enc_0c13_default("100"));
            bw.push_utf16(&enc_0c13_default("0"));
            bw.push_utf16(&enc_0c13_default("0"));
            bw.push_utf16("TDBXDATAMAP_BLOCK_BEGIN_");
            bw.push_utf16(BLOCK_END_MARKER);
            bw.push_utf16(T20_0C13_GUID);
            bw.push_utf16(&enc_0c13_default("0"));
            bw.push_utf16(title);
            bw.push_utf16(scale_label);
            bw.push_utf16(&enc_0c13_default("0"));
            bw.push_utf16(&enc_0c13_default(ht));
            bw.push_utf16(&enc_0c13_default(sht));
            bw.push_utf16(&enc_0c13_default(wf));
            let end = bw.0.len() as i64;
            (bw.into_bytes(), ss, end)
        };

        let (raw, ss, end) = build(
            T20_0C13_DRAWINGNAME_HDR34,
            "地下一层平面图",
            "1:100",
            "10",
            "7",
            "0.7",
        );
        let dec = decode_entity_with_stream("TCH_DRAWINGNAME", &raw, Some(0), Some((ss, end)))
            .expect("0c13 drawingname");
        assert_eq!(dec.decoded_from, "tch_0c13_drawingname");
        assert_eq!(dec.label.as_deref(), Some("地下一层平面图"));
        assert_eq!(dec.properties.get("scale_label").and_then(|v| v.as_deref()), Some("1:100"));
        assert_eq!(dec.extra_texts.len(), 2);
        assert_eq!(dec.extra_texts[0].align_x, 0.5);
        assert_eq!(dec.extra_texts[0].width_factor, Some(0.7));
        assert!(dec.extra_texts[0].anchor[0] < 10000.0);
        assert_eq!(dec.extra_texts[1].text, "1:100");
        assert_eq!(dec.extra_texts[1].height, 700.0);
        assert_eq!(dec.extra_texts[1].width_factor, Some(0.7));
        assert!(dec.extra_texts[1].anchor[0] > dec.extra_texts[0].anchor[0]);

        // No scale label => single centered title span at exact anchor x.
        let (nraw, nss, nend) = build(T20_0C13_DRAWINGNAME_HDR34, "排烟参数示意图", "  ", "7", "5", "0.7");
        let ndec = decode_entity_with_stream("TCH_DRAWINGNAME", &nraw, Some(0), Some((nss, nend)))
            .expect("drawingname without scale");
        assert_eq!(ndec.extra_texts.len(), 1);
        assert_eq!(ndec.extra_texts[0].anchor, [10000.0, 3000.0]);

        // Negative: bad header falls back to None inside decode_0c13_drawingname.
        let (braw, bss, bend) = build(T20_0C13_DRAWINGNAME_HDR34 ^ 1, "X", "", "10", "7", "0.7");
        let k = resolve_0c13_key(&braw, bss, 0).expect("key");
        assert!(decode_0c13_drawingname("TCH_DRAWINGNAME", &braw, (bss, bend), 0, k).is_none());
    }

    #[test]
    fn decode_0c13_indexpointer_and_axis_stub_decode_exact_and_reject_bad_tail() {
        let build_idx = |hdr: u64, rem10: u64, land: &str| {
            let mut bw = BW(Vec::new());
            bw.push_bits(hdr, 34);
            bw.push_bits(0, 52);
            for v in [209_986.5_f64, 1_497_308.9, 210_883.3, 1_497_308.9] {
                for b in v.to_le_bytes() {
                    bw.push_bits(b as u64, 8);
                }
            }
            bw.push_bits(rem10, 10);
            let ss = bw.0.len() as i64;
            assert_eq!(ss, 352);
            bw.push_utf16(T20_0C13_GUID);
            bw.push_utf16(&enc_0c13_default("50.0"));
            bw.push_utf16("TDBXDATAMAP_BLOCK_BEGIN_");
            bw.push_utf16(BLOCK_END_MARKER);
            bw.push_utf16("{209943AA-4212-4AFA-BB0C-AB88470D5E81}");
            for n in ["0", "3.5", "0", "7.0", "0", "5.0", land, "281.0"] {
                bw.push_utf16(&enc_0c13_default(n));
            }
            for s in ["-", "55", "L13J8", "栏杆防攀滑措施"] {
                bw.push_utf16(s);
            }
            let end = bw.0.len() as i64;
            (bw.into_bytes(), ss, end)
        };

        let (iraw, iss, iend) = build_idx(T20_0C13_INDEX_0240_HDR34, T20_0C13_INDEX_REM10, "-20.67321599496063");
        let idx = decode_entity_with_stream("TCH_INDEXPOINTER", &iraw, Some(0), Some((iss, iend)))
            .expect("0c13 indexpointer");
        assert_eq!(idx.decoded_from, "tch_0c13_indexpointer");
        assert_eq!(idx.detail_polylines.len(), 3);
        assert_eq!(idx.extra_texts.len(), 4);
        assert!((idx.center.unwrap()[0] - 1_496_025.24).abs() < 0.05);
        assert_eq!(idx.text_items, vec!["-", "55", "L13J8", "栏杆防攀滑措施"]);
        // Verify no duplicate circle emitted by tarch::renderable.
        assert_eq!(crate::domains::tarch::renderable(&idx, 50.0, false).strokes.len(), 3);

        // Negative: bad rem10 fails closed.
        let (braw, bss, bend) = build_idx(T20_0C13_INDEX_0240_HDR34, 0x3ff, "-20.0");
        assert!(decode_entity_with_stream("TCH_INDEXPOINTER", &braw, Some(0), Some((bss, bend))).is_none());

        // TCH_AXIS_LABEL stub variant 0x304d0180 (span == 303, pre8 == 0x13).
        let mut bw2 = BW(Vec::new());
        bw2.push_bits(T20_0C13_AXIS_STUB_HDR34, 34);
        bw2.push_bits(0, 5);
        bw2.push_bits(T20_0C13_AXIS_MARKER8, 8);
        for v in [68_693.2_f64, 1_134_154.9, 62_453.2, 1_134_154.9] {
            for b in v.to_le_bytes() {
                bw2.push_bits(b as u64, 8);
            }
        }
        let ss2 = bw2.0.len() as i64;
        assert_eq!(ss2, 303);
        bw2.push_utf16(T20_0C13_GUID);
        bw2.push_utf16(&enc_0c13_default("50.0"));
        bw2.push_utf16("TDBXDATAMAP_BLOCK_BEGIN_");
        bw2.push_utf16(BLOCK_END_MARKER);
        bw2.push_utf16(T20_0C13_GUID);
        for n in ["0", "0.0", "1", "0"] {
            bw2.push_utf16(&enc_0c13_default(n));
        }
        bw2.push_utf16("");
        for n in ["0.0", "0.0", "24.0", "24.0", "4.0", "7.0", "101.0"] {
            bw2.push_utf16(&enc_0c13_default(n));
        }
        let send2 = bw2.0.len() as i64;
        let stub = decode_entity_with_stream("TCH_AXIS_LABEL", &bw2.into_bytes(), Some(0), Some((ss2, send2)))
            .expect("0c13 axis stub 0x304d0180");
        assert_eq!(stub.detail_polylines.len(), 1);
        assert_eq!(stub.start, Some([1_134_154.9, 68_693.2]));
        assert_eq!(stub.end, Some([1_134_154.9, 62_453.2]));
    }
}
