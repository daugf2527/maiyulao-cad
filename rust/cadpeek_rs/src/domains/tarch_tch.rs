//! Tianzheng (TCH_*) stream-reader primitives, ported from ACadSharp's Tangent
//! reader (PR #1310, `feat/tangent-entity-support`).
//!
//! A Tianzheng object's class-specific payload is a bit stream: a `BitShort`
//! string length followed by UTF-16LE units, ciphertext numbers decoded through
//! `TgDataEncrypt`, and a sparse property block delimited by
//! `TDBXDATAMAP_BLOCK_BEGIN_` / `TDBXDATAMAP_BLOCK_END_`. The helpers below are
//! the shared walking code (`TchStreamReader`, `TchFieldMap`, `TchDataMap`);
//! class-specific readers build on top of them.

use crate::domains::tarch_binary::{decode_cipher, is_ciphertext, TchBitReader};

/// XOR applied to ciphertext characters read in an object's own context
/// (`TgDataEncrypt.ObjectXor`).
pub const OBJECT_XOR: u8 = 0x0A;
/// Opening marker of the property block.
pub const BLOCK_BEGIN_MARKER: &str = "TDBXDATAMAP_BLOCK_BEGIN_";
/// Closing marker of the property block.
pub const BLOCK_END_MARKER: &str = "TDBXDATAMAP_BLOCK_END_";

/// A string in the stream: `BitShort` character count, then UTF-16LE units.
pub fn read_cipher_string(reader: &mut TchBitReader<'_>) -> Option<String> {
    let len = reader.read_bit_short()?;
    if len <= 0 {
        return Some(String::new());
    }
    if len > 4096 {
        return None;
    }
    let mut units = Vec::with_capacity(len as usize);
    for _ in 0..len {
        let lo = reader.read_bits(8)? as u16;
        let hi = reader.read_bits(8)? as u16;
        units.push(lo | (hi << 8));
    }
    Some(String::from_utf16_lossy(&units))
}

/// Read a double written as a ciphertext string, decoding with `xor`.
/// Returns NaN when the field cannot be read or decoded.
pub fn read_streamed_double(reader: &mut TchBitReader<'_>, xor: u8) -> f64 {
    let Some(cipher) = read_cipher_string(reader) else {
        return f64::NAN;
    };
    decode_cipher(&cipher, xor)
        .and_then(|text| text.trim().parse::<f64>().ok())
        .unwrap_or(f64::NAN)
}

/// Step over one string (length prefix + UTF-16LE units), clamped to the end.
pub fn skip_string(reader: &mut TchBitReader<'_>) {
    let Some(len) = reader.read_bit_short() else {
        return;
    };
    let next = reader.position + len * 16;
    reader.position = next.min(reader.length_bits());
}

/// Whether a decoded string is content rather than a marker, a class id, a
/// ciphertext scalar or a GUID.
pub fn is_content(value: &str) -> bool {
    value.len() > 1
        && !is_ciphertext(value)
        && !value.starts_with("TDBXDATAMAP")
        && !value.starts_with("T20")
        && !value.starts_with('{')
}

/// A coordinate read out of a payload is plausible when finite and below 1e8.
fn is_plausible(value: f64) -> bool {
    value.is_finite() && value.abs() < 1.0e8
}

/// Find a run of `count` points (each y, z, x as BitDoubles) that ends exactly
/// at `end_bit`. Returns `None` when nothing fits or when more than one run
/// fits (the end position then does not identify the run).
pub fn try_read_inline_path(payload: &[u8], count: usize, end_bit: i64) -> Option<Vec<[f64; 3]>> {
    try_read_inline_path_from(payload, count, end_bit, 16)
}

/// Same as [`try_read_inline_path`] but the scan starts at `min_start` (the
/// payload's own first bit, so common entity data before it is not searched).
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
    let mut found: Option<Vec<[f64; 3]>> = None;
    for start in min_start.max(0)..end_bit {
        let mut reader = TchBitReader::new(payload, start);
        let mut points = Vec::with_capacity(count);
        let mut readable = true;
        for _ in 0..count {
            let (Some(y), Some(z), Some(x)) = (
                reader.read_bit_double(),
                reader.read_bit_double(),
                reader.read_bit_double(),
            ) else {
                readable = false;
                break;
            };
            if !is_plausible(y) || !is_plausible(z) || !is_plausible(x) {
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

/// Position a reader at the first string after the object's property block.
/// Anchors on `TDBXDATAMAP_BLOCK_END_`; falls back to skipping `fallback_skip`
/// strings when the payload carries no block.
pub fn skip_property_block(payload: &[u8], stream_offset: i64, fallback_skip: usize) -> TchBitReader<'_> {
    let mut reader = TchBitReader::new(payload, stream_offset);
    for _ in 0..512 {
        if reader.position >= reader.length_bits() - 16 {
            break;
        }
        let Some(value) = read_cipher_string(&mut reader) else {
            break;
        };
        if value == BLOCK_END_MARKER {
            return reader;
        }
    }
    let mut reader = TchBitReader::new(payload, stream_offset);
    for _ in 0..fallback_skip {
        skip_string(&mut reader);
    }
    reader
}

/// Find the text a class writes among its numbers: the first content string,
/// or the one following it when that one is content too.
pub fn find_text(reader: &mut TchBitReader<'_>, limit: usize) -> Option<String> {
    for _ in 0..limit {
        let value = read_cipher_string(reader)?;
        if !is_content(&value) {
            continue;
        }
        let following = read_cipher_string(reader)?;
        return Some(if is_content(&following) { following } else { value });
    }
    None
}

/// Find the level a marker writes beside it: a plain numeric string that is not
/// ciphertext, among the first 24 strings of the stream.
pub fn find_level(payload: &[u8], stream_offset: i64) -> Option<String> {
    let mut reader = TchBitReader::new(payload, stream_offset);
    let bits = payload.len() as i64 * 8;
    for _ in 0..24 {
        if reader.position >= bits {
            break;
        }
        let value = read_cipher_string(&mut reader)?;
        if value.len() > 1 && !is_ciphertext(&value) && value.trim().parse::<f64>().is_ok() {
            return Some(value);
        }
    }
    None
}

/// Read the sparse property block: the strings between the begin and end
/// markers, split into a name/value map (a name whose following entry is a
/// value gets it; everything else is recorded with no value).
pub fn read_property_block(payload: &[u8], stream_offset: i64) -> (Vec<String>, bool) {
    let mut reader = TchBitReader::new(payload, stream_offset);
    let mut entries: Vec<String> = Vec::new();
    let mut complete = false;
    for _ in 0..4096 {
        if reader.position >= reader.length_bits() - 16 {
            break;
        }
        let Some(value) = read_cipher_string(&mut reader) else {
            break;
        };
        if value == BLOCK_END_MARKER {
            complete = true;
            break;
        }
        if value.len() > 200 {
            break;
        }
        entries.push(value);
    }
    (entries, complete)
}

/// Build the property map from block entries: names are upper-snake identifiers
/// (or `T20`-style typed descriptors); a value entry following a name belongs to
/// that name when it is not itself a name.
pub fn properties_from_entries(entries: &[String]) -> std::collections::BTreeMap<String, Option<String>> {
    let mut props = std::collections::BTreeMap::new();
    let mut i = 0usize;
    while i < entries.len() {
        let name = entries[i].trim();
        if name == BLOCK_BEGIN_MARKER || name == BLOCK_END_MARKER || !is_property_name(name) {
            i += 1;
            continue;
        }
        let value = entries.get(i + 1).filter(|v| !is_property_name(v.trim()) && v.trim() != BLOCK_END_MARKER);
        if value.is_some() {
            i += 2;
        } else {
            i += 1;
        }
        props.insert(name.to_string(), value.cloned());
    }
    props
}

fn is_property_name(value: &str) -> bool {
    if value.starts_with("T20") && value.len() >= 5 {
        return true;
    }
    value.len() >= 3
        && value.chars().any(|c| c.is_ascii_uppercase())
        && value.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cipher_string_roundtrip_reads_bit_short_length_and_utf16_units() {
        let mut w = TestBitWriter::new();
        w.bits(0b01, 2); // BitShort selector 01 -> one-byte length
        w.bits(2, 8); // two UTF-16 units
        w.bits('A' as u64, 8);
        w.bits(0, 8);
        w.bits('B' as u64, 8);
        w.bits(0, 8);
        let mut r = TchBitReader::new(&w.bytes, 0);
        assert_eq!(read_cipher_string(&mut r).as_deref(), Some("AB"));
    }

    #[test]
    fn is_content_rejects_markers_and_ciphertext() {
        assert!(is_content("填充真彩颜色"));
        assert!(!is_content("TDBXDATAMAP_BLOCK_BEGIN_"));
        assert!(!is_content("T20s4"));
        assert!(!is_content("{GUID}"));
        assert!(!is_content("a"));
    }

    #[test]
    fn try_read_inline_path_finds_a_two_point_run_ending_at_end_bit() {
        // Build a bit stream: 16 zero bits, then two points (y,z,x) as BitDoubles.
        let mut writer = TestBitWriter::new();
        writer.bits(0, 16);
        for v in [100.5, 0.0, 200.25, 300.5, 0.0, 400.25] {
            writer.bit_double(v);
        }
        let end = writer.bits as i64;
        let pts = try_read_inline_path(&writer.bytes, 2, end).expect("run should fit");
        assert_eq!(pts.len(), 2);
        assert_eq!(pts[0], [200.25, 100.5, 0.0]);
        assert_eq!(pts[1], [400.25, 300.5, 0.0]);
    }

    struct TestBitWriter {
        bytes: Vec<u8>,
        bits: usize,
    }
    impl TestBitWriter {
        fn new() -> Self {
            Self { bytes: Vec::new(), bits: 0 }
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
    }
}

// ---------------------------------------------------------------------------
// Class readers (ported from ACadSharp Entities/Tangent/*.cs)
// ---------------------------------------------------------------------------

use crate::domains::tarch_binary::find_string_stream;
use crate::protocol::{TarchDecodedEntity, TarchEntityKind};

/// A Tianzheng wall: a baseline (two points) and the distances of its two faces.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TchWall {
    pub start: [f64; 3],
    pub end: [f64; 3],
    pub left: f64,
    pub right: f64,
    pub height: f64,
}

fn usable_length(value: f64) -> bool {
    value.is_finite() && value > 0.0 && value < 1.0e6
}

/// Read a `TCH_WALL` from its payload (ACadSharp `TchWall.Fill`).
/// `stream_offset` is the bit offset of the object's string stream.
pub fn read_tch_wall(payload: &[u8], stream_offset: i64, payload_start: i64) -> Option<TchWall> {
    if stream_offset < 0 {
        return None;
    }
    let baseline = try_read_inline_path_from(payload, 2, stream_offset, payload_start + 16)?;
    let mut reader = skip_property_block(payload, stream_offset, 28);
    for _ in 0..4 {
        skip_string(&mut reader);
    }
    let left = read_streamed_double(&mut reader, OBJECT_XOR);
    let right = read_streamed_double(&mut reader, OBJECT_XOR);
    let height = read_streamed_double(&mut reader, OBJECT_XOR);
    if !usable_length(left) || !usable_length(right) || !usable_length(height) {
        return None;
    }
    Some(TchWall {
        start: baseline[0],
        end: baseline[1],
        left,
        right,
        height,
    })
}

/// T8 TCH_OPENING: version byte (1..=4), a point (3 BitDoubles), then four
/// doubles (width, half thickness, height, rotation), two bytes, one double
/// (TArch 6.0 `TDbOpening::dwgInFields`).
pub struct TchOpeningT8 {
    pub position: [f64; 3],
    pub width: f64,
    pub half_thickness: f64,
    pub height: f64,
    pub rotation: f64,
}

pub fn read_tch_opening_t8(raw: &[u8]) -> Option<TchOpeningT8> {
    let total = raw.len() as i64 * 8;
    for st in 0..total.saturating_sub(16) {
        let mut r = TchBitReader::new(raw, st);
        let Some(version) = r.read_bits(8) else {
            continue;
        };
        if !(1..=4).contains(&version) {
            continue;
        }
        let mut vals = [0.0f64; 7];
        let mut ok = true;
        for slot in vals.iter_mut() {
            match r.read_bit_double() {
                Some(x) => *slot = x,
                None => {
                    ok = false;
                    break;
                }
            }
        }
        if !ok || !vals.iter().all(|x| x.is_finite() && x.abs() < 1.0e8) {
            continue;
        }
        if vals[0].abs() < 1.0 || vals[1].abs() < 1.0 {
            continue;
        }
        if r.read_bits(8).is_none() || r.read_bits(8).is_none() || r.read_bit_double().is_none() {
            continue;
        }
        return Some(TchOpeningT8 {
            position: [vals[0], vals[1], vals[2]],
            width: vals[3],
            half_thickness: vals[4],
            height: vals[5],
            rotation: vals[6],
        });
    }
    None
}

/// T8 TCH_RADIUSDIM: version byte (0..=1), a BitShort, a BitDouble, a 3D point
/// (3 BitDoubles) and a 2D point as two raw doubles (TArch 6.0
/// `TDbRadiusDim::dwgInFields`).
pub struct TchRadiusDimT8 {
    pub center: [f64; 2],
    pub point: [f64; 2],
    pub value: f64,
    pub count: i64,
}

pub fn read_tch_radiusdim_t8(raw: &[u8]) -> Option<TchRadiusDimT8> {
    let total = raw.len() as i64 * 8;
    for st in 0..total.saturating_sub(16) {
        let mut r = TchBitReader::new(raw, st);
        let Some(version) = r.read_bits(8) else {
            continue;
        };
        if version > 1 {
            continue;
        }
        let Some(count) = r.read_bit_short() else {
            continue;
        };
        let Some((value, _)) = r.read_bit_double_strict() else {
            continue;
        };
        if !value.is_finite() || value.abs() > 1.0e8 {
            continue;
        }
        let (Some((x, _)), Some((y, _)), Some((z, _))) = (
            r.read_bit_double_strict(),
            r.read_bit_double_strict(),
            r.read_bit_double_strict(),
        ) else {
            continue;
        };
        if !(x.is_finite() && y.is_finite() && z.is_finite()) || x.abs() > 1.0e8 || y.abs() > 1.0e8 {
            continue;
        }
        if x.abs() < 1.0e3 || y.abs() < 1.0e3 {
            continue;
        }
        let (Some(px), Some(py)) = (r.read_raw_double(), r.read_raw_double()) else {
            continue;
        };
        if !(px.is_finite() && py.is_finite()) || px.abs() > 1.0e8 || py.abs() > 1.0e8 {
            continue;
        }
        if px.abs() < 1.0e3 || py.abs() < 1.0e3 {
            continue;
        }
        return Some(TchRadiusDimT8 { center: [x, y], point: [px, py], value, count });
    }
    None
}

/// T8 TCH_COORD: version byte (1..=4), two bytes, then two 2D points as raw
/// doubles (TArch 6.0 `TDbSymbCoord::dwgInFields`).
pub struct TchCoordT8 {
    pub first: [f64; 2],
    pub second: [f64; 2],
}

pub fn read_tch_coord_t8(raw: &[u8]) -> Option<TchCoordT8> {
    let total = raw.len() as i64 * 8;
    for st in 0..total.saturating_sub(16) {
        let mut r = TchBitReader::new(raw, st);
        let Some(version) = r.read_bits(8) else {
            continue;
        };
        if !(1..=5).contains(&version) {
            continue;
        }
        if r.read_bits(8).is_none() || r.read_bits(8).is_none() {
            continue;
        }
        let (Some(x1), Some(y1), Some(x2), Some(y2)) = (
            r.read_raw_double(),
            r.read_raw_double(),
            r.read_raw_double(),
            r.read_raw_double(),
        ) else {
            continue;
        };
        let vals = [x1, y1, x2, y2];
        if !vals.iter().all(|v| v.is_finite() && v.abs() < 1.0e8 && v.abs() > 1.0e3) {
            continue;
        }
        return Some(TchCoordT8 { first: [x1, y1], second: [x2, y2] });
    }
    None
}

/// T8 TCH_DRAWINGINDEX: version byte (1..=2), a 2D point as two raw doubles,
/// two BitDoubles, then a text string (TArch 6.0
/// `TDbSymbDrawingIndex::dwgInFields`).
pub struct TchDrawingIndexT8 {
    pub position: [f64; 2],
    pub a: f64,
    pub b: f64,
    pub text: String,
}

pub fn read_tch_drawingindex_t8(raw: &[u8]) -> Option<TchDrawingIndexT8> {
    let total = raw.len() as i64 * 8;
    for st in 0..total.saturating_sub(16) {
        let mut r = TchBitReader::new(raw, st);
        let Some(version) = r.read_bits(8) else {
            continue;
        };
        if !(1..=2).contains(&version) {
            continue;
        }
        let (Some(x), Some(y)) = (r.read_raw_double(), r.read_raw_double()) else {
            continue;
        };
        if !x.is_finite() || !y.is_finite() || x.abs() > 1.0e8 || y.abs() > 1.0e8 {
            continue;
        }
        if x.abs() < 1.0e3 || y.abs() < 1.0e3 {
            continue;
        }
        let (Some((a, _)), Some((b, _))) = (r.read_bit_double_strict(), r.read_bit_double_strict()) else {
            continue;
        };
        let Some(len) = r.read_bit_short() else {
            continue;
        };
        if !(1..=40).contains(&len) {
            continue;
        }
        let Some(text) = read_text_either(&mut r, len) else {
            continue;
        };
        return Some(TchDrawingIndexT8 { position: [x, y], a, b, text });
    }
    None
}

/// T8 TCH_INDEXPOINTER: version byte (1..=3), a byte, then three 2D points as
/// raw doubles (TArch 6.0 `TDbSymbIndexPointer::dwgInFields`).
pub struct TchIndexPointerT8 {
    pub points: [[f64; 2]; 3],
}

pub fn read_tch_indexpointer_t8(raw: &[u8]) -> Option<TchIndexPointerT8> {
    let total = raw.len() as i64 * 8;
    for st in 0..total.saturating_sub(16) {
        let mut r = TchBitReader::new(raw, st);
        let Some(version) = r.read_bits(8) else {
            continue;
        };
        if !(1..=3).contains(&version) {
            continue;
        }
        if r.read_bits(8).is_none() {
            continue;
        }
        let mut vals = [0.0f64; 6];
        let mut ok = true;
        for slot in vals.iter_mut() {
            match r.read_raw_double() {
                Some(v) => *slot = v,
                None => {
                    ok = false;
                    break;
                }
            }
        }
        if !ok || !vals.iter().all(|v| v.is_finite() && v.abs() < 1.0e8) {
            continue;
        }
        if vals[0].abs() < 1.0e3 || vals[1].abs() < 1.0e3 || vals[2].abs() < 1.0e3 || vals[3].abs() < 1.0e3 {
            continue;
        }
        return Some(TchIndexPointerT8 {
            points: [[vals[0], vals[1]], [vals[2], vals[3]], [vals[4], vals[5]]],
        });
    }
    None
}

/// T8 TCH_RUPTURE: version byte (1), two 2D points as raw doubles, a byte
/// (TArch 6.0 `TDbSymbRupture::dwgInFields`).
pub struct TchRuptureT8 {
    pub first: [f64; 2],
    pub second: [f64; 2],
}

pub fn read_tch_rupture_t8(raw: &[u8]) -> Option<TchRuptureT8> {
    let total = raw.len() as i64 * 8;
    for st in 0..total.saturating_sub(16) {
        let mut r = TchBitReader::new(raw, st);
        let Some(version) = r.read_bits(8) else {
            continue;
        };
        if version != 1 {
            continue;
        }
        let (Some(x1), Some(y1), Some(x2), Some(y2)) = (
            r.read_raw_double(),
            r.read_raw_double(),
            r.read_raw_double(),
            r.read_raw_double(),
        ) else {
            continue;
        };
        let vals = [x1, y1, x2, y2];
        if !vals.iter().all(|v| v.is_finite() && v.abs() < 1.0e8 && v.abs() > 1.0e3) {
            continue;
        }
        if r.read_bits(8).is_none() {
            continue;
        }
        return Some(TchRuptureT8 { first: [x1, y1], second: [x2, y2] });
    }
    None
}

/// T8 TCH_MULTILEADER: version byte (1..=3), a byte, a 2D point as two raw
/// doubles, a BitDouble, a byte, then a GBK string (TArch 6.0
/// `TDbSymbMultiLeader::dwgInFields`).
pub struct TchMultiLeaderT8 {
    pub position: [f64; 2],
    pub angle: f64,
    pub text: String,
}

pub fn read_tch_multileader_t8(raw: &[u8]) -> Option<TchMultiLeaderT8> {
    let total = raw.len() as i64 * 8;
    for st in 0..total.saturating_sub(16) {
        let mut r = TchBitReader::new(raw, st);
        let Some(version) = r.read_bits(8) else {
            continue;
        };
        if !(1..=6).contains(&version) {
            continue;
        }
        if r.read_bits(8).is_none() {
            continue;
        }
        let (Some(x), Some(y)) = (r.read_raw_double(), r.read_raw_double()) else {
            continue;
        };
        if !x.is_finite() || !y.is_finite() || x.abs() > 1.0e8 || y.abs() > 1.0e8 {
            continue;
        }
        if x.abs() < 1.0e3 || y.abs() < 1.0e3 {
            continue;
        }
        let Some((angle, _)) = r.read_bit_double_strict() else {
            continue;
        };
        if r.read_bits(8).is_none() {
            continue;
        }
        let Some(len) = r.read_bit_short() else {
            continue;
        };
        if !(1..=60).contains(&len) {
            continue;
        }
        let Some(text) = read_text_either(&mut r, len) else {
            continue;
        };
        return Some(TchMultiLeaderT8 { position: [x, y], angle, text });
    }
    None
}

/// A T8 string can be single-byte GBK (AC1018 payloads) or UTF-16LE (AC1021
/// payloads). `len` characters are read as UTF-16 first and accepted when every
/// unit is printable, otherwise the same length is re-read as single-byte GBK.
fn utf16_plausible(unit: u16) -> bool {
    unit == 0
        || (0x20..0x7f).contains(&unit)
        || (0x4e00..0xa000).contains(&unit)
        || (0x3000..0x3040).contains(&unit)
        || (0xff00..0xfff0).contains(&unit)
}

fn read_text_either(r: &mut TchBitReader, len: i64) -> Option<String> {
    let save = r.position;
    let mut units = Vec::with_capacity(len as usize);
    let mut ok = true;
    for _ in 0..len {
        match r.read_bits(16) {
            Some(u) => units.push((u as u16).swap_bytes()),
            None => {
                ok = false;
                break;
            }
        }
    }
    if ok && units.iter().all(|&u| utf16_plausible(u)) {
        let text = String::from_utf16_lossy(&units).trim_end_matches('\0').to_string();
        if !text.trim().is_empty() {
            return Some(text);
        }
    }
    r.position = save;
    let mut bytes = Vec::with_capacity(len as usize);
    for _ in 0..len {
        match r.read_bits(8) {
            Some(b) if b >= 0x20 || b == 0 => bytes.push(b as u8),
            _ => return None,
        }
    }
    let text = encoding_rs::GB18030.decode(&bytes).0.trim_end_matches('\0').to_string();
    if text.trim().is_empty() { None } else { Some(text) }
}

/// T8 TCH_ELEVATION: version byte (1..=3), a flags byte, a 2D point as two raw
/// doubles, a level string (BitShort length + ASCII digits) and one BitDouble
/// (TArch 6.0 `TDbSymbElevation::dwgInFields`).
pub struct TchElevationT8 {
    pub position: [f64; 2],
    pub level: String,
    pub text_height: f64,
}

pub fn read_tch_elevation_t8(raw: &[u8]) -> Option<TchElevationT8> {
    let total = raw.len() as i64 * 8;
    for st in 0..total.saturating_sub(16) {
        let mut r = TchBitReader::new(raw, st);
        let Some(version) = r.read_bits(8) else {
            continue;
        };
        if !(1..=3).contains(&version) {
            continue;
        }
        if r.read_bits(8).is_none() {
            continue;
        }
        let (Some(x), Some(y)) = (r.read_raw_double(), r.read_raw_double()) else {
            continue;
        };
        if !x.is_finite() || !y.is_finite() || x.abs() > 1.0e8 || y.abs() > 1.0e8 {
            continue;
        }
        if x.abs() < 1.0e3 || y.abs() < 1.0e3 {
            continue;
        }
        let Some(len) = r.read_bit_short() else {
            continue;
        };
        if !(2..=40).contains(&len) {
            continue;
        }
        let Some(text) = read_text_either(&mut r, len) else {
            continue;
        };
        let Some((text_height, _)) = r.read_bit_double_strict() else {
            continue;
        };
        return Some(TchElevationT8 { position: [x, y], level: text, text_height });
    }
    None
}

/// T8 TCH_COLUMN: version byte (1..=6), a point (3 BitDoubles), a flag byte, a
/// BitShort vertex count, then per vertex two raw doubles (x, y) and a
/// BitDouble bulge (TArch 6.0 `TDbColumn::dwgInFields` + `ReadPoly2D`).
pub struct TchColumnT8 {
    pub position: [f64; 3],
    pub outline: Vec<[f64; 2]>,
}

pub fn read_tch_column_t8(raw: &[u8]) -> Option<TchColumnT8> {
    let total = raw.len() as i64 * 8;
    for st in 0..total.saturating_sub(16) {
        let mut r = TchBitReader::new(raw, st);
        let Some(version) = r.read_bits(8) else {
            continue;
        };
        if !(1..=6).contains(&version) {
            continue;
        }
        let (Some((x, _)), Some((y, _)), Some((z, _))) = (
            r.read_bit_double_strict(),
            r.read_bit_double_strict(),
            r.read_bit_double_strict(),
        ) else {
            continue;
        };
        if !(x.is_finite() && y.is_finite() && z.is_finite()) || x.abs() > 1.0e8 || y.abs() > 1.0e8 || z.abs() > 1.0e8 {
            continue;
        }
        if x.abs() < 1.0 || y.abs() < 1.0 {
            continue;
        }
        if r.read_bits(8).is_none() {
            continue;
        }
        let Some(count) = r.read_bit_short() else {
            continue;
        };
        if !(3..=64).contains(&count) {
            continue;
        }
        let mut outline = Vec::with_capacity(count as usize);
        let mut ok = true;
        for _ in 0..count {
            let (Some(px), Some(py)) = (r.read_raw_double(), r.read_raw_double()) else {
                ok = false;
                break;
            };
            if r.read_bit_double_strict().is_none() {
                ok = false;
                break;
            }
            if !px.is_finite() || !py.is_finite() || px.abs() > 1.0e8 || py.abs() > 1.0e8 {
                ok = false;
                break;
            }
            outline.push([px, py]);
        }
        if ok {
            return Some(TchColumnT8 { position: [x, y, z], outline });
        }
    }
    None
}

/// T8 TCH_TEXT: a GBK string ending exactly where a 3-BitDouble point begins,
/// followed by two doubles and a byte (TArch 6.0 `TDbText::dwgInFields`).
pub struct TchTextT8 {
    pub position: [f64; 3],
    pub label: String,
    pub height: f64,
    pub rotation: f64,
}

fn gbk_string_ending_at(raw: &[u8], end_bit: i64) -> Option<String> {
    for s in (0..end_bit).rev() {
        let mut r = TchBitReader::new(raw, s);
        let Some(len) = r.read_bit_short() else {
            continue;
        };
        if !(0..=600).contains(&len) || r.position + len * 8 != end_bit {
            continue;
        }
        if len == 0 {
            return Some(String::new());
        }
        let mut bytes = Vec::with_capacity(len as usize);
        let mut ok = true;
        for _ in 0..len {
            match r.read_bits(8) {
                Some(b) if (b >= 0x20 && b != 0x7f) || b == 0 || b == 0x0a || b == 0x0d || b == 0x09 => {
                    bytes.push(b as u8)
                }
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        if !ok || bytes.is_empty() {
            continue;
        }
        let text = encoding_rs::GB18030.decode(&bytes).0.into_owned();
        let text = text.trim_end_matches('\0').to_string();
        if !text.trim().is_empty() {
            return Some(text);
        }
    }
    None
}

pub fn read_tch_text_t8(raw: &[u8]) -> Option<TchTextT8> {
    let total = raw.len() as i64 * 8;
    for st in 0..total.saturating_sub(16) {
        let mut r = TchBitReader::new(raw, st);
        let (Some((x, _)), Some((y, _)), Some((z, _))) = (
            r.read_bit_double_strict(),
            r.read_bit_double_strict(),
            r.read_bit_double_strict(),
        ) else {
            continue;
        };
        if !(x.is_finite() && y.is_finite() && z.is_finite()) || x.abs() > 1.0e8 || y.abs() > 1.0e8 || z.abs() > 1.0e8 {
            continue;
        }
        if x.abs() < 1.0 || y.abs() < 1.0 {
            continue;
        }
        let (Some((height, _)), Some((rotation, _)), Some(_b)) = (
            r.read_bit_double_strict(),
            r.read_bit_double_strict(),
            r.read_bits(8),
        ) else {
            continue;
        };
        if !height.is_finite() || !rotation.is_finite() || height.abs() > 1.0e8 || rotation.abs() > 1.0e8 {
            continue;
        }
        let Some(label) = gbk_string_ending_at(raw, st) else {
            continue;
        };
        if label.is_empty() && (x.abs() < 1.0e3 || y.abs() < 1.0e3) {
            continue;
        }
        return Some(TchTextT8 { position: [x, y, z], label, height, rotation });
    }
    None
}

/// T8/T20 TCH_FLOORPIPE: a run of consecutive 3D points (3 BitDoubles each) —
/// the floor-heating pipe's path (T30 `TDbFloorPipe` field chain).
pub struct TchFloorPipeT8 {
    pub points: Vec<[f64; 3]>,
}

pub fn read_tch_floorpipe_t8(raw: &[u8]) -> Option<TchFloorPipeT8> {
    let total = raw.len() as i64 * 8;
    let mut best: Vec<[f64; 3]> = Vec::new();
    for st in 0..total.saturating_sub(16) {
        let mut r = TchBitReader::new(raw, st);
        let mut run: Vec<[f64; 3]> = Vec::new();
        loop {
            let save = r.position;
            let (Some((x, _)), Some((y, _)), Some((z, _))) = (
                r.read_bit_double_strict(),
                r.read_bit_double_strict(),
                r.read_bit_double_strict(),
            ) else {
                r.position = save;
                break;
            };
            if !(x.is_finite() && y.is_finite() && z.is_finite())
                || x.abs() > 1.0e8
                || y.abs() > 1.0e8
                || x.abs() < 1.0e3
                || y.abs() < 1.0e3
            {
                r.position = save;
                break;
            }
            run.push([x, y, z]);
        }
        if run.len() > best.len() {
            best = run;
        }
    }
    if best.len() >= 2 {
        Some(TchFloorPipeT8 { points: best })
    } else {
        None
    }
}

/// T8/T20 TCH_PIPE: two consecutive 3D points (3 BitDoubles each) — the pipe's
/// start and end (T30 `TDbPipe` field chain).
pub struct TchPipeT8 {
    pub start: [f64; 3],
    pub end: [f64; 3],
}

pub fn read_tch_pipe_t8(raw: &[u8]) -> Option<TchPipeT8> {
    let total = raw.len() as i64 * 8;
    for st in 0..total.saturating_sub(16) {
        let mut r = TchBitReader::new(raw, st);
        let read_point = |r: &mut TchBitReader| -> Option<[f64; 3]> {
            let (a, _) = r.read_bit_double_strict()?;
            let (b, _) = r.read_bit_double_strict()?;
            let (c, _) = r.read_bit_double_strict()?;
            Some([a, b, c])
        };
        let Some(p1) = read_point(&mut r) else { continue };
        if !p1.iter().all(|v| v.is_finite() && v.abs() < 1.0e8) || p1[0].abs() < 1.0e3 || p1[1].abs() < 1.0e3 {
            continue;
        }
        let Some(p2) = read_point(&mut r) else { continue };
        if !p2.iter().all(|v| v.is_finite() && v.abs() < 1.0e8) || p2[0].abs() < 1.0e3 || p2[1].abs() < 1.0e3 {
            continue;
        }
        if (p1[0] - p2[0]).abs() < 1e-9 && (p1[1] - p2[1]).abs() < 1e-9 && (p1[2] - p2[2]).abs() < 1e-9 {
            continue;
        }
        return Some(TchPipeT8 { start: p1, end: p2 });
    }
    None
}

/// T20-generation TCH_COORD: one 2D point (two raw doubles) followed by two
/// small raw doubles.
pub fn read_tch_coord_t20(raw: &[u8]) -> Option<TchCoordT8> {
    let total = raw.len() as i64 * 8;
    for st in 0..total.saturating_sub(16) {
        let mut r = TchBitReader::new(raw, st);
        let (Some(x1), Some(y1)) = (r.read_raw_double(), r.read_raw_double()) else {
            continue;
        };
        if !x1.is_finite() || !y1.is_finite() || x1.abs() > 1.0e8 || y1.abs() > 1.0e8 {
            continue;
        }
        if x1.abs() < 1.0e3 || y1.abs() < 1.0e3 {
            continue;
        }
        let (Some(a), Some(b)) = (r.read_raw_double(), r.read_raw_double()) else {
            continue;
        };
        if !a.is_finite() || !b.is_finite() || a.abs() > 1.0e6 || b.abs() > 1.0e6 {
            continue;
        }
        return Some(TchCoordT8 { first: [x1, y1], second: [x1, y1] });
    }
    None
}

/// T20-generation TCH_BLOCK_INSERT: a 3D point (3 BitDoubles), a unit-scale
/// BitDouble and a rotation angle in [0, 2*pi].
pub struct TchBlockInsertT20 {
    pub position: [f64; 3],
    pub rotation: f64,
}

pub fn read_tch_block_insert_t20(raw: &[u8]) -> Option<TchBlockInsertT20> {
    let total = raw.len() as i64 * 8;
    for st in 0..total.saturating_sub(16) {
        let mut r = TchBitReader::new(raw, st);
        let (Some((x, _)), Some((y, _)), Some((z, _))) = (
            r.read_bit_double_strict(),
            r.read_bit_double_strict(),
            r.read_bit_double_strict(),
        ) else {
            continue;
        };
        if !x.is_finite() || !y.is_finite() || !z.is_finite() || x.abs() > 1.0e8 || y.abs() > 1.0e8 {
            continue;
        }
        if x.abs() < 1.0e3 || y.abs() < 1.0e3 {
            continue;
        }
        if r.read_bits(2).is_none() {
            continue;
        }
        let Some((rot, _)) = r.read_bit_double_strict() else { continue };
        if !rot.is_finite() || !(0.0..=6.2832).contains(&rot) {
            continue;
        }
        return Some(TchBlockInsertT20 { position: [x, y, z], rotation: rot });
    }
    None
}

/// T8 TCH_BLOCK_INSERT: a 3D point (3 BitDoubles) with z = -1.0 — the block
/// reference insertion point (TArch 6.0 `TDbBlockInsert` chain).
pub struct TchBlockInsertT8 {
    pub position: [f64; 3],
}

pub fn read_tch_block_insert_t8(raw: &[u8]) -> Option<TchBlockInsertT8> {
    let total = raw.len() as i64 * 8;
    for st in 0..total.saturating_sub(16) {
        let mut r = TchBitReader::new(raw, st);
        let (Some((x, _)), Some((y, _)), Some((z, _))) = (
            r.read_bit_double_strict(),
            r.read_bit_double_strict(),
            r.read_bit_double_strict(),
        ) else {
            continue;
        };
        if !x.is_finite() || !y.is_finite() || !z.is_finite() || x.abs() > 1.0e8 || y.abs() > 1.0e8 {
            continue;
        }
        if x.abs() < 1.0e3 || y.abs() < 1.0e3 {
            continue;
        }
        if (z + 1.0).abs() > 1e-9 {
            continue;
        }
        return Some(TchBlockInsertT8 { position: [x, y, z] });
    }
    None
}

/// T20-generation TCH_RECTSTAIR: a 3D point (3 BitDoubles), a rotation in
/// [0, 2*pi] and four positive dimension doubles.
pub struct TchRectStairT20 {
    pub position: [f64; 3],
    pub rotation: f64,
    pub dims: [f64; 4],
}

pub fn read_tch_rect_stair_t20(raw: &[u8]) -> Option<TchRectStairT20> {
    let total = raw.len() as i64 * 8;
    for st in 0..total.saturating_sub(16) {
        let mut r = TchBitReader::new(raw, st);
        let (Some((x, _)), Some((y, _)), Some((z, _))) = (
            r.read_bit_double_strict(),
            r.read_bit_double_strict(),
            r.read_bit_double_strict(),
        ) else {
            continue;
        };
        if !x.is_finite() || !y.is_finite() || !z.is_finite() || x.abs() > 1.0e8 || y.abs() > 1.0e8 {
            continue;
        }
        if x.abs() < 1.0e3 || y.abs() < 1.0e3 {
            continue;
        }
        let Some((rot, _)) = r.read_bit_double_strict() else { continue };
        if !rot.is_finite() || !(0.0..=6.2832).contains(&rot) {
            continue;
        }
        let mut dims = [0.0f64; 4];
        let mut ok = true;
        for d in &mut dims {
            match r.read_bit_double_strict() {
                Some((v, _)) if v.is_finite() && v > 0.0 && v < 1.0e6 => *d = v,
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        if !ok {
            continue;
        }
        return Some(TchRectStairT20 { position: [x, y, z], rotation: rot, dims });
    }
    None
}

/// T8 TCH_ELEVATION (version 5 variant): a version byte 5, then a raw-double
/// point 329 bits later (TArch 6.0 `TDbSymbElevation` chain).
pub struct TchElevationT8v5 {
    pub position: [f64; 2],
}

pub fn read_tch_elevation_t8_v5(raw: &[u8]) -> Option<TchElevationT8v5> {
    let total = raw.len() as i64 * 8;
    for st in 0..total.saturating_sub(16) {
        let mut r = TchBitReader::new(raw, st);
        let Some(version) = r.read_bits(8) else { continue };
        if version != 5 {
            continue;
        }
        let mut r2 = TchBitReader::new(raw, st + 329);
        let (Some(x), Some(y)) = (r2.read_raw_double(), r2.read_raw_double()) else {
            continue;
        };
        if !x.is_finite() || !y.is_finite() || x.abs() > 1.0e8 || y.abs() > 1.0e8 {
            continue;
        }
        if x.abs() < 1.0e3 || y.abs() < 1.0e3 {
            continue;
        }
        return Some(TchElevationT8v5 { position: [x, y] });
    }
    None
}

/// T8 TCH_ARROW: version byte (1..=4), a flag byte, a raw-double point, one
/// BitDouble and a second raw-double point (TArch 6.0 `TDbSymbArrow` chain).
pub struct TchArrowT8 {
    pub start: [f64; 2],
    pub end: [f64; 2],
}

pub fn read_tch_arrow_t8(raw: &[u8]) -> Option<TchArrowT8> {
    let total = raw.len() as i64 * 8;
    for st in 0..total.saturating_sub(16) {
        let mut r = TchBitReader::new(raw, st);
        let Some(version) = r.read_bits(8) else { continue };
        if !(1..=4).contains(&version) {
            continue;
        }
        if r.read_bits(8).is_none() {
            continue;
        }
        let (Some(x1), Some(y1)) = (r.read_raw_double(), r.read_raw_double()) else {
            continue;
        };
        if !x1.is_finite() || !y1.is_finite() || x1.abs() > 1.0e8 || y1.abs() > 1.0e8 {
            continue;
        }
        if x1.abs() < 1.0e3 || y1.abs() < 1.0e3 {
            continue;
        }
        if r.read_bit_double_strict().is_none() {
            continue;
        }
        let (Some(x2), Some(y2)) = (r.read_raw_double(), r.read_raw_double()) else {
            continue;
        };
        if !x2.is_finite() || !y2.is_finite() || x2.abs() > 1.0e8 || y2.abs() > 1.0e8 {
            continue;
        }
        if x2.abs() < 1.0e3 || y2.abs() < 1.0e3 {
            continue;
        }
        return Some(TchArrowT8 { start: [x1, y1], end: [x2, y2] });
    }
    None
}

/// T8 TCH_RECT: a 3D point (3 BitDoubles), a unit-scale BitDouble and two more
/// BitDoubles (T30 `TDbRect` field chain).
pub struct TchRectT8 {
    pub position: [f64; 3],
    pub a: f64,
    pub b: f64,
}

pub fn read_tch_rect_t8(raw: &[u8]) -> Option<TchRectT8> {
    let total = raw.len() as i64 * 8;
    for st in 0..total.saturating_sub(16) {
        let mut r = TchBitReader::new(raw, st);
        let (Some((x, _)), Some((y, _)), Some((z, _))) = (
            r.read_bit_double_strict(),
            r.read_bit_double_strict(),
            r.read_bit_double_strict(),
        ) else {
            continue;
        };
        if !x.is_finite() || !y.is_finite() || !z.is_finite() || x.abs() > 1.0e8 || y.abs() > 1.0e8 {
            continue;
        }
        if x.abs() < 1.0e3 || y.abs() < 1.0e3 {
            continue;
        }
        let Some((flag, _)) = r.read_bit_double_strict() else {
            continue;
        };
        if !flag.is_finite() || flag.abs() > 10.0 {
            continue;
        }
        let (Some((a, _)), Some((b, _))) = (r.read_bit_double_strict(), r.read_bit_double_strict()) else {
            continue;
        };
        if !a.is_finite() || !b.is_finite() || a.abs() > 1.0e6 || b.abs() > 1.0e6 {
            continue;
        }
        return Some(TchRectT8 { position: [x, y, z], a, b });
    }
    None
}

/// T8/T20 TCH_PIPEFITTING: a 3D point (3 BitDoubles) followed by four
/// unit-scale BitDoubles (-1/0/1) (T30 `TDbPipeFitting` field chain).
pub struct TchPipeFittingT8 {
    pub position: [f64; 3],
}

pub fn read_tch_pipefitting_t8(raw: &[u8]) -> Option<TchPipeFittingT8> {
    let total = raw.len() as i64 * 8;
    for st in 0..total.saturating_sub(16) {
        let mut r = TchBitReader::new(raw, st);
        let (Some((x, _)), Some((y, _)), Some((z, _))) = (
            r.read_bit_double_strict(),
            r.read_bit_double_strict(),
            r.read_bit_double_strict(),
        ) else {
            continue;
        };
        if !x.is_finite() || !y.is_finite() || !z.is_finite() || x.abs() > 1.0e8 || y.abs() > 1.0e8 {
            continue;
        }
        if x.abs() < 1.0e3 || y.abs() < 1.0e3 {
            continue;
        }
        let mut ok = true;
        for _ in 0..3 {
            match r.read_bit_double_strict() {
                Some((v, _)) if v.is_finite() && v.abs() <= 1.0 => {}
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        if !ok {
            continue;
        }
        return Some(TchPipeFittingT8 { position: [x, y, z] });
    }
    None
}

/// T8/T20 TCH_EQUIPMENT: the same 3D point written twice in a row (each three
/// BitDoubles), followed by three more BitDoubles (T30 `TDbEquipment` /
/// `TDbPipeNode` field chain).
pub struct TchEquipmentT8 {
    pub position: [f64; 3],
    pub a: f64,
    pub b: f64,
    pub c: f64,
}

pub fn read_tch_equipment_t8(raw: &[u8]) -> Option<TchEquipmentT8> {
    let total = raw.len() as i64 * 8;
    for st in 0..total.saturating_sub(16) {
        let mut r = TchBitReader::new(raw, st);
        let read_point = |r: &mut TchBitReader| -> Option<[f64; 3]> {
            let (a, _) = r.read_bit_double_strict()?;
            let (b, _) = r.read_bit_double_strict()?;
            let (c, _) = r.read_bit_double_strict()?;
            Some([a, b, c])
        };
        let Some(p1) = read_point(&mut r) else { continue };
        if !p1.iter().all(|v| v.is_finite() && v.abs() < 1.0e8) || p1[0].abs() < 1.0 || p1[1].abs() < 1.0 {
            continue;
        }
        let Some(p2) = read_point(&mut r) else { continue };
        if (p1[0] - p2[0]).abs() > 1e-6 || (p1[1] - p2[1]).abs() > 1e-6 || (p1[2] - p2[2]).abs() > 1e-6 {
            continue;
        }
        let (Some((a, _)), Some((b, _)), Some((c, _))) = (
            r.read_bit_double_strict(),
            r.read_bit_double_strict(),
            r.read_bit_double_strict(),
        ) else {
            continue;
        };
        if !a.is_finite() || !b.is_finite() || !c.is_finite() || a.abs() > 1.0e6 || b.abs() > 1.0e6 || c.abs() > 1.0e6 {
            continue;
        }
        return Some(TchEquipmentT8 { position: p1, a, b, c });
    }
    None
}

/// T8 TCH_AXIS_LABEL: version byte (0..=4), a BitShort, then two 2D points as
/// raw doubles (TArch 6.0 `TDbAxisLabelSet::dwgInFields`).
pub struct TchAxisLabelT8 {
    pub first: [f64; 2],
    pub second: [f64; 2],
    pub count: i64,
}

pub fn read_tch_axislabel_t8(raw: &[u8]) -> Option<TchAxisLabelT8> {
    let total = raw.len() as i64 * 8;
    for st in 0..total.saturating_sub(16) {
        let mut r = TchBitReader::new(raw, st);
        let Some(version) = r.read_bits(8) else {
            continue;
        };
        if version > 6 {
            continue;
        }
        let Some(count) = r.read_bit_short() else {
            continue;
        };
        if !(1..=1024).contains(&count) {
            continue;
        }
        let (Some(x1), Some(y1), Some(x2), Some(y2)) = (
            r.read_raw_double(),
            r.read_raw_double(),
            r.read_raw_double(),
            r.read_raw_double(),
        ) else {
            continue;
        };
        let vals = [x1, y1, x2, y2];
        if !vals.iter().all(|v| v.is_finite() && v.abs() < 1.0e8 && v.abs() > 1.0e3) {
            continue;
        }
        return Some(TchAxisLabelT8 { first: [x1, y1], second: [x2, y2], count });
    }
    None
}

/// T8 TCH_DIMENSION: version byte (1..=3), a 3D point (3 BitDoubles), two
/// BitDoubles, and when version > 2 a third BitDouble (TArch 6.0
/// `TDbDimension::dwgInFields`).
pub struct TchDimensionT8 {
    pub position: [f64; 3],
    pub first: f64,
    pub second: f64,
    pub third: Option<f64>,
}

pub fn read_tch_dimension_t8(raw: &[u8]) -> Option<TchDimensionT8> {
    let total = raw.len() as i64 * 8;
    for st in 0..total.saturating_sub(16) {
        let mut r = TchBitReader::new(raw, st);
        let Some(version) = r.read_bits(8) else {
            continue;
        };
        if !(1..=3).contains(&version) {
            continue;
        }
        let (Some((x, _)), Some((y, _)), Some((z, _))) = (
            r.read_bit_double_strict(),
            r.read_bit_double_strict(),
            r.read_bit_double_strict(),
        ) else {
            continue;
        };
        if !x.is_finite() || !y.is_finite() || !z.is_finite() || x.abs() > 1.0e8 || y.abs() > 1.0e8 {
            continue;
        }
        if x.abs() < 1.0e3 || y.abs() < 1.0e3 {
            continue;
        }
        let (Some((first, _)), Some((second, _))) = (r.read_bit_double_strict(), r.read_bit_double_strict()) else {
            continue;
        };
        if !first.is_finite() || !second.is_finite() || first.abs() > 1.0e8 || second.abs() > 1.0e8 {
            continue;
        }
        let third = if version > 2 {
            let Some((v, _)) = r.read_bit_double_strict() else {
                continue;
            };
            if !v.is_finite() || v.abs() > 1.0e8 {
                continue;
            }
            Some(v)
        } else {
            None
        };
        return Some(TchDimensionT8 { position: [x, y, z], first, second, third });
    }
    None
}

/// T8-generation wall, version 1..=6 branch: version byte, two 3D points
/// (3 BitDoubles each), a BitDouble, a BitLong and three more BitDoubles
/// (TArch 6.0 `TDbWall::dwgInFields`).
pub struct TchWallV6 {
    pub start: [f64; 3],
    pub end: [f64; 3],
    pub left: f64,
    pub right: f64,
    pub height: f64,
}

pub fn read_tch_wall_v6(raw: &[u8]) -> Option<TchWallV6> {
    let total = raw.len() as i64 * 8;
    for st in 0..total.saturating_sub(16) {
        let mut r = TchBitReader::new(raw, st);
        let Some(version) = r.read_bits(8) else {
            continue;
        };
        if !(1..=6).contains(&version) {
            continue;
        }
        let (Some((ax, _)), Some((ay, _)), Some((az, _))) = (
            r.read_bit_double_strict(),
            r.read_bit_double_strict(),
            r.read_bit_double_strict(),
        ) else {
            continue;
        };
        if !ax.is_finite() || !ay.is_finite() || !az.is_finite() || ax.abs() > 1.0e8 || ay.abs() > 1.0e8 {
            continue;
        }
        if ax.abs() < 1.0e3 || ay.abs() < 1.0e3 {
            continue;
        }
        let (Some((bx, _)), Some((by, _)), Some((bz, _))) = (
            r.read_bit_double_strict(),
            r.read_bit_double_strict(),
            r.read_bit_double_strict(),
        ) else {
            continue;
        };
        if !bx.is_finite() || !by.is_finite() || !bz.is_finite() || bx.abs() > 1.0e8 || by.abs() > 1.0e8 {
            continue;
        }
        if bx.abs() < 1.0e3 || by.abs() < 1.0e3 {
            continue;
        }
        if (ax - bx).abs() < 1e-9 && (ay - by).abs() < 1e-9 {
            continue;
        }
        if r.read_bit_double_strict().is_none() || r.read_bit_long().is_none() {
            continue;
        }
        let (Some((v1, _)), Some((v2, _)), Some((v3, _))) = (
            r.read_bit_double_strict(),
            r.read_bit_double_strict(),
            r.read_bit_double_strict(),
        ) else {
            continue;
        };
        if !v1.is_finite() || !v2.is_finite() || !v3.is_finite() {
            continue;
        }
        if v1.abs() > 1.0e6 || v2.abs() > 1.0e6 || v3.abs() > 1.0e6 {
            continue;
        }
        return Some(TchWallV6 {
            start: [ax, ay, az],
            end: [bx, by, bz],
            left: v1,
            right: v2,
            height: v3,
        });
    }
    None
}

/// T8-generation wall: a version-7 block of 0x55 bytes read through the filer,
/// nibble-swapped and XORed with its first byte (TArch 6.0 `TDbWall::dwgInFields`
/// version-7 branch). After decoding: point A, point B, 12 bytes, then left,
/// right and height as doubles.
pub fn read_tch_wall_v7(raw: &[u8]) -> Option<TchWall> {
    let total = raw.len() as i64 * 8;
    let block_bits = 85 * 8;
    if total < block_bits + 8 {
        return None;
    }
    for st in 0..=total - block_bits - 8 {
        let mut r = TchBitReader::new(raw, st);
        if r.read_bits(8)? != 7 {
            continue;
        }
        let mut buf = [0u8; 85];
        let mut ok = true;
        for b in buf.iter_mut() {
            match r.read_bits(8) {
                Some(v) => *b = v as u8,
                None => {
                    ok = false;
                    break;
                }
            }
        }
        if !ok || (buf[0] & 0x0f) != 0x0a {
            continue;
        }
        let key = buf[0];
        let mut body = [0u8; 84];
        for (i, slot) in body.iter_mut().enumerate() {
            let v = buf[i + 1];
            *slot = ((v & 0x0f) << 4 | (v & 0xf0) >> 4) ^ key;
        }
        let f = |off: usize| -> f64 {
            f64::from_le_bytes(body[off..off + 8].try_into().unwrap_or([0u8; 8]))
        };
        let start = [f(0), f(8), f(16)];
        let end = [f(24), f(32), f(40)];
        let left = f(60);
        let right = f(68);
        let height = f(76);
        let plausible = start.iter().chain(end.iter()).all(|v| v.is_finite() && v.abs() < 1.0e8);
        let left_ok = left.is_finite() && left >= 0.0 && left < 1.0e6 && left + right > 0.0;
        let right_ok = right.is_finite() && right >= 0.0 && right < 1.0e6;
        if plausible && left_ok && right_ok && usable_length(height) {
            return Some(TchWall { start, end, left, right, height });
        }
    }
    None
}

/// The four corners of the wall outline: each face runs along the baseline,
/// offset across it, and the two ends close the rectangle.
pub fn tch_wall_outline(wall: &TchWall) -> Vec<[f64; 2]> {
    let (dx, dy) = (wall.end[0] - wall.start[0], wall.end[1] - wall.start[1]);
    let len = (dx * dx + dy * dy).sqrt();
    if !(len > 0.0) {
        return Vec::new();
    }
    let (nx, ny) = (-dy / len, dx / len);
    let l = wall.left;
    let r = wall.right;
    vec![
        [wall.start[0] + l * nx, wall.start[1] + l * ny],
        [wall.end[0] + l * nx, wall.end[1] + l * ny],
        [wall.end[0] - r * nx, wall.end[1] - r * ny],
        [wall.start[0] - r * nx, wall.start[1] - r * ny],
    ]
}

/// Read a position a class stores inline at a fixed bit offset: three
/// BitDoubles in (y, z, x) order.
pub fn read_inline_position(payload: &[u8], offset: i64) -> Option<[f64; 3]> {
    let mut r = TchBitReader::new(payload, offset);
    let y = r.read_bit_double()?;
    let z = r.read_bit_double()?;
    let x = r.read_bit_double()?;
    Some([x, y, z])
}

/// A Tianzheng opening (door/window): position, size, half wall thickness and
/// the usage text ("普通门" etc.).
#[derive(Debug, Clone, PartialEq)]
pub struct TchOpening {
    pub position: [f64; 3],
    pub width: f64,
    pub half_thickness: f64,
    pub height: f64,
    pub usage: Option<String>,
}

const OPENING_SKIPPED_STRINGS: usize = 11;

/// Read a `TCH_OPENING` (ACadSharp `TchOpening.Fill`).
pub fn read_tch_opening(payload: &[u8], stream_offset: i64, payload_start: i64) -> Option<TchOpening> {
    if stream_offset < 0 {
        return None;
    }
    let mut r = TchBitReader::new(payload, stream_offset);
    let usage = find_text(&mut r, OPENING_SKIPPED_STRINGS);
    let mut r = TchBitReader::new(payload, stream_offset);
    for _ in 0..OPENING_SKIPPED_STRINGS {
        skip_string(&mut r);
    }
    let position = read_inline_position(payload, payload_start + 52)?;
    skip_string(&mut r);
    let width = read_streamed_double(&mut r, OBJECT_XOR);
    let half_thickness = read_streamed_double(&mut r, OBJECT_XOR);
    let height = read_streamed_double(&mut r, OBJECT_XOR);
    Some(TchOpening { position, width, half_thickness, height, usage })
}

/// Read a position stored as two raw doubles (y, x) at a fixed bit offset.
pub fn read_inline_raw_position(payload: &[u8], offset: i64) -> Option<[f64; 3]> {
    let mut r = TchBitReader::new(payload, offset);
    let y = r.read_raw_double()?;
    let x = r.read_raw_double()?;
    Some([x, y, 0.0])
}

/// A Tianzheng elevation marker: a point and its level text.
#[derive(Debug, Clone, PartialEq)]
pub struct TchElevation {
    pub position: [f64; 3],
    pub level: Option<String>,
    pub is_right_handed: bool,
}

const ELEVATION_SKIPPED_STRINGS: usize = 8;
const SIDE_PROPERTY: &str = "标高注释在右侧";

/// Read a `TCH_ELEVATION` (ACadSharp `TchElevation.Fill`).
pub fn read_tch_elevation(payload: &[u8], stream_offset: i64, payload_start: i64) -> Option<TchElevation> {
    if stream_offset < 0 {
        return None;
    }
    let position = read_inline_raw_position(payload, payload_start + 78)?;
    let level = find_level(payload, stream_offset);
    let mut r = TchBitReader::new(payload, stream_offset);
    for _ in 0..ELEVATION_SKIPPED_STRINGS {
        skip_string(&mut r);
    }
    let _size = read_streamed_double(&mut r, OBJECT_XOR);
    let (entries, _) = read_property_block(payload, stream_offset);
    let is_right_handed = entries.iter().any(|e| e == SIDE_PROPERTY);
    Some(TchElevation { position, level, is_right_handed })
}

/// A Tianzheng text object (TCH_TEXT / TCH_MTEXT / TCH_DRAWINGNAME).
#[derive(Debug, Clone, PartialEq)]
pub struct TchText {
    pub insertion_point: Option<[f64; 2]>,
    pub value: Option<String>,
    pub height: Option<f64>,
}

/// Read a variable text at a bit offset: BitShort length, then UTF-16LE units.
fn read_variable_text(payload: &[u8], offset: i64) -> Option<(String, i64)> {
    let mut r = TchBitReader::new(payload, offset);
    let len = r.read_bit_short()?;
    if !(0..=4096).contains(&len) {
        return None;
    }
    let mut units = Vec::with_capacity(len as usize);
    for _ in 0..len {
        let lo = r.read_bits(8)? as u16;
        let hi = r.read_bits(8)? as u16;
        units.push(lo | (hi << 8));
    }
    Some((String::from_utf16_lossy(&units), r.position))
}

/// TchText's content test: shape-based rejection of markers, class ids, ciphertext
/// and GUIDs, then an allowed-character check with at least two alphanumerics.
fn tch_text_is_content(value: &str) -> bool {
    let units: Vec<u32> = value.chars().map(|c| c as u32).collect();
    if units.len() < 2 || units.len() > 400 {
        return false;
    }
    if value.starts_with("TDBXDATAMAP") || value.starts_with("T20") {
        return false;
    }
    if value.starts_with('{') || value.ends_with('}') {
        return false;
    }
    if is_ciphertext(value) {
        return false;
    }
    let mut core = 0usize;
    for &o in &units {
        let allowed = (0x20..=0x7E).contains(&o)
            || matches!(o, 0x09 | 0x0A | 0x0D | 0x0C | 0x0B)
            || (0x4E00..=0x9FFF).contains(&o)
            || (0x3000..=0x303F).contains(&o)
            || (0xFF00..=0xFFEF).contains(&o)
            || matches!(o, 0x2011 | 0x2013 | 0x2014 | 0x2018 | 0x2019 | 0x201C | 0x201D | 0x2026 | 0x00B0 | 0x00D7 | 0x00B1);
        if !allowed {
            return false;
        }
        if char::from_u32(o).is_some_and(|c| c.is_alphanumeric()) {
            core += 1;
        }
    }
    core >= 2
}

/// Scan every bit offset for the longest string that reads as content.
fn read_tch_text_content(payload: &[u8]) -> (Option<String>, Option<i64>) {
    let bits = payload.len() as i64 * 8;
    let mut best: Option<(String, i64)> = None;
    for offset in 0..bits {
        let Some((value, end)) = read_variable_text(payload, offset) else {
            continue;
        };
        if !tch_text_is_content(&value) {
            continue;
        }
        if best.as_ref().is_none_or(|(b, _)| value.chars().count() > b.chars().count()) {
            best = Some((value, end));
        }
    }
    match best {
        Some((v, e)) => (Some(v), Some(e)),
        None => (None, None),
    }
}

/// The value after the text is the height in the drawing's scale; the scale is
/// the second string of the stream.
fn read_tch_text_height(payload: &[u8], value_end_bit: i64) -> Option<f64> {
    let bits = payload.len() as i64 * 8;
    if value_end_bit < 0 || value_end_bit >= bits {
        return None;
    }
    let (stream_offset, _) = find_string_stream(payload, bits)?;
    let mut r = TchBitReader::new(payload, value_end_bit);
    let scaled = read_streamed_double(&mut r, OBJECT_XOR);
    if !(scaled.is_finite() && scaled > 0.0) {
        return None;
    }
    let mut r2 = TchBitReader::new(payload, stream_offset);
    skip_string(&mut r2);
    let scale = read_streamed_double(&mut r2, OBJECT_XOR);
    if !(scale.is_finite() && scale > 0.0) {
        return None;
    }
    Some(scaled * scale)
}

/// Read a text-class payload (ACadSharp `TchText.Fill`).
pub fn read_tch_text(payload: &[u8], payload_start: i64) -> TchText {
    let mut insertion_point = None;
    if payload.len() as i64 * 8 >= payload_start + 152 + 64 {
        let y = TchBitReader::new(payload, payload_start + 84).read_raw_double();
        let x = TchBitReader::new(payload, payload_start + 152).read_raw_double();
        if let (Some(x), Some(y)) = (x, y) {
            if x.is_finite() && y.is_finite() {
                insertion_point = Some([x, y]);
            }
        }
    }
    let (value, end) = read_tch_text_content(payload);
    let height = end.and_then(|e| read_tch_text_height(payload, e));
    TchText { insertion_point, value, height }
}

/// A Tianzheng radial dimension: centre, a point on the circle, and the leader
/// length (stored in the drawing's scale).
#[derive(Debug, Clone, PartialEq)]
pub struct TchRadiusDim {
    pub center: [f64; 3],
    pub circle_point: [f64; 3],
    pub leader_length: f64,
    pub radius: f64,
}

const RADIUS_CENTER_OFFSET: i64 = 34;
const RADIUS_CIRCLE_OFFSET: i64 = 168;
const RADIUS_STRINGS_AFTER_BLOCK: usize = 2;

/// Read a `TCH_RADIUSDIM` (ACadSharp `TchRadiusDim.Fill`). Returns `None` when
/// the object measures a diameter or a required value does not read.
pub fn read_tch_radius_dim(payload: &[u8], stream_offset: i64, payload_start: i64) -> Option<TchRadiusDim> {
    if stream_offset < 0 {
        return None;
    }
    let center = read_inline_position(payload, payload_start + RADIUS_CENTER_OFFSET)?;
    let circle_point = read_inline_raw_position(payload, payload_start + RADIUS_CIRCLE_OFFSET)?;
    let mut head = TchBitReader::new(payload, stream_offset);
    skip_string(&mut head);
    let scale = read_streamed_double(&mut head, OBJECT_XOR);
    let mut r = skip_property_block(payload, stream_offset, 0);
    for _ in 0..RADIUS_STRINGS_AFTER_BLOCK {
        skip_string(&mut r);
    }
    let flags = read_streamed_double(&mut r, OBJECT_XOR);
    let leader = read_streamed_double(&mut r, OBJECT_XOR);
    if !(scale.is_finite() && scale > 0.0) || !flags.is_finite() {
        return None;
    }
    if ((flags as i64) & 0x10) != 0 {
        return None;
    }
    if !leader.is_finite() || leader == 0.0 {
        return None;
    }
    let radius = ((center[0] - circle_point[0]).powi(2) + (center[1] - circle_point[1]).powi(2)).sqrt();
    if !(radius > 0.0) {
        return None;
    }
    Some(TchRadiusDim {
        center,
        circle_point,
        leader_length: leader.abs() * scale,
        radius,
    })
}

/// A Tianzheng dimension run (TCH_DIMENSION2): an anchor, a direction, the
/// dimension-line offset and the measured lengths.
#[derive(Debug, Clone, PartialEq)]
pub struct TchDimension2 {
    pub anchor: [f64; 3],
    pub direction: f64,
    pub dimline_offset: f64,
    pub segments: Vec<f64>,
    pub is_angular: bool,
    pub dimension_arc_radius: Option<f64>,
}

const DIM2_ANCHOR_OFFSET: i64 = 110;
const DIM2_SKIPPED_STRINGS: usize = 9;
const DIM2_MAX_SEGMENTS: f64 = 64.0;

/// Read a `TCH_DIMENSION2` (ACadSharp `TchDimension2.Fill`).
pub fn read_tch_dimension2(payload: &[u8], stream_offset: i64, payload_start: i64) -> Option<TchDimension2> {
    if stream_offset < 0 {
        return None;
    }
    let anchor = read_inline_position(payload, payload_start + DIM2_ANCHOR_OFFSET)?;
    let mut head = TchBitReader::new(payload, stream_offset);
    skip_string(&mut head);
    let scale = read_streamed_double(&mut head, OBJECT_XOR);
    if !(scale.is_finite() && scale > 0.0) {
        return None;
    }
    let mut r = TchBitReader::new(payload, stream_offset);
    for _ in 0..DIM2_SKIPPED_STRINGS {
        skip_string(&mut r);
    }
    let direction = read_streamed_double(&mut r, OBJECT_XOR);
    let dimline_offset = read_streamed_double(&mut r, OBJECT_XOR) * scale;
    let count = read_streamed_double(&mut r, OBJECT_XOR);
    if !(count.is_finite() && count >= 1.0 && count <= DIM2_MAX_SEGMENTS && count == count.floor()) {
        return None;
    }
    let mut segments = Vec::with_capacity(count as usize);
    for _ in 0..(count as usize) {
        let length = read_streamed_double(&mut r, OBJECT_XOR);
        if !length.is_finite() {
            return None;
        }
        segments.push(length);
    }
    let flags = read_streamed_double(&mut r, OBJECT_XOR);
    if !flags.is_finite() {
        return None;
    }
    let is_angular = ((flags as i64) & 0x10) != 0;
    let mut dimension_arc_radius = None;
    if is_angular {
        let radius = read_streamed_double(&mut r, OBJECT_XOR);
        if !(radius.is_finite() && radius > 0.0) || segments.len() != 1 {
            return None;
        }
        dimension_arc_radius = Some(radius);
    }
    Some(TchDimension2 { anchor, direction, dimline_offset, segments, is_angular, dimension_arc_radius })
}

/// A Tianzheng rectangular stair (TCH_RECTSTAIR): position and the dimensions
/// its outline is built from.
#[derive(Debug, Clone, PartialEq)]
pub struct TchRectStair {
    pub position: [f64; 3],
    pub riser: f64,
    pub tread_depth: f64,
    pub handrail_offset: f64,
    pub first_step_offset: f64,
    pub tread_line_count: i64,
    pub width: f64,
    pub handrail_band: f64,
}

const RECTSTAIR_STRINGS_AFTER_BLOCK: usize = 3;
const RECTSTAIR_VALUES: usize = 12;
const RECTSTAIR_MAX_LINES: f64 = 64.0;

/// Read a `TCH_RECTSTAIR` (ACadSharp `TchRectStair.Fill`).
pub fn read_tch_rect_stair(payload: &[u8], stream_offset: i64) -> Option<TchRectStair> {
    let pos = try_read_inline_path(payload, 1, stream_offset)?;
    let mut r = skip_property_block(payload, stream_offset, 0);
    for _ in 0..RECTSTAIR_STRINGS_AFTER_BLOCK {
        skip_string(&mut r);
    }
    let mut v = [0.0f64; RECTSTAIR_VALUES];
    for slot in v.iter_mut() {
        *slot = read_streamed_double(&mut r, OBJECT_XOR);
    }
    let riser = v[0];
    let tread_depth = v[1];
    let handrail_offset = v[2];
    let first_step_offset = v[3];
    let lines = v[4];
    let width = v[6];
    let handrail_band = v[11];
    if !(lines.is_finite() && lines >= 2.0 && lines <= RECTSTAIR_MAX_LINES && lines == lines.floor()) {
        return None;
    }
    let ok = usable_length(width)
        && usable_length(tread_depth)
        && usable_length(handrail_offset)
        && usable_length(riser)
        && first_step_offset >= 0.0
        && handrail_band >= 0.0
        && handrail_offset < width / 2.0
        && handrail_band < handrail_offset;
    if !ok {
        return None;
    }
    Some(TchRectStair {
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

/// A Tianzheng parallel stair (TCH_PARALLELSTAIR): same members as the
/// rectangular stair, but three more values are written before them.
#[derive(Debug, Clone, PartialEq)]
pub struct TchParallelStair {
    pub position: [f64; 3],
    pub riser: f64,
    pub tread_depth: f64,
    pub handrail_offset: f64,
    pub first_step_offset: f64,
    pub tread_line_count: i64,
    pub width: f64,
    pub handrail_band: f64,
}

const PARALLELSTAIR_STRINGS_AFTER_BLOCK: usize = 2;
const PARALLELSTAIR_VALUES: usize = 16;
const PARALLELSTAIR_MAX_LINES: f64 = 64.0;

/// Read a `TCH_PARALLELSTAIR` (ACadSharp `TchParallelStair.Fill`).
pub fn read_tch_parallel_stair(payload: &[u8], stream_offset: i64) -> Option<TchParallelStair> {
    let pos = try_read_inline_path(payload, 1, stream_offset)?;
    let mut r = skip_property_block(payload, stream_offset, 0);
    for _ in 0..PARALLELSTAIR_STRINGS_AFTER_BLOCK {
        skip_string(&mut r);
    }
    let mut v = [0.0f64; PARALLELSTAIR_VALUES];
    for slot in v.iter_mut() {
        *slot = read_streamed_double(&mut r, OBJECT_XOR);
    }
    let riser = v[1];
    let tread_depth = v[2];
    let handrail_offset = v[3];
    let first_step_offset = v[7];
    let lines = v[8];
    let width = v[10];
    let handrail_band = v[15];
    if !(lines.is_finite() && lines >= 2.0 && lines <= PARALLELSTAIR_MAX_LINES && lines == lines.floor()) {
        return None;
    }
    let ok = usable_length(width)
        && usable_length(tread_depth)
        && usable_length(handrail_offset)
        && usable_length(riser)
        && first_step_offset >= 0.0
        && handrail_band >= 0.0
        && handrail_offset < width / 2.0
        && handrail_band < handrail_offset;
    if !ok {
        return None;
    }
    Some(TchParallelStair {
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

/// A Tianzheng mount roof (TCH_MOUNTROOF): position plus eight values written
/// as ciphertext doubles in the stream.
#[derive(Debug, Clone, PartialEq)]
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

const MOUNTROOF_SKIPPED_STRINGS: usize = 15;
const MOUNTROOF_POSITION_OFFSET: i64 = 66;

/// Read a `TCH_MOUNTROOF` (ACadSharp `TchMountRoof.Fill`).
pub fn read_tch_mount_roof(payload: &[u8], stream_offset: i64, payload_start: i64) -> Option<TchMountRoof> {
    if stream_offset < 0 {
        return None;
    }
    let mut r = TchBitReader::new(payload, stream_offset);
    for _ in 0..MOUNTROOF_SKIPPED_STRINGS {
        skip_string(&mut r);
    }
    let position = read_inline_position(payload, payload_start + MOUNTROOF_POSITION_OFFSET)?;
    let angle = read_streamed_double(&mut r, OBJECT_XOR);
    let axial_length = read_streamed_double(&mut r, OBJECT_XOR);
    let span = read_streamed_double(&mut r, OBJECT_XOR);
    let step = read_streamed_double(&mut r, OBJECT_XOR);
    let edge_distance = read_streamed_double(&mut r, OBJECT_XOR);
    let stored_length = read_streamed_double(&mut r, OBJECT_XOR);
    let height = read_streamed_double(&mut r, OBJECT_XOR);
    let wall_height = read_streamed_double(&mut r, OBJECT_XOR);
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

/// A Tianzheng drawing index (TCH_DRAWINGINDEX): a circle, a scale text and
/// label texts read as a sequence of mixed number/text entries.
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

enum IndexEntry {
    Number(f64),
    Text(String),
}

const DRAWINGINDEX_CENTER_BITS: i64 = 128;
const DRAWINGINDEX_ENTRIES: usize = 12;
const DRAWINGINDEX_RADIUS_MULTIPLE: usize = 5;
const DRAWINGINDEX_INDEX_LABEL: usize = 7;
const DRAWINGINDEX_DRAWING_LABEL: usize = 8;
const DRAWINGINDEX_SCALE_TEXT: usize = 9;
const DRAWINGINDEX_SCALE_TEXT_HEIGHT: usize = 10;
const DRAWINGINDEX_SCALE_X_DISTANCE: usize = 11;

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

/// Read a `TCH_DRAWINGINDEX` (ACadSharp `TchDrawingIndex.Fill`).
pub fn read_tch_drawing_index(payload: &[u8], stream_offset: i64) -> Option<TchDrawingIndex> {
    if stream_offset < 0 {
        return None;
    }
    let bits = payload.len() as i64 * 8;
    let offset = stream_offset - DRAWINGINDEX_CENTER_BITS;
    if offset <= 0 || stream_offset >= bits {
        return None;
    }
    let center = read_inline_raw_position(payload, offset)?;
    if !(center[0].is_finite() && center[1].is_finite() && center[0].abs() < 1e8 && center[1].abs() < 1e8) {
        return None;
    }
    let mut head = TchBitReader::new(payload, stream_offset);
    skip_string(&mut head);
    let scale = read_streamed_double(&mut head, OBJECT_XOR);
    let rotation = read_streamed_double(&mut head, OBJECT_XOR);
    if !(scale.is_finite() && scale > 0.0) {
        return None;
    }
    let mut r = skip_property_block(payload, stream_offset, 0);
    let mut entries = Vec::with_capacity(DRAWINGINDEX_ENTRIES);
    for _ in 0..DRAWINGINDEX_ENTRIES {
        let entry = read_cipher_string(&mut r)?;
        if is_ciphertext(&entry) {
            let value = decode_cipher(&entry, OBJECT_XOR)
                .and_then(|t| t.trim().parse::<f64>().ok())
                .unwrap_or(f64::NAN);
            entries.push(IndexEntry::Number(value));
        } else {
            entries.push(IndexEntry::Text(entry));
        }
    }
    let radius = index_number(&entries, DRAWINGINDEX_RADIUS_MULTIPLE)? * scale;
    let x_distance = index_number(&entries, DRAWINGINDEX_SCALE_X_DISTANCE)? * scale;
    let text_height = index_number(&entries, DRAWINGINDEX_SCALE_TEXT_HEIGHT)? * scale;
    if !(radius > 0.0) {
        return None;
    }
    let across = [center[0] + x_distance * rotation.cos(), center[1] + x_distance * rotation.sin()];
    let dir2 = rotation + std::f64::consts::FRAC_PI_2;
    let scale_text_point = [across[0] - radius * dir2.cos(), across[1] - radius * dir2.sin()];
    Some(TchDrawingIndex {
        center,
        scale,
        rotation,
        radius,
        index_label: index_text(&entries, DRAWINGINDEX_INDEX_LABEL),
        drawing_label: index_text(&entries, DRAWINGINDEX_DRAWING_LABEL),
        scale_text: index_text(&entries, DRAWINGINDEX_SCALE_TEXT),
        scale_text_point,
        text_height,
    })
}

fn tch_properties(payload: &[u8], stream_offset: i64) -> std::collections::BTreeMap<String, Option<String>> {
    let (entries, _complete) = read_property_block(payload, stream_offset);
    properties_from_entries(&entries)
}

fn empty_decoded(dxf_name: &str, kind: TarchEntityKind, decoded_from: &'static str) -> TarchDecodedEntity {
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
        properties: std::collections::BTreeMap::new(),
        text_items: Vec::new(),
        points: Vec::new(),
        direction_rad: None,
        dimline_offset: None,
        measurements: Vec::new(),
        measurement_labels: Vec::new(),
        object_scale: None,
        object_scale_source: None,
        dimline_offset_unavailable_reason: None,
        dimension_run_unavailable_reason: None,
    }
}

/// Whether the strings from `start` fill the space up to `end` exactly.
fn fills_stream(data: &[u8], start: i64, end: i64) -> bool {
    let mut reader = TchBitReader::new(data, start);
    while reader.position < end {
        let Some(len) = reader.read_bit_short() else {
            return false;
        };
        if !(0..=2048).contains(&len) {
            return false;
        }
        let next = reader.position + len * 16;
        if next > end {
            return false;
        }
        reader.position = next;
    }
    reader.position == end
}

/// All valid string-stream candidates in the buffer, highest end first.
/// The ACadSharp reader bounds this search by the handle-section offset, which
/// acadrust does not expose; enumerating the candidates lets the class reader
/// pick the one whose layout validates.
pub fn stream_candidates(data: &[u8]) -> Vec<(i64, i64)> {
    let bits = data.len() as i64 * 8;
    let mut out = Vec::new();
    let mut endbit = bits - 1;
    while endbit > 32 {
        let mut probe = TchBitReader::new(data, endbit);
        if probe.read_bit() == Some(true) {
            let size_at = endbit - 16;
            if size_at >= 0 {
                if let Some(raw_size) = TchBitReader::new(data, size_at).read_u16_le() {
                    let mut size = raw_size as i64;
                    let mut size_at = size_at;
                    if size & 0x8000 != 0 {
                        let hi = size_at - 16;
                        if hi >= 0 {
                            if let Some(hi_size) = TchBitReader::new(data, hi).read_u16_le() {
                                size = (size & 0x7fff) | ((hi_size as i64) << 15);
                                size_at = hi;
                            }
                        }
                    }
                    let start = size_at - size;
                    if start >= 0 && start < size_at && fills_stream(data, start, size_at) {
                        out.push((start, size_at));
                    }
                }
            }
        }
        endbit -= 1;
    }
    out
}

/// Decode a TCH class from its raw object payload using the ACadSharp reader
/// port. Returns `None` for classes not ported yet or when the stream/layout
/// does not validate.
/// T20/T30 generation payloads carry a `TDBXDATAMAP` property block in their
/// string stream; T8 payloads do not. The ACadSharp readers below describe the
/// T20 layout, so they are only applied when that marker is present. The stream
/// is bit-packed, so the marker is read through the bit reader rather than
/// matched as bytes.
pub fn has_datamap_marker(raw: &[u8]) -> bool {
    let Some((start, end)) = find_string_stream(raw, raw.len() as i64 * 8) else {
        return false;
    };
    let mut r = TchBitReader::new(raw, start);
    while r.position < end {
        let Some(s) = read_cipher_string(&mut r) else {
            break;
        };
        if s.starts_with("TDBXDATAMAP") {
            return true;
        }
    }
    false
}

fn decode_dimension_t8(dxf_name: &str, raw: &[u8]) -> Option<TarchDecodedEntity> {
    let d = read_tch_dimension_t8(raw)?;
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Dimension, "tch_dimension_t8");
    dec.center = Some([d.position[0], d.position[1]]);
    dec.start = Some([d.position[0], d.position[1]]);
    dec.direction_rad = Some(d.first);
    dec.width = Some(d.second);
    if let Some(t) = d.third {
        dec.height = Some(t);
    }
    Some(dec)
}

fn decode_axislabel_t8(dxf_name: &str, raw: &[u8]) -> Option<TarchDecodedEntity> {
    let al = read_tch_axislabel_t8(raw)?;
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Other, "tch_axislabel_t8");
    dec.start = Some(al.first);
    dec.end = Some(al.second);
    dec.center = Some([(al.first[0] + al.second[0]) / 2.0, (al.first[1] + al.second[1]) / 2.0]);
    dec.width = Some(al.count as f64);
    Some(dec)
}

fn decode_equipment_t8(dxf_name: &str, raw: &[u8]) -> Option<TarchDecodedEntity> {
    let eq = read_tch_equipment_t8(raw)?;
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Other, "tch_equipment_t8");
    dec.center = Some([eq.position[0], eq.position[1]]);
    dec.start = Some([eq.position[0], eq.position[1]]);
    dec.width = Some(eq.a);
    dec.height = Some(eq.b);
    Some(dec)
}

fn decode_wall_v6_t8(dxf_name: &str, raw: &[u8]) -> Option<TarchDecodedEntity> {
    let w6 = read_tch_wall_v6(raw)?;
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Wall, "tch_wall_v6");
    dec.start = Some([w6.start[0], w6.start[1]]);
    dec.end = Some([w6.end[0], w6.end[1]]);
    dec.center = Some([(w6.start[0] + w6.end[0]) / 2.0, (w6.start[1] + w6.end[1]) / 2.0]);
    dec.thickness = Some((w6.left + w6.right).abs());
    dec.height = Some(w6.height);
    Some(dec)
}

fn decode_coord_t8(dxf_name: &str, raw: &[u8]) -> Option<TarchDecodedEntity> {
    let c = read_tch_coord_t8(raw)?;
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Symbol, "tch_coord_t8");
    dec.start = Some(c.first);
    dec.end = Some(c.second);
    dec.center = Some(c.first);
    Some(dec)
}

fn decode_indexpointer_t8(dxf_name: &str, raw: &[u8]) -> Option<TarchDecodedEntity> {
    let ip = read_tch_indexpointer_t8(raw)?;
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Symbol, "tch_indexpointer_t8");
    dec.start = Some(ip.points[0]);
    dec.end = Some(ip.points[1]);
    dec.center = Some(ip.points[0]);
    dec.points = ip.points.to_vec();
    Some(dec)
}

fn decode_rect_t8(dxf_name: &str, raw: &[u8]) -> Option<TarchDecodedEntity> {
    let rc = read_tch_rect_t8(raw)?;
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Other, "tch_rect_t8");
    dec.center = Some([rc.position[0], rc.position[1]]);
    dec.start = Some([rc.position[0], rc.position[1]]);
    dec.width = Some(rc.a);
    dec.height = Some(rc.b);
    Some(dec)
}

fn decode_rupture_t8(dxf_name: &str, raw: &[u8]) -> Option<TarchDecodedEntity> {
    let rp = read_tch_rupture_t8(raw)?;
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Other, "tch_rupture_t8");
    dec.start = Some(rp.first);
    dec.end = Some(rp.second);
    dec.center = Some([(rp.first[0] + rp.second[0]) / 2.0, (rp.first[1] + rp.second[1]) / 2.0]);
    Some(dec)
}

fn decode_pipe_t8(dxf_name: &str, raw: &[u8]) -> Option<TarchDecodedEntity> {
    let pp = read_tch_pipe_t8(raw)?;
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Other, "tch_pipe_t8");
    dec.start = Some([pp.start[0], pp.start[1]]);
    dec.end = Some([pp.end[0], pp.end[1]]);
    dec.center = Some([(pp.start[0] + pp.end[0]) / 2.0, (pp.start[1] + pp.end[1]) / 2.0]);
    Some(dec)
}

fn decode_multileader_t8(dxf_name: &str, raw: &[u8]) -> Option<TarchDecodedEntity> {
    let ml = read_tch_multileader_t8(raw)?;
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Text, "tch_multileader_t8");
    dec.center = Some(ml.position);
    dec.label = Some(ml.text);
    dec.rotation_deg = Some(ml.angle);
    Some(dec)
}

fn decode_pipe_fitting_like_t8(dxf_name: &str, raw: &[u8], source: &'static str) -> Option<TarchDecodedEntity> {
    let pf = read_tch_pipefitting_t8(raw)?;
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Other, source);
    dec.center = Some([pf.position[0], pf.position[1]]);
    dec.start = Some([pf.position[0], pf.position[1]]);
    Some(dec)
}

fn decode_elevation_t8(dxf_name: &str, raw: &[u8]) -> Option<TarchDecodedEntity> {
    let el = read_tch_elevation_t8(raw)?;
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Elevation, "tch_elevation_t8");
    dec.center = Some(el.position);
    dec.label = Some(el.level);
    dec.height = Some(el.text_height);
    Some(dec)
}

fn decode_floorpipe_t8(dxf_name: &str, raw: &[u8]) -> Option<TarchDecodedEntity> {
    let fp = read_tch_floorpipe_t8(raw)?;
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Other, "tch_floorpipe_t8");
    let first = fp.points[0];
    let last = fp.points[fp.points.len() - 1];
    dec.start = Some([first[0], first[1]]);
    dec.end = Some([last[0], last[1]]);
    dec.center = Some([(first[0] + last[0]) / 2.0, (first[1] + last[1]) / 2.0]);
    dec.points = fp.points.iter().map(|p| [p[0], p[1]]).collect();
    Some(dec)
}

fn decode_column_t8(dxf_name: &str, raw: &[u8]) -> Option<TarchDecodedEntity> {
    let col = read_tch_column_t8(raw)?;
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Column, "tch_column_t8");
    dec.center = Some([col.position[0], col.position[1]]);
    let (mut x0, mut y0, mut x1, mut y1) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for p in &col.outline {
        x0 = x0.min(p[0]); y0 = y0.min(p[1]); x1 = x1.max(p[0]); y1 = y1.max(p[1]);
    }
    dec.width = Some(x1 - x0);
    dec.height = Some(y1 - y0);
    dec.points = col.outline;
    Some(dec)
}

fn decode_opening_t8(dxf_name: &str, raw: &[u8]) -> Option<TarchDecodedEntity> {
    let op = read_tch_opening_t8(raw)?;
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Opening, "tch_opening_t8");
    dec.center = Some([op.position[0], op.position[1]]);
    dec.width = Some(op.width);
    dec.height = Some(op.height);
    dec.thickness = Some(2.0 * op.half_thickness);
    dec.rotation_deg = Some(op.rotation.to_degrees());
    Some(dec)
}

fn decode_coord_all(dxf_name: &str, raw: &[u8]) -> Option<TarchDecodedEntity> {
    if let Some(dec) = decode_coord_t8(dxf_name, raw) {
        return Some(dec);
    }
    let c = read_tch_coord_t20(raw)?;
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Symbol, "tch_coord_t20");
    dec.start = Some(c.first);
    dec.center = Some(c.first);
    Some(dec)
}

fn decode_arrow_t8(dxf_name: &str, raw: &[u8]) -> Option<TarchDecodedEntity> {
    let ar = read_tch_arrow_t8(raw)?;
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Symbol, "tch_arrow_t8");
    dec.start = Some(ar.start);
    dec.end = Some(ar.end);
    dec.center = Some([(ar.start[0] + ar.end[0]) / 2.0, (ar.start[1] + ar.end[1]) / 2.0]);
    Some(dec)
}

fn decode_drawingindex_t8(dxf_name: &str, raw: &[u8]) -> Option<TarchDecodedEntity> {
    let di = read_tch_drawingindex_t8(raw)?;
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Other, "tch_drawingindex_t8");
    dec.center = Some(di.position);
    dec.label = Some(di.text);
    dec.width = Some(di.a);
    dec.height = Some(di.b);
    Some(dec)
}

fn decode_block_insert_t8(dxf_name: &str, raw: &[u8]) -> Option<TarchDecodedEntity> {
    let bi = read_tch_block_insert_t8(raw)?;
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Other, "tch_block_insert_t8");
    dec.center = Some([bi.position[0], bi.position[1]]);
    dec.start = Some([bi.position[0], bi.position[1]]);
    Some(dec)
}

fn decode_block_insert_all(dxf_name: &str, raw: &[u8]) -> Option<TarchDecodedEntity> {
    if let Some(dec) = decode_block_insert_t8(dxf_name, raw) {
        return Some(dec);
    }
    if let Some(bi) = read_tch_block_insert_t20(raw) {
        let mut dec = empty_decoded(dxf_name, TarchEntityKind::Other, "tch_block_insert_t20");
        dec.center = Some([bi.position[0], bi.position[1]]);
        dec.start = Some([bi.position[0], bi.position[1]]);
        dec.rotation_deg = Some(bi.rotation.to_degrees());
        return Some(dec);
    }
    None
}

fn decode_rect_stair_t20(dxf_name: &str, raw: &[u8]) -> Option<TarchDecodedEntity> {
    let rs = read_tch_rect_stair_t20(raw)?;
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Other, "tch_rectstair_t20");
    dec.center = Some([rs.position[0], rs.position[1]]);
    dec.start = Some([rs.position[0], rs.position[1]]);
    dec.width = Some(rs.dims[2]);
    dec.height = Some(rs.dims[3]);
    dec.rotation_deg = Some(rs.rotation.to_degrees());
    Some(dec)
}

fn decode_elevation_all_t8(dxf_name: &str, raw: &[u8]) -> Option<TarchDecodedEntity> {
    if let Some(dec) = decode_elevation_t8(dxf_name, raw) {
        return Some(dec);
    }
    let el = read_tch_elevation_t8_v5(raw)?;
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Elevation, "tch_elevation_t8_v5");
    dec.center = Some(el.position);
    Some(dec)
}

fn decode_t8(dxf_name: &str, name: &str, raw: &[u8]) -> Option<TarchDecodedEntity> {
    if name == "TCH_FLOORPIPE" {
        if let Some(dec) = decode_floorpipe_t8(dxf_name, raw) {
            return Some(dec);
        }
    }
    if name == "TCH_PIPE" {
        if let Some(dec) = decode_pipe_t8(dxf_name, raw) {
            return Some(dec);
        }
    }
    if name == "TCH_RECT" {
        if let Some(dec) = decode_rect_t8(dxf_name, raw) {
            return Some(dec);
        }
    }
    if name == "TCH_BLOCK_INSERT" {
        if let Some(dec) = decode_block_insert_all(dxf_name, raw) {
            return Some(dec);
        }
    }
    if name == "TCH_RECTSTAIR" {
        if let Some(dec) = decode_rect_stair_t20(dxf_name, raw) {
            return Some(dec);
        }
    }
    if name == "TCH_ARROW" {
        if let Some(dec) = decode_arrow_t8(dxf_name, raw) {
            return Some(dec);
        }
    }
    if matches!(name, "TCH_DBHVACDUCT" | "TCH_DBHEQUIPMENT") {
        let tag = if name == "TCH_DBHVACDUCT" { "tch_dbhvacduct_t8" } else { "tch_dbhequipment_t8" };
        if let Some(dec) = decode_pipe_fitting_like_t8(dxf_name, raw, tag) {
            return Some(dec);
        }
    }
    if matches!(name, "TCH_PIPEVALVE" | "TCH_PIPEFITTING") {
        let tag = if name == "TCH_PIPEVALVE" { "tch_pipevalve_t8" } else { "tch_pipefitting_t8" };
        if let Some(dec) = decode_pipe_fitting_like_t8(dxf_name, raw, tag) {
            return Some(dec);
        }
    }
    if name == "TCH_EQUIPMENT" {
        if let Some(dec) = decode_equipment_t8(dxf_name, raw) {
            return Some(dec);
        }
    }
    if name == "TCH_AXIS_LABEL" {
        if let Some(dec) = decode_axislabel_t8(dxf_name, raw) {
            return Some(dec);
        }
    }
    if name == "TCH_DIMENSION" {
        if let Some(dec) = decode_dimension_t8(dxf_name, raw) {
            return Some(dec);
        }
    }
    if name == "TCH_WALL" || name == "TCH_CURTAIN_WALL" {
        if let Some(dec) = decode_wall_v6_t8(dxf_name, raw) {
            return Some(dec);
        }
    }
    if name == "TCH_CURTAIN_WALL" {
        if let Some(wall) = read_tch_wall_v7(raw) {
            let mut dec = empty_decoded(dxf_name, TarchEntityKind::Wall, "tch_curtainwall_t8");
            dec.start = Some([wall.start[0], wall.start[1]]);
            dec.end = Some([wall.end[0], wall.end[1]]);
            dec.center = Some([(wall.start[0] + wall.end[0]) / 2.0, (wall.start[1] + wall.end[1]) / 2.0]);
            dec.thickness = Some(wall.left + wall.right);
            dec.height = Some(wall.height);
            dec.points = tch_wall_outline(&wall);
            return Some(dec);
        }
    }
    if name == "TCH_WALL" {
        if let Some(wall) = read_tch_wall_v7(raw) {
            let mut dec = empty_decoded(dxf_name, TarchEntityKind::Wall, "tch_wall_v7");
            dec.start = Some([wall.start[0], wall.start[1]]);
            dec.end = Some([wall.end[0], wall.end[1]]);
            dec.center = Some([(wall.start[0] + wall.end[0]) / 2.0, (wall.start[1] + wall.end[1]) / 2.0]);
            dec.thickness = Some(wall.left + wall.right);
            dec.height = Some(wall.height);
            dec.points = tch_wall_outline(&wall);
            return Some(dec);
        }
    }
    if matches!(name, "TCH_TEXT" | "TCH_MTEXT" | "TCH_DRAWINGNAME") {
        if let Some(t) = read_tch_text_t8(raw) {
            let mut dec = empty_decoded(dxf_name, TarchEntityKind::Text, "tch_text_t8");
            dec.center = Some([t.position[0], t.position[1]]);
            dec.label = Some(t.label);
            dec.height = Some(t.height);
            dec.rotation_deg = Some(t.rotation.to_degrees());
            return Some(dec);
        }
    }
    if name == "TCH_RADIUSDIM" {
        if let Some(rd) = read_tch_radiusdim_t8(raw) {
            let mut dec = empty_decoded(dxf_name, TarchEntityKind::Dimension, "tch_radiusdim_t8");
            dec.center = Some(rd.center);
            dec.start = Some(rd.center);
            dec.end = Some(rd.point);
            dec.width = Some(rd.value);
            return Some(dec);
        }
    }
    if name == "TCH_COORD" {
        if let Some(dec) = decode_coord_all(dxf_name, raw) {
            return Some(dec);
        }
    }
    if name == "TCH_DRAWINGINDEX" {
        if let Some(dec) = decode_drawingindex_t8(dxf_name, raw) {
            return Some(dec);
        }
    }
    if name == "TCH_INDEXPOINTER" {
        if let Some(dec) = decode_indexpointer_t8(dxf_name, raw) {
            return Some(dec);
        }
    }
    if name == "TCH_RUPTURE" {
        if let Some(dec) = decode_rupture_t8(dxf_name, raw) {
            return Some(dec);
        }
    }
    if name == "TCH_MULTILEADER" {
        if let Some(dec) = decode_multileader_t8(dxf_name, raw) {
            return Some(dec);
        }
    }
    if name == "TCH_ELEVATION" {
        if let Some(dec) = decode_elevation_all_t8(dxf_name, raw) {
            return Some(dec);
        }
    }
    if name == "TCH_COLUMN" {
        if let Some(dec) = decode_column_t8(dxf_name, raw) {
            return Some(dec);
        }
    }
    if name == "TCH_OPENING" {
        if let Some(dec) = decode_opening_t8(dxf_name, raw) {
            return Some(dec);
        }
    }
    None
}

pub fn decode_entity(dxf_name: &str, raw: &[u8], _dim_scale: f64, payload_start: Option<i64>) -> Option<TarchDecodedEntity> {
    let name = dxf_name.to_ascii_uppercase();
    if !has_datamap_marker(raw) {
        return decode_t8(dxf_name, &name, raw);
    }
    let ps = payload_start.unwrap_or(0);
    for (stream_start, _stream_end) in stream_candidates(raw) {
        if let Some(dec) = decode_wall_at(dxf_name, raw, stream_start, ps) {
            return Some(dec);
        }
    }
    if name == "TCH_RUPTURE" {
        if let Some(dec) = decode_rupture_t8(dxf_name, raw) {
            return Some(dec);
        }
    }
    if name == "TCH_OPENING" && payload_start.is_some() {
        for (stream_start, _stream_end) in stream_candidates(raw) {
            if let Some(dec) = decode_opening_at(dxf_name, raw, stream_start, ps) {
                return Some(dec);
            }
        }
    }
    if name == "TCH_ELEVATION" && payload_start.is_some() {
        for (stream_start, _stream_end) in stream_candidates(raw) {
            if let Some(dec) = decode_elevation_at(dxf_name, raw, stream_start, ps) {
                return Some(dec);
            }
        }
    }
    if name == "TCH_DRAWINGINDEX" {
        for (stream_start, _stream_end) in stream_candidates(raw) {
            if let Some(di) = read_tch_drawing_index(raw, stream_start) {
                let mut dec = empty_decoded(dxf_name, TarchEntityKind::Other, "tch_acadsharp_drawingindex");
                dec.start = Some([di.center[0], di.center[1]]);
                dec.center = Some([di.center[0], di.center[1]]);
                dec.width = Some(di.radius);
                dec.height = Some(di.text_height);
                dec.label = di.scale_text.clone();
                return Some(dec);
            }
        }
    }
    if name == "TCH_MOUNTROOF" && payload_start.is_some() {
        for (stream_start, _stream_end) in stream_candidates(raw) {
            if let Some(roof) = read_tch_mount_roof(raw, stream_start, ps) {
                let mut dec = empty_decoded(dxf_name, TarchEntityKind::Other, "tch_acadsharp_mountroof");
                dec.start = Some([roof.position[0], roof.position[1]]);
                dec.center = Some([roof.position[0], roof.position[1]]);
                dec.width = Some(roof.span);
                dec.height = Some(roof.height);
                dec.thickness = Some(roof.wall_height);
                return Some(dec);
            }
        }
    }
    if name == "TCH_PARALLELSTAIR" {
        for (stream_start, _stream_end) in stream_candidates(raw) {
            if let Some(st) = read_tch_parallel_stair(raw, stream_start) {
                let mut dec = empty_decoded(dxf_name, TarchEntityKind::Other, "tch_acadsharp_parallelstair");
                dec.start = Some([st.position[0], st.position[1]]);
                dec.center = Some([st.position[0], st.position[1]]);
                dec.width = Some(st.width);
                dec.height = Some(st.riser);
                return Some(dec);
            }
        }
    }
    if name == "TCH_RECTSTAIR" {
        if let Some(rs) = read_tch_rect_stair_t20(raw) {
            let mut dec = empty_decoded(dxf_name, TarchEntityKind::Other, "tch_rectstair_t20");
            dec.center = Some([rs.position[0], rs.position[1]]);
            dec.start = Some([rs.position[0], rs.position[1]]);
            dec.width = Some(rs.dims[2]);
            dec.height = Some(rs.dims[3]);
            dec.rotation_deg = Some(rs.rotation.to_degrees());
            return Some(dec);
        }
        for (stream_start, _stream_end) in stream_candidates(raw) {
            if let Some(st) = read_tch_rect_stair(raw, stream_start) {
                let mut dec = empty_decoded(dxf_name, TarchEntityKind::Other, "tch_acadsharp_rectstair");
                dec.start = Some([st.position[0], st.position[1]]);
                dec.center = Some([st.position[0], st.position[1]]);
                dec.width = Some(st.width);
                dec.height = Some(st.riser);
                return Some(dec);
            }
        }
    }
    if name == "TCH_DIMENSION2" && payload_start.is_some() {
        for (stream_start, _stream_end) in stream_candidates(raw) {
            if let Some(d2) = read_tch_dimension2(raw, stream_start, ps) {
                let mut dec = empty_decoded(dxf_name, TarchEntityKind::Dimension, "tch_acadsharp_dimension2");
                dec.start = Some([d2.anchor[0], d2.anchor[1]]);
                dec.center = Some([d2.anchor[0], d2.anchor[1]]);
                dec.direction_rad = Some(d2.direction);
                dec.dimline_offset = Some(d2.dimline_offset);
                dec.measurements = d2.segments.clone();
                if let Some(r) = d2.dimension_arc_radius {
                    dec.height = Some(r);
                }
                return Some(dec);
            }
        }
    }
    if name == "TCH_RADIUSDIM" && payload_start.is_some() {
        for (stream_start, _stream_end) in stream_candidates(raw) {
            if let Some(rd) = read_tch_radius_dim(raw, stream_start, ps) {
                let mut dec = empty_decoded(dxf_name, TarchEntityKind::Dimension, "tch_acadsharp_radiusdim");
                dec.center = Some([rd.center[0], rd.center[1]]);
                dec.start = Some([rd.center[0], rd.center[1]]);
                dec.end = Some([rd.circle_point[0], rd.circle_point[1]]);
                dec.width = Some(rd.radius);
                dec.height = Some(rd.leader_length);
                return Some(dec);
            }
        }
    }
    if matches!(name.as_str(), "TCH_TEXT" | "TCH_MTEXT" | "TCH_DRAWINGNAME") && payload_start.is_some() {
        let text = read_tch_text(raw, ps);
        if text.value.is_some() || text.insertion_point.is_some() {
            let mut dec = empty_decoded(dxf_name, TarchEntityKind::Text, "tch_acadsharp_text");
            dec.center = text.insertion_point;
            dec.label = text.value.clone();
            if let Some(h) = text.height {
                dec.height = Some(h);
            }
            return Some(dec);
        }
    }
    if matches!(name.as_str(), "TCH_TEXT" | "TCH_MTEXT" | "TCH_DRAWINGNAME") {
        return None;
    }
    decode_t8(dxf_name, &name, raw)
}

fn decode_elevation_at(dxf_name: &str, raw: &[u8], stream_start: i64, payload_start: i64) -> Option<TarchDecodedEntity> {
    let el = read_tch_elevation(raw, stream_start, payload_start)?;
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Elevation, "tch_acadsharp_elevation");
    dec.center = Some([el.position[0], el.position[1]]);
    dec.label = el.level.clone();
    dec.properties = tch_properties(raw, stream_start);
    Some(dec)
}

fn decode_opening_at(dxf_name: &str, raw: &[u8], stream_start: i64, payload_start: i64) -> Option<TarchDecodedEntity> {
    let opening = read_tch_opening(raw, stream_start, payload_start)?;
    if !(opening.width > 0.0 && opening.width < 1.0e6) || !(opening.height > 0.0 && opening.height < 1.0e6) {
        return None;
    }
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Opening, "tch_acadsharp_opening");
    dec.center = Some([opening.position[0], opening.position[1]]);
    dec.width = Some(opening.width);
    dec.height = Some(opening.height);
    dec.thickness = Some(2.0 * opening.half_thickness);
    dec.label = opening.usage.clone();
    dec.properties = tch_properties(raw, stream_start);
    Some(dec)
}

fn decode_wall_at(dxf_name: &str, raw: &[u8], stream_start: i64, payload_start: i64) -> Option<TarchDecodedEntity> {
    match dxf_name.to_ascii_uppercase().as_str() {
        "TCH_WALL" => {
            let wall = read_tch_wall(raw, stream_start, payload_start)?;
            let outline = tch_wall_outline(&wall);
            let mut dec = empty_decoded(dxf_name, TarchEntityKind::Wall, "tch_acadsharp_wall");
            dec.start = Some([wall.start[0], wall.start[1]]);
            dec.end = Some([wall.end[0], wall.end[1]]);
            dec.center = Some([(wall.start[0] + wall.end[0]) / 2.0, (wall.start[1] + wall.end[1]) / 2.0]);
            dec.thickness = Some(wall.left + wall.right);
            dec.height = Some(wall.height);
            dec.points = outline;
            dec.properties = tch_properties(raw, stream_start);
            Some(dec)
        }
        _ => None,
    }
}

#[cfg(test)]
mod acadsharp_fixture_tests {
    use super::*;
    use base64::Engine;

    const WALL_FIXTURE_B64: &str = r#"ChGQOQOQUAAAAAAAAWUBBQAAAAAAABZQEIQhCEDkIQMAAEAAEVQMAAEAAAwRCSC4AP/XtxAjkZsiqwNPhQAkguAD/17cQISLnXOR7X50BJnsARgA4AEYAMABGADEAMgBGAC0AOQAzADgAOQAtADQAOQBGAEMALQA4ADMANQBEAC0AOABDADgANgBDADYARQBFAEUARQBEAEIAfQBLOEA5gDhAOYA4QDoAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBKOEA6gDhAOUA4QDnAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUAQbgAPcA4QDkAOEA4wBBuEA6ADhAOoA4QDqAEG4QDjAOEA5ADgAPgARhUAEQAQgBYAEQAQQBUAEEATQBBAFAAXwBCAEwATwBDAEsAXwBCAEUARwBJAE4AXwBBVQAMgAwAGIAMgBBVQAMgAwAGIAMwBBlQAMgAwAGQAMQAyAEFVAAyADAAZAA3AEFVAAyADAAcwAxAECQQCnfkGVAAyADAAcwAxADQAQEWeEFVAAyADAAcwA0AEDbmYakBZ4QVUADIAMABzADgAQVUADIAMABzADkAQPdTyluQlxBlQAMgAwAHUAMQAxAEGVAAyADAAdQAxADYAQVUADIAMAB1ADYARZUAEQAQgBYAEQAQQBUAEEATQBBAFAAXwBCAEwATwBDAEsAXwBFAE4ARABfAEmewBCADAANwAxADMARQA2AEIALQBBAEYARgA2AC0ANAA4ADcAMQAtAEEAMgA3ADMALQA3ADgAOQA2ADgAMwA0AEQANgA2ADcANgB9AEG4QDqAOEA5QDhAOQASjhAOUA4QDlAOEA6ADgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEG4AD4AOEA5QDhAOQASzhAOYA4QDmAOAA+ADhAOUA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASzhAOkA4QDmAOEA5ADhAOUA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUAS7hAOgA4QDkAOEA6gDhAOUA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEG4QDqAOEA5QDhAOcAQbhAOgA4QDjAOEA6QBCOEA6ADhAOkA4AD4AOEA5QBBuEA4wDhAOUA4QDpAEq4QDmAOAA9wDhAOYA4QDlAOAA6QDhAOUA4AD3AOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5gDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5gDgAPgASjhAOYA4QDlAOAA9wDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEo4QDmAOEA5QDgAPgA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBKOEA5QDhAOUA4QDoAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASjhAOoA4QDlAOEA6QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEG4QDmAOEA5QDhAOgAQbhAOgA4QDlAOEA5ACSjgAPcA4QDlAOEA5gDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEG4QDlAOEA5QDhAOcAyjGpATOpAVkhAZ2gIQHWIQHWICAhAa6hAcuoKCkBRykBNqAgICB0A=="#;

    #[test]
    fn tch_wall_reads_the_baseline_and_the_faces_from_acadsharp_fixture() {
        let payload = base64::engine::general_purpose::STANDARD
            .decode(WALL_FIXTURE_B64)
            .expect("fixture base64");
        let (stream_start, _) = find_string_stream(&payload, payload.len() as i64 * 8)
            .expect("string stream");
        let wall = read_tch_wall(&payload, stream_start, 0).expect("wall");
        assert!((wall.start[0] - 36510.020847512205).abs() < 1e-6);
        assert!((wall.start[1] - 29051.984611632433).abs() < 1e-6);
        assert!((wall.end[0] - 48824.944560872915).abs() < 1e-6);
        assert!((wall.end[1] - 29051.984611632433).abs() < 1e-6);
        assert!((wall.left - 100.0).abs() < 1e-9);
        assert!((wall.right - 100.0).abs() < 1e-9);
        assert!((wall.height - 3000.0).abs() < 1e-9);
    }
}

#[cfg(test)]
mod acadsharp_opening_fixture_tests {
    use super::*;
    use base64::Engine;

    const OPENING_FIXTURE_B64: &str = r#"ChFAVlBhEJILgA/9e3ECCnUKe7V2uVACSC4AM/AdxAgp1Cnu1drlQEmewBEAEYANwAwADgAQgAwADEALQBFAEYAOQAwAC0ANAA5ADkAMgAtAEIAOABDADUALQAyAEIAOAA2AEEANwBGADkARAA1ADEANgB9AEs4QDkAOEA5gDgAPcA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEo4QDpAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBBuEA6ADhAOQA4QDlAEG4QDnAOEA6gDhAOUAQbhAOUA4QDkAOEA5wBBOiVl3oodRSQQNuZhqQ6JVGFQARABCAFgARABBAFQAQQBNAEEAUABfAEIATABPAEMASwBfAEIARQBHAEkATgBfAEWVABEAEIAWABEAEEAVABBAE0AQQBQAF8AQgBMAE8AQwBLAF8ARQBOAEQAXwBJnsAQgAwADcAMQAzAEUANgBCAC0AQQBGAEYANgAtADQAOAA3ADEALQBBADIANwAzAC0ANwA4ADkANgA4ADMANABEADYANgA3ADYAfQBBuEA5QDhAOUA4AD3AEs4QDnAOAA9wDhAOcA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEs4QDmAOEA5gDhAOMA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEu4AD3AOEA4wDhAOQA4QDmAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBKOEA4wDhAOUA4QDqAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUAQbgAPcA4QDmAOAA+ABBuEA6gDhAOUA4QDmAEo4QDnAOEA5QDhAOcA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QCQbgAPcA4QDlAOAA+ABKOEA5QDhAOQA4QDoAOAA6QDhAOoA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASzhAOoA4QDmAOEA5gDhAOUA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASrhAOkA4QDpAOEA6gDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBKuEA4wDhAOkA4QDqAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEG4AD3AOEA5QDhAOoAQbhAOcA4QDlAOAA+ABBuEA6ADhAOgA4AD4AEG4QDmAOEA5QDhAOUAko4QDnAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBKOEA4wDhAOUA4QDkAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASjhAOgA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEo4QDlAOEA5QDgAPgA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBLOAA+ADhAOYA4QDoAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBeN6kBKykBn6kBbqEBXikBYykBSCkBZCkBY6kBM/r"#;

    #[test]
    fn tch_opening_reads_size_position_and_usage_from_acadsharp_fixture() {
        let payload = base64::engine::general_purpose::STANDARD
            .decode(OPENING_FIXTURE_B64)
            .expect("fixture base64");
        let (stream_start, _) = find_string_stream(&payload, payload.len() as i64 * 8)
            .expect("string stream");
        let op = read_tch_opening(&payload, stream_start, 0).expect("opening");
        assert!((op.position[0] - 44758.68532267988).abs() < 1e-6);
        assert!((op.position[1] - 29051.984611632433).abs() < 1e-6);
        assert!((op.width - 800.0).abs() < 1e-6);
        assert!((op.height - 2100.0).abs() < 1e-6);
        assert!((op.half_thickness - 100.0).abs() < 1e-6);
        assert_eq!(op.usage.as_deref(), Some("普通门"));
    }
}

#[cfg(test)]
mod acadsharp_elevation_fixture_tests {
    use super::*;
    use base64::Engine;

    const ELEVATION_FIXTURE_B64: &str = r#"ChFAUGQEEEQURmHQlgt1YwECEUOXj+z/kQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAASZ7ADgAMAA2ADAARAAyADgAMgAtADMARABGADIALQA0ADkARQBEAC0AOABCADAAMQAtAEQAQwA0ADEAOAA0AEUAMQBEADMAMQA3AH0ASzgAPgA4QDmAOEA5wDhAOUA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASjhAOkA4QDlAOAA9wDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEG4QDoAOEA5QDhAOkAQcHaNia6GzKkShX81OnT0YVABEAEIAWABEAEEAVABBAE0AQQBQAF8AQgBMAE8AQwBLAF8AQgBFAEcASQBOAF8ARZUAEQAQgBYAEQAQQBUAEEATQBBAFAAXwBCAEwATwBDAEsAXwBFAE4ARABfAEmewBCADAANwAxADMARQA2AEIALQBBAEYARgA2AC0ANAA4ADcAMQAtAEEAMgA3ADMALQA3ADgAOQA2ADgAMwA0AEQANgA2ADcANgB9AEG4QDjAOEA5QDhAOkASjhAOMA4QDkAOEA5QDgAOkA4QDqAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEo4QDkAOEA5QDhAOgA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBBuEA5gDhAOgA4AD3AEG4AD4AOEA5QDhAOUAQgyADIALgA2ADYANgA2ADkASrhAOQA4QDmAOEA5ADhAOMA4ADpAOEA6QDgAPcA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA6QBMOEA6gDgAOwA4QDmAOEA5gDhAOUA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEK4AD3AOEA5gDgAPcA4QDnAOEA6ACQbhAOQA4QDlAOEA4wCmG6kBQikBWCkBQnyQ=="#;

    #[test]
    fn tch_elevation_reads_position_and_level_from_acadsharp_fixture() {
        let payload = base64::engine::general_purpose::STANDARD
            .decode(ELEVATION_FIXTURE_B64)
            .expect("fixture base64");
        let (stream_start, _) = find_string_stream(&payload, payload.len() as i64 * 8)
            .expect("string stream");
        let el = read_tch_elevation(&payload, stream_start, 0).expect("elevation");
        assert!((el.position[0] - 41471.871569).abs() < 1e-3);
        assert!((el.position[1] - 8369.730534).abs() < 1e-3);
        assert_eq!(el.level.as_deref(), Some("22.66669"));
    }
}

#[cfg(test)]
mod acadsharp_text_fixture_tests {
    use super::*;
    use base64::Engine;

    const TEXT_FIXTURE_B64: &str = r#"ChGQVQWQOQOBBEwC9uR0z13ECPgOLDkLIeNASZ7AEYAOABGADAARgAxADIARgAtADkAMwA4ADkALQA0ADkARgBDAC0AOAAzADUARAAtADgAQwA4ADYAQwA2AEUARQBFAEUARABCAH0ASzhAOgA4QDmAOEA5wDhAOUA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASjhAOkA4QDlAOAA+ADgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEG4QDmAOEA5QDhAOQARhUAEQAQgBYAEQAQQBUAEEATQBBAFAAXwBCAEwATwBDAEsAXwBCAEUARwBJAE4AXwBBVQAMgAwAGQAMQBBVQAMgAwAGQAMgBBVQAMgAwAGQAMwBBVQAMgAwAGQANABFlQARABCAFgARABBAFQAQQBNAEEAUABfAEIATABPAEMASwBfAEUATgBEAF8ASZ7AEIAMAA3ADEAMwBFADYAQgAtAEEARgBGADYALQA0ADgANwAxAC0AQQAyADcAMwAtADcAOAA5ADYAOAAzADQARAA2ADYANwA2AH0AQbhAOUA4QDlAOEA5gBFFcAYQBsAGwAIAAmACAAVwBpAG4AZABvAHcAIAAmACAARABvAG8AcgBKOEA6ADhAOQA4QDmAOAA6QDhAOoA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASjhAOYA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEG4QDpAOEA6ADhAOYAQbhAOMA4QDlAOEA4wCKFqkBRSiIoCB/f"#;

    #[test]
    fn tch_text_reads_position_height_and_content_from_acadsharp_fixture() {
        let payload = base64::engine::general_purpose::STANDARD
            .decode(TEXT_FIXTURE_B64)
            .expect("fixture base64");
        let t = read_tch_text(&payload, 0);
        let p = t.insertion_point.expect("position");
        assert!((p[0] - 39176.3507).abs() < 1e-3);
        assert!((p[1] - 29653.1919).abs() < 1e-3);
        assert_eq!(t.value.as_deref(), Some("Wall & Window & Door"));
        assert!((t.height.unwrap() - 350.0).abs() < 1e-6);
    }
}

#[cfg(test)]
mod acadsharp_radiusdim_fixture_tests {
    use super::*;
    use base64::Engine;

    const RADIUSDIM_FIXTURE_B64: &str = r#"ChGAhEFqaDAvDb00CMxKlgfVSulA3tTE14Ht00AtJRLy6lbqQEmewBGADgARgAwAEYAMQAyAEYALQA5ADMAOAA5AC0ANAA5AEYAQwAtADgAMwA1AEQALQA4AEMAOAA2AEMANgBFAEUARQBFAEQAQgB9AEs4AD4AOEA5gDhAOQA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEo4QDpAOEA5QDhAOcA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBBuEA5wDhAOUA4QDoAEYVABEAEIAWABEAEEAVABBAE0AQQBQAF8AQgBMAE8AQwBLAF8AQgBFAEcASQBOAF8ARZUAEQAQgBYAEQAQQBUAEEATQBBAFAAXwBCAEwATwBDAEsAXwBFAE4ARABfAEmewBCADAANwAxADMARQA2AEIALQBBAEYARgA2AC0ANAA4ADcAMQAtAEEAMgA3ADMALQA3ADgAOQA2ADgAMwA0AEQANgA2ADcANgB9AEG4QDpAOEA5QDgAPcAQbhAOkA4QDlAOEA6gBLOAA9wDgAOwA4QDqAOEA4wDhAOcA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QAkEakBQakB2/6g=="#;

    #[test]
    fn tch_radius_dim_reads_center_circle_point_and_leader_from_acadsharp_fixture() {
        let payload = base64::engine::general_purpose::STANDARD
            .decode(RADIUSDIM_FIXTURE_B64)
            .expect("fixture base64");
        let (stream_start, _) = find_string_stream(&payload, payload.len() as i64 * 8)
            .expect("string stream");
        let rd = read_tch_radius_dim(&payload, stream_start, 0).expect("radius dim");
        assert!((rd.center[0] - 51798.65717615708).abs() < 1e-4);
        assert!((rd.center[1] - 20335.75015345783).abs() < 1e-4);
        assert!((rd.circle_point[0] - 53943.34204966794).abs() < 1e-4);
        assert!((rd.circle_point[1] - 20406.02879448688).abs() < 1e-4);
        assert!((rd.radius - 2145.83603615261).abs() < 1e-3);
        assert!((rd.leader_length - 2600.0).abs() < 1e-3);
    }
}

#[cfg(test)]
mod acadsharp_dimension_fixture_tests {
    use super::*;
    use base64::Engine;

    const DIMENSION_FIXTURE_B64: &str = r#"ChGQUQDIiGcFBiMACEQkguAD/0XcQIqI/r/2H34kBJnsAMgBFADAAMABDADIARgA4AC0ARgA2ADUANAAtADQAOQAyADgALQBBAEYAMwBEAC0AMABFAEUANgA0ADUANQA1ADgANAAyADMAfQBLOEA6QDhAOYA4QDmAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBKOEA5wDhAOUA4QDmAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUAQbhAOYA4QDlAOAA9wBGFQARABCAFgARABBAFQAQQBNAEEAUABfAEIATABPAEMASwBfAEIARQBHAEkATgBfAEXVAAyADAAVgA5AF8AZABSAGUAYQBsAEQAaQBzAHQAMgBEAGkAbQBMAGkAbgBlAEWVABEAEIAWABEAEEAVABBAE0AQQBQAF8AQgBMAE8AQwBLAF8ARQBOAEQAXwBJnsAQgAwADcAMQAzAEUANgBCAC0AQQBGAEYANgAtADQAOAA3ADEALQBBADIANwAzAC0ANwA4ADkANgA4ADMANABEADYANgA3ADYAfQBBuEA6gDhAOUA4QDjAEo4AD3AOEA5wDhAOoA4ADpAOEA4wDgAPcA4QDkAOEA5gDgAPcA4QDqAOEA5ADhAOUA4QDoAOEA5gDhAOgA4AD4AOEA6gDgAPcA4QDnAOEA4wBKuEA4wDgAOwA4QDpAOEA6ADgAOkA4QDoAOEA5wDhAOMA4QDmAOAA+ADhAOMA4AD3AOEA5wDhAOMA4QDmAOAA+ADhAOgA4QDpAOAA9wDhAOUA4QDkAEG4QDjAOEA6gDhAOkAS7hAOMA4QDmAOEA5ADhAOYA4QDnAOEA5ADgAOkA4QDjAOEA6gDhAOYA4QDoAOEA5QDhAOgA4QDmAOEA5ADgAPcA4QDkAOEA5gDgAPgA4QDlAOEA5ADhAOkA4QDmAEu4QDlAOEA5gDhAOMA4QDjAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBLuEA6QDhAOQA4QDlAOEA5gDhAOQA4QDnAOAA6QDhAOMA4QDqAOEA5wDhAOQA4QDoAOEA6QDhAOUA4QDpAOEA6QDhAOoA4QDoAOEA5wDhAOcA4QDqAOAA+ADgAPcASzhAOcA4AD3AOEA6QDhAOYA4QDnAOAA6QDhAOYA4QDmAOEA6QDhAOgA4QDpAOEA5wDhAOUA4QDoAOEA6QDgAPcA4AD4AOEA6ADgAPgA4AD4AOEA5ADgAPcAS7gAPgA4QDkAOEA6gDhAOcA4QDnAOEA5wDgAOkA4QDjAOEA6gDgAPgA4QDjAOEA6QDhAOQA4QDkAOEA5wDhAOYA4QDmAOEA5gDhAOQA4QDpAOEA6ADhAOcA4QDnAEG4QDmAOEA5QDhAOYA5COpAUGpAcxy"#;

    #[test]
    fn tch_dimension2_reads_the_run_from_acadsharp_fixture() {
        let payload = base64::engine::general_purpose::STANDARD
            .decode(DIMENSION_FIXTURE_B64)
            .expect("fixture base64");
        let (stream_start, _) = find_string_stream(&payload, payload.len() as i64 * 8)
            .expect("string stream");
        let d = read_tch_dimension2(&payload, stream_start, 0).expect("dimension2");
        assert!((d.anchor[0] - 38843.062490254).abs() < 1e-6);
        assert!((d.anchor[1] - 28951.984611632433).abs() < 1e-6);
        assert!((d.direction - 2.0 * std::f64::consts::PI).abs() < 1e-9);
        assert!((d.dimline_offset + 776.219286219748).abs() < 1e-6);
        assert_eq!(d.segments.len(), 5);
        assert!((d.segments[0] - 1163.251707138319).abs() < 1e-6);
        assert!((d.segments[1] - 1200.0).abs() < 1e-6);
        assert!((d.segments[2] - 3136.2563740445767).abs() < 1e-6);
        assert!((d.segments[3] - 816.114746074898).abs() < 1e-6);
        assert!((d.segments[4] - 3666.2592433611135).abs() < 1e-6);
        assert!(!d.is_angular);
    }
}

#[cfg(test)]
mod acadsharp_rectstair_fixture_tests {
    use super::*;
    use base64::Engine;

    const RECTSTAIR_FIXTURE_B64: &str = r#"ChFAUHAkAAMMDEQcRObK2JiQ59xAjAYfPrhXnwQEmewA4ADAANgAwAEQAMgA4ADIALQAzAEQARgAyAC0ANAA5AEUARAAtADgAQgAwADEALQBEAEMANAAxADgANABFADEARAAzADEANwB9AEs4QDpAOEA5gDhAOoA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEo4QDoAOEA5QDhAOYA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBBuEA6QDhAOYA4AD3AEG4QDmAOEA6gDgAPgAQZrWEVRH3dpX5yYcoJGFQARABCAFgARABBAFQAQQBNAEEAUABfAEIATABPAEMASwBfAEIARQBHAEkATgBfAEWVABEAEIAWABEAEEAVABBAE0AQQBQAF8AQgBMAE8AQwBLAF8ARQBOAEQAXwBJnsAQgAwADcAMQAzAEUANgBCAC0AQQBGAEYANgAtADQAOAA3ADEALQBBADIANwAzAC0ANwA4ADkANgA4ADMANABEADYANgA3ADYAfQBBuEA6ADhAOUA4QDpAEo4QDpAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBLOEA6ADhAOYA4QDpAOEA6gDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBLOEA5wDhAOMA4QDmAOEA6ADhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBLuAA9wDhAOYA4QDnAOEA4wDhAOQA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUAS7hAOYA4QDmAOEA5wDhAOMA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEI4QDpAOEA5gDhAOUA4QDlAEI4QDqAOEA5gDhAOQA4QDlAEu4QDjAOEA4wDhAOcA4QDqAOEA5wDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBLOEA6ADgAPgA4QDmAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBBuEA6QDhAOYA4QDoAEG4QDmAOEA5QDhAOUAQbhAOkA4QDjAOEA5ABKuEA5wDhAOcA4QDqAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEo4QDjAOEA5QDhAOcA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBEOEA6gDhAOQA4QDpAOAA+ADhAOkA4QDoAOEA6gDhAOgASzhAOMA4QDjAOEA5gDhAOUA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASzhAOUA4QDmAOEA5QDhAOMA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASzhAOcA4QDmAOEA6gDhAOMA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASzhAOYA4QDpAOEA6gDhAOgA4QDoAOAA6QDhAOgA4QDkAOAA9wDhAOcA4QDqAOAA9wDhAOUA4QDjAOEA5wDgAPcA4QDoAOEA6ADgAPcA4QDjAOAA9wDgAPgASzhAOcA4AD3AOEA6gDhAOgA4QDjAOAA6QDhAOMA4QDnAOEA5gDhAOQA4QDpAOEA5gDgAPgA4QDoAOEA5ADhAOYA4QDjAOEA4wDhAOYA4QDoAOEA5gDhAOYAQbhAOUA4QDlAOEA5wBKuEA4wDhAOcA4QDpAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEq4QDoAOEA5wDhAOkA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASzhAOkA4QDnAOAA9wDhAOgA4QDqAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASjhAOYA4QDlAOAA+ADgAOkA4QDqAOEA4wDhAOQA4QDqAOAA+ADgAPcA4QDoAOEA6ADhAOoA4QDqAOAA+ADgAPcA4QDjAOAA+ADgAPcA4AD3AEo4AD4AOEA5ADhAOMA4ADpAOEA6gDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBLuEA6ADhAOYA4QDnAOEA4wDhAOUA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUAS7gAPgA4QDmAOAA9wDhAOMA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEu4QDmAOEA5gDgAPcA4QDjAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBLuEA6QDhAOYA4QDjAOEA4wDhAOUA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUAQbhAOkA4AD4AOEA5ACaUqkBOCApATqoKCkBOikBRSkBWCkBRH6"#;

    #[test]
    fn tch_rect_stair_reads_dimensions_from_acadsharp_fixture() {
        let payload = base64::engine::general_purpose::STANDARD
            .decode(RECTSTAIR_FIXTURE_B64)
            .expect("fixture base64");
        let (stream_start, _) = find_string_stream(&payload, payload.len() as i64 * 8)
            .expect("string stream");
        let st = read_tch_rect_stair(&payload, stream_start).expect("rect stair");
        assert!((st.position[0] - 67480.37010515388).abs() < 1e-6);
        assert!((st.position[1] - 29598.25932903113).abs() < 1e-6);
        assert!((st.first_step_offset - 1200.0).abs() < 1e-6);
        assert!((st.tread_depth - 270.0).abs() < 1e-6);
        assert_eq!(st.tread_line_count, 10);
        assert!((st.width - 2560.0).abs() < 1e-6);
        assert!((st.handrail_offset - 1230.0).abs() < 1e-6);
        assert!((st.handrail_band - 60.0).abs() < 1e-6);
        assert!((st.riser - 150.0).abs() < 1e-6);
    }
}

#[cfg(test)]
mod acadsharp_parallelstair_fixture_tests {
    use super::*;
    use base64::Engine;

    const PARALLELSTAIR_FIXTURE_B64: &str = r#"ChGQOAxEBETG+f668tXhQIyEFd24xF8kBJnsAOAAwADYAMABEADIAOAAyAC0AMwBEAEYAMgAtADQAOQBFAEQALQA4AEIAMAAxAC0ARABDADQAMQA4ADQARQAxAEQAMwAxADcAfQBLOEA6gDhAOYA4AD4AOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBKOEA4wDhAOUA4AD4AOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUAQbgAPgA4QDmAOEA6gBBuEA5ADhAOoA4QDpAEYVABEAEIAWABEAEEAVABBAE0AQQBQAF8AQgBMAE8AQwBLAF8AQgBFAEcASQBOAF8AQVUADIAMABkADEARZUAEQAQgBYAEQAQQBUAEEATQBBAFAAXwBCAEwATwBDAEsAXwBFAE4ARABfAEmewBCADAANwAxADMARQA2AEIALQBBAEYARgA2AC0ANAA4ADcAMQAtAEEAMgA3ADMALQA3ADgAOQA2ADgAMwA0AEQANgA2ADcANgB9AEG4QDpAOEA5QDhAOMASjhAOQA4QDlAOAA9wDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEs4QDqAOEA5gDhAOQA4QDqAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEs4QDkAOEA4wDgAPcA4QDoAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEu4QDpAOEA5gDhAOgA4QDjAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBLuAA9wDhAOMA4AD3AOEA6QDhAOUA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUAS7hAOMA4QDmAOEA5gDhAOMA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEu4QDjAOEA5gDgAPgA4QDjAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBLuEA5ADhAOYA4AD4AOEA4wDhAOUA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUAQjhAOcA4QDmAOEA5QDhAOUAQjgAPcA4QDmAOEA6gDhAOUAS7hAOUA4QDqAOAA9wDhAOUA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEs4QDqAOAA+ADhAOUA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEG4QDmAOEA5gDhAOoAQbgAPcA4QDlAOEA5QBBuEA6QDhAOUA4QDkAEq4QDmAOEA5wDhAOgA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASjhAOYA4QDlAOEA5ADgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEq4AD4AOEA5wDgAPcA4QDlAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUASrhAOkA4QDnAOEA6gDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBBuEA5gDhAOoA4QDoAEo4QDkAOEA5QDgAPgA4ADpAOEA6gDhAOMA4QDkAOEA6gDgAPgA4AD3AOEA6ADhAOgA4QDqAOEA6gDgAPgA4AD3AOEA4wDgAPgA4AD3AOAA9wBKOEA6ADhAOQA4QDlAOAA6QDhAOoA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUARDhAOoA4QDjAOEA4wDhAOcA4QDkAOEA6ADhAOUA4QDmAEs4QDoAOEA4wDhAOoA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEs4AD4AOEA5gDhAOkA4QDjAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEs4QDkAOEA5gDhAOQA4QDjAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEG4QDjAOEA5QDhAOgAQkepATggKQE6qCgpATopAUUpAVgpAUR2A=="#;

    #[test]
    fn tch_parallel_stair_reads_dimensions_from_acadsharp_fixture() {
        let payload = base64::engine::general_purpose::STANDARD
            .decode(PARALLELSTAIR_FIXTURE_B64)
            .expect("fixture base64");
        let (stream_start, _) = find_string_stream(&payload, payload.len() as i64 * 8)
            .expect("string stream");
        let st = read_tch_parallel_stair(&payload, stream_start).expect("parallel stair");
        assert!((st.position[0] - 74840.80355573364).abs() < 1e-6);
        assert!((st.position[1] - 36527.58532666).abs() < 1e-6);
        assert!((st.first_step_offset - 1200.0).abs() < 1e-6);
        assert!((st.tread_depth - 270.0).abs() < 1e-6);
        assert_eq!(st.tread_line_count, 10);
        assert!((st.width - 5000.0).abs() < 1e-6);
        assert!((st.handrail_offset - 1200.0).abs() < 1e-6);
        assert!((st.handrail_band - 60.0).abs() < 1e-6);
    }
}

#[cfg(test)]
mod acadsharp_mountroof_fixture_tests {
    use super::*;
    use base64::Engine;

    const MOUNTROOF_FIXTURE_B64: &str = r#"ChGAxECAxERLLGn5rBGuJAjs7mtJ8hn4QEmewAyAEUAMAAwAEMAMgBGADgALQBGADYANQA0AC0ANAA5ADIAOAAtAEEARgAzAEQALQAwAEUARQA2ADQANQA1ADUAOAA0ADIAMwB9AEs4QDmAOEA5gDhAOQA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEo4QDoAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBBuEA5QDhAOYA4QDlAEG4QDlAOEA6gDhAOoARhUAEQAQgBYAEQAQQBUAEEATQBBAFAAXwBCAEwATwBDAEsAXwBCAEUARwBJAE4AXwBFlQARABCAFgARABBAFQAQQBNAEEAUABfAEIATABPAEMASwBfAEUATgBEAF8ASZ7AEIAMAA3ADEAMwBFADYAQgAtAEEARgBGADYALQA0ADgANwAxAC0AQQAyADcAMwAtADcAOAA5ADYAOAAzADQARAA2ADYANwA2AH0AQbhAOMA4QDlAOEA5wBLOEA6QDhAOYA4QDnAOEA5ADhAOQA4ADsAOEA5ADhAOQA4QDkAOEA5ADhAOQA4QDkAOEA5ADhAOQA4QDkAOEA5ADhAOQA4QDkAOEA5ADhAOQA4QDkAOEA5ABKOEA4wDhAOQA4QDlAOAA7ADhAOQA4QDkAOEA5ADhAOQA4QDkAOEA5ADhAOQA4QDkAOEA5ADhAOQA4QDkAOEA5ADhAOQA4QDkAOEA5ADhAOQASjhAOgA4QDkAOAA9QDgAOwA4QDkAOEA5ADhAOQA4QDkAOEA5ADhAOQA4QDkAOEA5ADhAOQA4QDkAOEA5ADhAOQA4QDkAOEA5ADhAOQA4QDkAEG4AD1AOEA5ADhAOMAQbhAOUA4QDkAOAA9gBBuEA5wDhAOQA4QDnAEo4QDoAOEA5QDhAOkA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBLuAA9wDhAOgA4AD3AOEA4wDhAOgA4QDlAOAA6QDhAOoA4QDjAOEA6QDhAOoA4QDnAOAA+ADhAOMA4QDqAOEA4wDgAPgA4QDoAOEA5gDhAOoA4QDqAOAA+ADgAPcAS7hAOYA4QDkAOEA6gDhAOMA4QDlAOAA+ADgAOkA4QDoAOEA6ADhAOQA4QDmAOAA+ADhAOoA4AD4AOEA5gDhAOQA4QDlAOAA+ADhAOUA4QDnAOEA5QDhAOQA4QDpAEo4AD4AOEA5gDhAOUA4ADpAOEA5QDgAPcA4QDlAOAA+ADhAOgA4AD4AOEA5gDhAOUA4QDqAOEA5wDhAOoA4QDjAOEA5ADhAOQA4QDmAOAA+ABLOEA6gDhAOcA4QDjAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBKOEA5gDhAOUA4QDpAOAA6QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUAS7hAOQA4QDkAOEA6QDhAOUA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEu4QDmAOEA5gDhAOcA4QDmAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBBuEA4wDhAOUA4QDkAPAtqQE3ICgoKChI"#;

    #[test]
    fn tch_mount_roof_reads_position_and_eight_values_from_acadsharp_fixture() {
        let payload = base64::engine::general_purpose::STANDARD
            .decode(MOUNTROOF_FIXTURE_B64)
            .expect("fixture base64");
        let (stream_start, _) = find_string_stream(&payload, payload.len() as i64 * 8)
            .expect("string stream");
        let r = read_tch_mount_roof(&payload, stream_start, 0).expect("mount roof");
        assert!((r.position[0] - 98719.14292519883).abs() < 1e-4);
        assert!((r.position[1] - 37078.05012501533).abs() < 1e-4);
        assert!((r.angle - 0.0).abs() < 1e-9);
        assert!((r.axial_length - 7270.524569252972).abs() < 1e-3);
        assert!((r.span - 3209.7731959130906).abs() < 1e-3);
        assert!((r.step - 1.080979105652332).abs() < 1e-6);
        assert!((r.edge_distance - 600.0).abs() < 1e-6);
        assert!((r.stored_length - 0.0).abs() < 1e-9);
        assert!((r.height - 3000.0).abs() < 1e-6);
        assert!((r.wall_height - 1100.0).abs() < 1e-6);
    }
}

#[cfg(test)]
mod acadsharp_drawingindex_fixture_tests {
    use super::*;
    use base64::Engine;

    const DRAWINGINDEX_FIXTURE_B64: &str = r#"ChFAXIAAAAAAAABzAQORVA5CEFAAAAAAAACRAQUAAAAAAAAIkBBQAAAAAAAAcwEDQFA5A4EEQMRFPT7DLFl2kAAudgrRQ70QEmewBGADgARgAwAEYAMQAyAEYALQA5ADMAOAA5AC0ANAA5AEYAQwAtADgAMwA1AEQALQA4AEMAOAA2AEMANgBFAEUARQBFAEQAQgB9AEs4QDlAOEA5gDhAOQA4QDlAOEA5QDgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEo4QDoAOEA5QDgAPgA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBBuEA5wDhAOUA4AD4AEFWQC5ZRFU3Y27eUYVABEAEIAWABEAEEAVABBAE0AQQBQAF8AQgBMAE8AQwBLAF8AQgBFAEcASQBOAF8AQVUADIAMABkADEAQVUADIAMABkADIAQZUADIAMABkADIANwBBVQAMgAwAGQAMwBBP5WDVSTj2VRQVUADIAMABkADQAQVUADIAMABkADUAQVUADIAMABkADYAQVUADIAMABkADcAQVUADIAMABkADgAQVUADIAMABkADkARZUAEQAQgBYAEQAQQBUAEEATQBBAFAAXwBCAEwATwBDAEsAXwBFAE4ARABfAEmewBCADAANwAxADMARQA2AEIALQBBAEYARgA2AC0ANAA4ADcAMQAtAEEAMgA3ADMALQA3ADgAOQA2ADgAMwA0AEQANgA2ADcANgB9AEG4QDnAOEA5QDhAOcASjhAOgA4QDkAOAA+ADgAOkA4QDqAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEo4QDkAOEA5QDhAOUA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBBuEA6gDhAOgA4QDpAEo4AD4AOEA6ADhAOgA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBKOEA5ADhAOUA4AD4AOAA6QDhAOoA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUAQExAJBDEAOgAyADAASjhAOUA4QDkAOAA9wDgAOkA4QDqAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEo4AD3AOAA+ADhAOQA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QBBuEA5gDhAOYA4QDoAEG4QDoAOEA4wDhAOkASjgAPcA4QDlAOAA+ADgAOkA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAEo4QDnAOEA5wDgAPgA4ADpAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QDhAOUA4QDlAOEA5QAcKKkBQykBWCkB0ikBQykBWHJ"#;

    #[test]
    fn tch_drawing_index_reads_circle_and_texts_from_acadsharp_fixture() {
        let payload = base64::engine::general_purpose::STANDARD
            .decode(DRAWINGINDEX_FIXTURE_B64)
            .expect("fixture base64");
        let (stream_start, _) = find_string_stream(&payload, payload.len() as i64 * 8)
            .expect("string stream");
        let di = read_tch_drawing_index(&payload, stream_start).expect("drawing index");
        assert!((di.scale - 100.0).abs() < 1e-6);
        assert!((di.radius - 700.0).abs() < 1e-6);
        assert!((di.center[0] - 82148.3232047297).abs() < 1e-3);
        assert!((di.center[1] - 27030.766417492254).abs() < 1e-3);
        assert_eq!(di.index_label.as_deref(), Some("1"));
        assert_eq!(di.drawing_label.as_deref(), Some(""));
        assert_eq!(di.scale_text.as_deref(), Some("1:20"));
        assert!((di.scale_text_point[0] - 83048.3232047297).abs() < 1e-3);
        assert!((di.scale_text_point[1] - 26330.766417492254).abs() < 1e-3);
    }
}

/// Bit offset of the class-specific payload inside the raw merged object data:
/// where the reader sits after the common entity data has been consumed.
/// Re-reads the common preamble with acadrust's own reader to recover the
/// position that acadrust does not expose on the unknown-entity record.
pub fn common_payload_start(raw: &[u8], handle_bits: i64, version: acadrust::types::DxfVersion) -> Option<i64> {
    use acadrust::io::dwg::dwg_stream_readers::object_reader::DwgObjectReader;
    let objects = DwgObjectReader::new(Vec::new(), version, Default::default()).ok()?;
    let (type_code, mut reader) = objects.read_raw_record(raw, handle_bits).ok()?;
    let _common = objects.read_common_entity_data(&mut reader, type_code);
    Some(reader.main().position_in_bits())
}
