//! Deterministic legacy `TDbSymb` decoders for cross-discipline symbols:
//! `TCH_RUPTURE`, `TCH_INDEXPOINTER`, and `TCH_COORD`.
//!
//! Strictly anchored at precomputed `payload_start = common_payload_start(raw, handle_bits, version)`
//! (`O(1)` time, zero bit-scans, zero heuristics) and verified against paired `_t3.dwg` ground truth:
//! - `TCH_RUPTURE` (`AC1015` `0x05`; `AC1018` `0x02 | 0x03 | 0x05 | 0x06 | 0x08`; `AC1021` `0x05`):
//!   - `tag == 0x02`: 4 raw LE `f64` `(x0, y0, x1, y1)` at `ps + 82`.
//!   - `tag == 0x03`: 4 raw LE `f64` `(x0, y0, x1, y1)` at `ps + 84`.
//!   - `tag == 0x05`: `slot == 0x08` at `ps + 80`, 4 raw LE `f64` at `ps + 94`.
//!   - `tag == 0x06`: empty `TDBXDATAMAP` markers at `ps + 80`, `u8 == 0x01`, 4 raw LE `f64`.
//!   - `tag == 0x08`: `fl6 == 0x20`, `read_tdb_map(0)`, GUID `TV`, `u8 == 0x01`, 4 raw LE `f64`.
//! - `TCH_INDEXPOINTER` (`AC1018`, `tag == 0x03`, `414/414`):
//!   - `ps + 74` 6-bit branch (`0b100000` -> `+82`; `0b001000` -> `BD datum` at `+80`),
//!     `BD d1`, `BD paper_height`, `BD d3`, `16b flags`, two raw LE 2D points `(p1, p2)`,
//!     `BD paper_radius`, `BD angle_rad`, `BD offset`, and GB18030 `TV` `(detail_no, sheet_no)`.
//! - `TCH_COORD` (`AC1018` `0x02 | 0x05 | 0x06 | 0x08`; `AC1021` `0x05`, `497/497`):
//!   - `tag == 0x05`: `slot == 0x08` at `ps + 80`, `6b flags`.
//!   - `tag == 0x06`: empty `TDBXDATAMAP` markers at `ps + 80`, `u8 == 0x03`.
//!   - Body: `BD paper_height`, `BD d3`, `26b sym_flags`, `u8 justify ∈ 0..=3`,
//!     `(p0=anchor, p1=WCS survey coord [Y, X], p2=label_pt)` (`tag == 0x02` omits `p2`).

use crate::domains::tarch::normalize_tarch_label_text;
use crate::domains::tarch_binary::TchBitReader;
use crate::domains::tarch_legacy::read_tdb_empty_markers;
use crate::domains::tarch_legacy_mleader::{
    consume_t6_prefix, open_after_scale, skip_inline_props_s4, skip_tdb_after_46, skip_tdb_empty,
    LEGACY_TAG_06, LEGACY_TAG_08, LEGACY_TAG_T5, LEGACY_TAG_T6, LEGACY_TAG_T8,
    MAX_ABS_SITE_COORD, POST_03, SLOT_EMPTY, SLOT_PROPS, T6_BRANCH_OMIT_DATUM, TDB_AFTER_46_TAG,
};
use crate::protocol::{TarchDecodedEntity, TarchEntityKind};
use acadrust::types::DxfVersion;
use encoding_rs::GB18030;
use std::collections::BTreeMap;

const LEGACY_TAG_07: u64 = 0x07;

#[cfg(test)]
const RUPTURE_T5_OFFSET: i64 = 82;
#[cfg(test)]
const RUPTURE_T6_OFFSET: i64 = 84;
#[cfg(test)]
const RUPTURE_T8_OFFSET: i64 = 94;
const RUPTURE_TAG06_POST: u64 = 0x01;
#[cfg(test)]
const SYMB_SLOT_OFFSET: i64 = 80;
const SYMB_EMPTY_SLOT: u64 = 0x08;
const COORD_TAG06_POST: u64 = 0x03;
const T5_HEADER_BYTE: u64 = 0x01;
const COORD_T5_F1: u64 = 0x01;
const COORD_T5_F2: u64 = 0x30;
const MAX_PAPER_HEIGHT: f64 = 1.0e5;
const MAX_MODEL_HEIGHT: f64 = 1.0e7;
const MAX_ABS_COORD: f64 = 1.0e8;
const MIN_SEG_LEN: f64 = 1.0e-3;
const MAX_TV_LEN: i64 = 256;

#[derive(Debug, Clone, PartialEq)]
pub struct TchLegacyRupture {
    pub start: [f64; 2],
    pub end: [f64; 2],
    pub object_scale: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TchLegacyIndexPointer {
    pub center: [f64; 2],
    pub tail: [f64; 2],
    pub object_scale: f64,
    pub paper_height: f64,
    pub paper_radius: f64,
    pub angle_rad: f64,
    pub detail_no: Option<String>,
    pub sheet_no: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TchLegacyCoord {
    pub points: [[f64; 2]; 3],
    pub object_scale: f64,
    pub paper_height: f64,
    pub justify: u8,
}

pub(crate) fn read_raw_2d(r: &mut TchBitReader<'_>, max_abs: f64) -> Option<[f64; 2]> {
    let x = r.read_raw_double()?;
    let y = r.read_raw_double()?;
    if !x.is_finite() || !y.is_finite() || x.abs() > max_abs || y.abs() > max_abs {
        return None;
    }
    Some([x, y])
}

/// Reject interior NULs and non-whitespace ASCII control bytes so misaligned IEEE-754
/// doubles never decode as silent GB18030 mojibake.
pub(crate) fn is_valid_gb18030_text_bytes(trimmed: &[u8]) -> bool {
    trimmed
        .iter()
        .all(|&b| b != 0 && (b >= 0x20 || matches!(b, b'\t' | b'\n' | b'\r')))
}

pub(crate) fn read_gb18030_optional_tv(r: &mut TchBitReader<'_>) -> Option<Option<String>> {
    let len = r.read_bit_short()?;
    if len == 0 {
        return Some(None);
    }
    if len < 0 || len > MAX_TV_LEN {
        return None;
    }
    let mut bytes = Vec::with_capacity(len as usize);
    for _ in 0..len {
        bytes.push(r.read_bits(8)? as u8);
    }
    let trimmed = bytes.strip_suffix(&[0]).unwrap_or(&bytes);
    if trimmed.is_empty() {
        return Some(None);
    }
    if !is_valid_gb18030_text_bytes(trimmed) {
        return None;
    }
    let decoded = GB18030.decode_without_bom_handling_and_without_replacement(trimmed)?;
    let normalized = normalize_tarch_label_text(&decoded);
    let clean = normalized.trim();
    Some((!clean.is_empty()).then(|| clean.to_string()))
}

pub(crate) fn empty_tarch_entity(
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

fn empty_symbol(dxf_name: &str, decoded_from: &'static str) -> TarchDecodedEntity {
    empty_tarch_entity(dxf_name, TarchEntityKind::Symbol, decoded_from)
}

/// Decode a legacy `TCH_RUPTURE` breakline segment (`tag ∈ {0x02, 0x03, 0x05, 0x06, 0x08}`)
/// advancing sequentially after `object_scale: BD` so `object_scale == 1.0` (2-bit `BD`) aligns.
pub fn read_legacy_rupture(raw: &[u8], payload_start: i64) -> Option<(TchLegacyRupture, u64)> {
    let (mut hr, tag, object_scale) = open_after_scale(raw, payload_start)?;
    let start_bit = match tag {
        LEGACY_TAG_T5 => hr.position.checked_add(8)?,
        LEGACY_TAG_T6 => hr.position.checked_add(10)?,
        LEGACY_TAG_T8 | LEGACY_TAG_07 => {
            let _fl6 = hr.read_bits(6)?;
            if hr.read_bits(8)? != SYMB_EMPTY_SLOT {
                return None;
            }
            hr.position.checked_add(6)?
        }
        LEGACY_TAG_06 => {
            let _fl6 = hr.read_bits(6)?;
            let after_tdb = read_tdb_empty_markers(raw, hr.position).and_then(|after| {
                let mut tr = TchBitReader::new(raw, after);
                (tr.read_bits(8)? == RUPTURE_TAG06_POST).then_some(tr.position)
            });
            if let Some(pos) = after_tdb {
                pos
            } else {
                // AC1027 `tag == 0x06` breaklines reuse the T8 `slot=0x08` header without inline TDB markers.
                if hr.read_bits(8)? != SYMB_EMPTY_SLOT {
                    return None;
                }
                hr.position.checked_add(6)?
            }
        }
        LEGACY_TAG_08 => {
            if hr.read_bits(6)? != T6_BRANCH_OMIT_DATUM {
                return None;
            }
            let _tdb = crate::domains::tarch_legacy_mep::read_tdb_map(&mut hr, 0)?;
            let _guid = read_gb18030_optional_tv(&mut hr)?;
            if hr.read_bits(8)? != RUPTURE_TAG06_POST {
                return None;
            }
            hr.position
        }
        _ => return None,
    };
    let mut r = TchBitReader::new(raw, start_bit);
    let start = read_raw_2d(&mut r, MAX_ABS_COORD)?;
    let end = read_raw_2d(&mut r, MAX_ABS_COORD)?;
    if (end[0] - start[0]).hypot(end[1] - start[1]) < MIN_SEG_LEN {
        return None;
    }
    Some((
        TchLegacyRupture {
            start,
            end,
            object_scale: Some(object_scale),
        },
        tag,
    ))
}

/// Decode a legacy `TCH_INDEXPOINTER` record (`AC1015 0x05`, `AC1018 0x02|0x03|0x05|0x06`).
pub fn read_legacy_index_pointer(
    raw: &[u8],
    payload_start: i64,
) -> Option<(TchLegacyIndexPointer, u64)> {
    let (mut r, tag, object_scale) = open_after_scale(raw, payload_start)?;
    let (paper_height, flag_bits) = match tag {
        LEGACY_TAG_T5 => {
            if r.read_bits(8)? != T5_HEADER_BYTE {
                return None;
            }
            let (ph, _) = r.read_bit_double_strict()?;
            (ph, 16)
        }
        LEGACY_TAG_T6 => {
            consume_t6_prefix(&mut r)?;
            let (ph, _) = r.read_bit_double_strict()?;
            let (d3, _) = r.read_bit_double_strict()?;
            if !d3.is_finite() {
                return None;
            }
            (ph, 16)
        }
        LEGACY_TAG_T8 => {
            if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM {
                return None;
            }
            match r.read_bits(8)? {
                SLOT_EMPTY => {
                    let _fl6 = r.read_bits(6)?;
                }
                SLOT_PROPS => {
                    skip_inline_props_s4(&mut r, false)?;
                    if r.read_bits(8)? != POST_03 {
                        return None;
                    }
                }
                _ => return None,
            }
            let (ph, _) = r.read_bit_double_strict()?;
            let (d3, _) = r.read_bit_double_strict()?;
            if !d3.is_finite() {
                return None;
            }
            (ph, 26)
        }
        LEGACY_TAG_06 => {
            if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM {
                return None;
            }
            let slot_pos = r.position;
            if r.read_bits(8)? == SLOT_PROPS {
                skip_inline_props_s4(&mut r, false)?;
                if r.read_bits(8)? != TDB_AFTER_46_TAG {
                    return None;
                }
                skip_tdb_after_46(&mut r)?;
            } else {
                r.position = slot_pos;
                skip_tdb_empty(raw, &mut r)?;
            }
            if r.read_bits(8)? != POST_03 {
                return None;
            }
            let (ph, _) = r.read_bit_double_strict()?;
            let (d3, _) = r.read_bit_double_strict()?;
            if !d3.is_finite() {
                return None;
            }
            (ph, 26)
        }
        _ => return None,
    };
    if !(paper_height.is_finite() && paper_height > 0.0 && paper_height <= MAX_PAPER_HEIGHT) {
        return None;
    }
    let _flags = r.read_bits(flag_bits)?;
    let center = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
    let tail = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
    let (paper_radius, _) = r.read_bit_double_strict()?;
    let (angle_rad, _) = r.read_bit_double_strict()?;
    let (offset, _) = r.read_bit_double_strict()?;
    if !(paper_radius.is_finite() && paper_radius >= 0.0 && paper_radius <= MAX_PAPER_HEIGHT)
        || !angle_rad.is_finite()
        || !offset.is_finite()
    {
        return None;
    }
    let detail_no = read_gb18030_optional_tv(&mut r)?;
    let sheet_no = read_gb18030_optional_tv(&mut r)?;
    Some((
        TchLegacyIndexPointer {
            center,
            tail,
            object_scale,
            paper_height,
            paper_radius,
            angle_rad,
            detail_no,
            sheet_no,
        },
        tag,
    ))
}

/// Decode a legacy `TCH_COORD` survey coordinate marker (`tag ∈ {0x02, 0x05, 0x06, 0x08}`).
pub fn read_legacy_coord(raw: &[u8], payload_start: i64) -> Option<(TchLegacyCoord, u64)> {
    let (mut r, tag, object_scale) = open_after_scale(raw, payload_start)?;
    if tag == LEGACY_TAG_T5 {
        if r.read_bits(8)? != T5_HEADER_BYTE {
            return None;
        }
        let (paper_height, _) = r.read_bit_double_strict()?;
        if !(paper_height.is_finite() && paper_height > 0.0 && paper_height <= MAX_PAPER_HEIGHT)
            || r.read_bits(8)? != COORD_T5_F1
            || r.read_bits(8)? != COORD_T5_F2
        {
            return None;
        }
        let justify = r.read_bits(8)? as u8;
        if justify > 3 {
            return None;
        }
        let p0 = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
        let p1 = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
        return Some((
            TchLegacyCoord {
                points: [p0, p1, p1],
                object_scale,
                paper_height,
                justify,
            },
            tag,
        ));
    }
    match tag {
        LEGACY_TAG_T8 => {
            if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM || r.read_bits(8)? != SLOT_EMPTY {
                return None;
            }
            let _flags = r.read_bits(6)?;
        }
        LEGACY_TAG_06 => {
            if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM {
                return None;
            }
            skip_tdb_empty(raw, &mut r)?;
            if r.read_bits(8)? != COORD_TAG06_POST {
                return None;
            }
        }
        LEGACY_TAG_08 => {
            let (rot_rad, _) = r.read_bit_double_strict()?;
            if !rot_rad.is_finite() || r.read_bits(4)? != 0 {
                return None;
            }
            skip_tdb_empty(raw, &mut r)?;
            let _guid = read_gb18030_optional_tv(&mut r)?;
            if r.read_bits(8)? != COORD_TAG06_POST {
                return None;
            }
        }
        _ => return None,
    }
    let (paper_height, _) = r.read_bit_double_strict()?;
    let (d3, _) = r.read_bit_double_strict()?;
    if !d3.is_finite()
        || !(paper_height.is_finite() && paper_height > 0.0 && paper_height <= MAX_PAPER_HEIGHT)
    {
        return None;
    }
    let _sym_flags = r.read_bits(26)?;
    let justify = r.read_bits(8)? as u8;
    if justify > 3 {
        return None;
    }
    let p0 = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
    let p1 = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
    let p2 = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
    Some((
        TchLegacyCoord {
            points: [p0, p1, p2],
            object_scale,
            paper_height,
            justify,
        },
        tag,
    ))
}

fn index_pointer_source(version: DxfVersion, tag: u64) -> Option<&'static str> {
    match (version, tag) {
        (DxfVersion::AC1015, LEGACY_TAG_T8) => Some("tch_ac1015_t8_indexpointer"),
        (DxfVersion::AC1018, LEGACY_TAG_T5) => Some("tch_ac1018_t5_indexpointer"),
        (DxfVersion::AC1018, LEGACY_TAG_T6) => Some("tch_ac1018_t6_indexpointer"),
        (DxfVersion::AC1018, LEGACY_TAG_T8) => Some("tch_ac1018_t8_indexpointer"),
        (DxfVersion::AC1018, LEGACY_TAG_06) => Some("tch_ac1018_tag06_indexpointer"),
        _ => None,
    }
}

fn rupture_source(version: DxfVersion, tag: u64) -> Option<&'static str> {
    match (version, tag) {
        (DxfVersion::AC1015, LEGACY_TAG_T8) => Some("tch_ac1015_t8_rupture"),
        (DxfVersion::AC1018, LEGACY_TAG_T5) => Some("tch_ac1018_t5_rupture"),
        (DxfVersion::AC1018, LEGACY_TAG_T6) => Some("tch_ac1018_t6_rupture"),
        (DxfVersion::AC1018, LEGACY_TAG_T8) => Some("tch_ac1018_t8_rupture"),
        (DxfVersion::AC1018, LEGACY_TAG_06) => Some("tch_ac1018_tag06_rupture"),
        (DxfVersion::AC1018, LEGACY_TAG_08) => Some("tch_ac1018_tag08_rupture"),
        (DxfVersion::AC1021, LEGACY_TAG_T8) => Some("tch_ac1021_t8_rupture"),
        (DxfVersion::AC1027, LEGACY_TAG_06) => Some("tch_ac1027_tag06_rupture"),
        (DxfVersion::AC1027, LEGACY_TAG_07) => Some("tch_ac1027_tag07_rupture"),
        _ => None,
    }
}

fn coord_source(version: DxfVersion, tag: u64) -> Option<&'static str> {
    match (version, tag) {
        (DxfVersion::AC1018, LEGACY_TAG_T5) => Some("tch_ac1018_t5_coord"),
        (DxfVersion::AC1018, LEGACY_TAG_T8) => Some("tch_ac1018_t8_coord"),
        (DxfVersion::AC1018, LEGACY_TAG_06) => Some("tch_ac1018_tag06_coord"),
        (DxfVersion::AC1018, LEGACY_TAG_08) => Some("tch_ac1018_tag08_coord"),
        (DxfVersion::AC1021, LEGACY_TAG_T8) => Some("tch_ac1021_t8_coord"),
        _ => None,
    }
}

/// Entry point gated strictly to supported legacy `TCH_RUPTURE`, `TCH_INDEXPOINTER`,
/// and `TCH_COORD` records using a precomputed `payload_start`.
pub fn decode_legacy_symbol(
    dxf_name: &str,
    raw: &[u8],
    payload_start: i64,
    version: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if dxf_name.eq_ignore_ascii_case("TCH_RUPTURE") {
        let (rup, tag) = read_legacy_rupture(raw, payload_start)?;
        let source = rupture_source(version, tag)?;
        let mut dec = empty_symbol(dxf_name, source);
        dec.start = Some(rup.start);
        dec.end = Some(rup.end);
        dec.center = Some([
            0.5 * (rup.start[0] + rup.end[0]),
            0.5 * (rup.start[1] + rup.end[1]),
        ]);
        dec.points = vec![rup.start, rup.end];
        if let Some(sc) = rup.object_scale {
            dec.object_scale = Some(sc);
            dec.object_scale_source = Some("inline_object_scale".to_string());
        }
        return Some(dec);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_INDEXPOINTER") {
        let (ptr, tag) = read_legacy_index_pointer(raw, payload_start)?;
        let source = index_pointer_source(version, tag)?;
        let model_height = ptr.paper_height * ptr.object_scale;
        if !(model_height.is_finite() && model_height > 0.0 && model_height < MAX_MODEL_HEIGHT) {
            return None;
        }
        let mut dec = empty_symbol(dxf_name, source);
        dec.center = Some(ptr.center);
        dec.start = Some(ptr.center);
        dec.end = Some(ptr.tail);
        dec.points = vec![ptr.center, ptr.tail];
        dec.height = Some(model_height);
        dec.rotation_deg = Some(ptr.angle_rad.to_degrees());
        dec.object_scale = Some(ptr.object_scale);
        dec.object_scale_source = Some("inline_object_scale".to_string());
        dec.properties
            .insert("paper_radius".to_string(), Some(format!("{:.3}", ptr.paper_radius)));
        if let Some(d) = ptr.detail_no {
            dec.properties.insert("detail_no".to_string(), Some(d));
        }
        if let Some(s) = ptr.sheet_no {
            dec.properties.insert("sheet_no".to_string(), Some(s));
        }
        dec.label = match (
            dec.properties.get("detail_no").and_then(|v| v.as_deref()),
            dec.properties.get("sheet_no").and_then(|v| v.as_deref()),
        ) {
            (Some(d), Some(s)) => Some(format!("{d}/{s}")),
            (Some(d), None) => Some(d.to_string()),
            (None, Some(s)) => Some(s.to_string()),
            (None, None) => None,
        };
        return Some(dec);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_COORD") {
        let (coord, tag) = read_legacy_coord(raw, payload_start)?;
        let source = coord_source(version, tag)?;
        let model_height = coord.paper_height * coord.object_scale;
        if !(model_height.is_finite() && model_height > 0.0 && model_height < MAX_MODEL_HEIGHT) {
            return None;
        }
        let [p0, p1, p2] = coord.points;
        let mut dec = empty_symbol(dxf_name, source);
        dec.start = Some(p0);
        dec.center = Some(p0);
        if tag == LEGACY_TAG_T5 {
            dec.end = None;
            dec.points = Vec::new();
        } else {
            dec.end = Some(p2);
            dec.points = vec![p0, p2];
            dec.properties
                .insert("label_pt".to_string(), Some(format!("{:.3},{:.3}", p2[0], p2[1])));
        }
        dec.label = Some(format!("X={:.3}\nY={:.3}", p1[1], p1[0]));
        dec.height = Some(model_height);
        dec.object_scale = Some(coord.object_scale);
        dec.object_scale_source = Some("inline_object_scale".to_string());
        dec.properties
            .insert("survey_x".to_string(), Some(format!("{:.3}", p1[1])));
        dec.properties
            .insert("survey_y".to_string(), Some(format!("{:.3}", p1[0])));
        dec.properties
            .insert("justify".to_string(), Some(coord.justify.to_string()));
        return Some(dec);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    struct BitWriter {
        bits: Vec<u8>,
    }

    impl BitWriter {
        fn new() -> Self {
            Self { bits: Vec::new() }
        }
        fn push_bits(&mut self, value: u64, count: usize) {
            for i in (0..count).rev() {
                self.bits.push(((value >> i) & 1) as u8);
            }
        }
        fn push_zeros(&mut self, count: usize) {
            self.bits.resize(self.bits.len() + count, 0);
        }
        fn push_u8(&mut self, b: u8) {
            self.push_bits(b as u64, 8);
        }
        fn push_raw_double(&mut self, v: f64) {
            for b in v.to_le_bytes() {
                self.push_u8(b);
            }
        }
        fn push_bit_double(&mut self, v: f64) {
            if v == 0.0 {
                self.push_bits(2, 2);
            } else if v == 1.0 {
                self.push_bits(1, 2);
            } else {
                self.push_bits(0, 2);
                self.push_raw_double(v);
            }
        }
        fn push_bit_short(&mut self, v: u16) {
            if v == 0 {
                self.push_bits(2, 2);
            } else if v <= 255 {
                self.push_bits(1, 2);
                self.push_u8(v as u8);
            } else {
                self.push_bits(0, 2);
                self.push_u8((v & 0xff) as u8);
                self.push_u8((v >> 8) as u8);
            }
        }
        fn push_tv(&mut self, bytes: &[u8]) {
            self.push_bit_short(bytes.len() as u16);
            for &b in bytes {
                self.push_u8(b);
            }
        }
        fn into_bytes(self) -> Vec<u8> {
            let mut out = vec![0u8; self.bits.len().div_ceil(8)];
            for (i, bit) in self.bits.iter().enumerate() {
                if *bit != 0 {
                    out[i >> 3] |= 1 << (7 - (i & 7));
                }
            }
            out
        }
    }

    #[test]
    fn decodes_legacy_rupture_across_tags_and_rejects_degenerate_line() {
        let ps = 8i64;
        for (tag, ver, off, expect_src) in [
            (LEGACY_TAG_T5, DxfVersion::AC1018, RUPTURE_T5_OFFSET, "tch_ac1018_t5_rupture"),
            (LEGACY_TAG_T6, DxfVersion::AC1018, RUPTURE_T6_OFFSET, "tch_ac1018_t6_rupture"),
            (LEGACY_TAG_T8, DxfVersion::AC1015, RUPTURE_T8_OFFSET, "tch_ac1015_t8_rupture"),
            (LEGACY_TAG_T8, DxfVersion::AC1021, RUPTURE_T8_OFFSET, "tch_ac1021_t8_rupture"),
            (LEGACY_TAG_07, DxfVersion::AC1027, RUPTURE_T8_OFFSET, "tch_ac1027_tag07_rupture"),
        ] {
            let mut w = BitWriter::new();
            w.push_zeros(ps as usize);
            w.push_u8(tag as u8);
            w.push_bit_double(100.0);
            if tag == LEGACY_TAG_T8 || tag == LEGACY_TAG_07 {
                w.push_zeros((ps + SYMB_SLOT_OFFSET - w.bits.len() as i64) as usize);
                w.push_u8(SYMB_EMPTY_SLOT as u8);
            }
            w.push_zeros((ps + off - w.bits.len() as i64) as usize);
            for v in [955_786.5, 580_790.13, 946_816.31, 580_790.13] {
                w.push_raw_double(v);
            }
            let bytes = w.into_bytes();
            let dec = decode_legacy_symbol("TCH_RUPTURE", &bytes, ps, ver).expect("rupture");
            assert_eq!(dec.decoded_from, expect_src);
            assert_eq!(dec.start, Some([955_786.5, 580_790.13]));
            assert_eq!(dec.end, Some([946_816.31, 580_790.13]));
            if tag == LEGACY_TAG_07 {
                assert!(decode_legacy_symbol("TCH_RUPTURE", &bytes, ps, DxfVersion::AC1018).is_none());
            }
        }

        let mut w6 = BitWriter::new();
        w6.push_zeros(ps as usize);
        w6.push_u8(LEGACY_TAG_06 as u8);
        w6.push_bit_double(50.0);
        w6.push_zeros((ps + SYMB_SLOT_OFFSET - w6.bits.len() as i64) as usize);
        w6.push_bits(0x02, 6);
        w6.push_tv(b"TDBXDATAMAP_BLOCK_BEGIN_\0");
        w6.push_tv(b"TDBXDATAMAP_BLOCK_END_\0");
        w6.push_u8(RUPTURE_TAG06_POST as u8);
        for v in [100.0, 200.0, 100.0, 200.0] {
            w6.push_raw_double(v);
        }
        assert!(read_legacy_rupture(&w6.into_bytes(), ps).is_none());
    }

    #[test]
    fn decodes_t6_index_pointer_and_coord_symbols_with_negative_guards() {
        let ps = 8i64;
        let mut wi = BitWriter::new();
        wi.push_zeros(ps as usize);
        wi.push_u8(LEGACY_TAG_T6 as u8);
        wi.push_bit_double(100.0);
        wi.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        wi.push_bits(0, 2);
        wi.push_bit_double(0.0);
        wi.push_bit_double(3.5);
        wi.push_bit_double(0.0);
        wi.push_bits(0x0100, 16);
        for v in [939_810.74, 553_553.86, 938_830.56, 551_864.23] {
            wi.push_raw_double(v);
        }
        wi.push_bit_double(5.0);
        wi.push_bit_double(0.0);
        wi.push_bit_double(100.0);
        wi.push_tv(b"-\0");
        wi.push_tv(b"94\0");
        let idx_bytes = wi.into_bytes();
        let di = decode_legacy_symbol("TCH_INDEXPOINTER", &idx_bytes, ps, DxfVersion::AC1018)
            .expect("index pointer");
        assert_eq!(di.decoded_from, "tch_ac1018_t6_indexpointer");
        assert_eq!(di.label.as_deref(), Some("-/94"));
        assert_eq!(di.center, Some([939_810.74, 553_553.86]));
        assert_eq!(di.end, Some([938_830.56, 551_864.23]));
        assert!(decode_legacy_symbol("TCH_INDEXPOINTER", &idx_bytes, ps, DxfVersion::AC1021).is_none());

        let build_coord = |tag: u64, justify: u8| -> Vec<u8> {
            let mut wc = BitWriter::new();
            wc.push_zeros(ps as usize);
            wc.push_u8(tag as u8);
            wc.push_bit_double(0.5);
            wc.push_bits(T6_BRANCH_OMIT_DATUM, 6);
            if tag == LEGACY_TAG_T8 {
                wc.push_u8(SYMB_EMPTY_SLOT as u8);
                wc.push_bits(0x03, 6);
            } else {
                wc.push_bits(0x02, 6);
                wc.push_tv(b"TDBXDATAMAP_BLOCK_BEGIN_\0");
                wc.push_tv(b"TDBXDATAMAP_BLOCK_END_\0");
                wc.push_u8(COORD_TAG06_POST as u8);
            }
            wc.push_bit_double(3.5);
            wc.push_bit_double(0.0);
            wc.push_bits(0, 26);
            wc.push_u8(justify);
            for v in [
                532_931.935, 4_188_023.704, 532_931.935, 4_188_023.704, 532_927.67, 4_188_033.334,
            ] {
                wc.push_raw_double(v);
            }
            wc.into_bytes()
        };
        let dc5 = decode_legacy_symbol("TCH_COORD", &build_coord(LEGACY_TAG_T8, 1), ps, DxfVersion::AC1021)
            .expect("ac1021 coord");
        assert_eq!(dc5.decoded_from, "tch_ac1021_t8_coord");
        // p1 holds WCS survey coordinates [Y, X] and must NOT appear in geometry points.
        assert_eq!(
            dc5.points,
            vec![[532_931.935, 4_188_023.704], [532_927.67, 4_188_033.334]]
        );
        assert_eq!(dc5.end, Some([532_927.67, 4_188_033.334]));
        assert_eq!(
            dc5.label.as_deref(),
            Some("X=4188023.704\nY=532931.935")
        );
        assert_eq!(
            dc5.properties.get("survey_x").and_then(|v| v.as_deref()),
            Some("4188023.704")
        );
        assert_eq!(
            dc5.properties.get("survey_y").and_then(|v| v.as_deref()),
            Some("532931.935")
        );
        assert_eq!(
            dc5.properties.get("label_pt").and_then(|v| v.as_deref()),
            Some("532927.670,4188033.334")
        );
        let dc6 = decode_legacy_symbol("TCH_COORD", &build_coord(LEGACY_TAG_06, 0), ps, DxfVersion::AC1018)
            .expect("tag06 coord");
        assert_eq!(dc6.decoded_from, "tch_ac1018_tag06_coord");
        assert!(read_legacy_coord(&build_coord(LEGACY_TAG_T8, 9), ps).is_none());

        // TCH_COORD tag == 0x02 carries only (p0, p1) with no elbow/label point.
        let mut wc2 = BitWriter::new();
        wc2.push_zeros(ps as usize);
        wc2.push_u8(LEGACY_TAG_T5 as u8);
        wc2.push_bit_double(100.0);
        wc2.push_u8(T5_HEADER_BYTE as u8);
        wc2.push_bit_double(3.5);
        wc2.push_u8(COORD_T5_F1 as u8);
        wc2.push_u8(COORD_T5_F2 as u8);
        wc2.push_u8(2);
        for v in [10.0, 20.0, 123_456.789, 4_567_890.123] {
            wc2.push_raw_double(v);
        }
        let dc2 = decode_legacy_symbol("TCH_COORD", &wc2.into_bytes(), ps, DxfVersion::AC1018)
            .expect("t5 coord");
        assert_eq!(dc2.decoded_from, "tch_ac1018_t5_coord");
        assert_eq!(dc2.start, Some([10.0, 20.0]));
        assert_eq!(dc2.end, None);
        assert!(dc2.points.is_empty());
        assert_eq!(
            dc2.label.as_deref(),
            Some("X=4567890.123\nY=123456.789")
        );
        assert!(!dc2.properties.contains_key("label_pt"));

        // TCH_RUPTURE tag == 0x08 with non-empty TDBXDATAMAP and GUID.
        let build_rup08 = |post: u8| -> Vec<u8> {
            let mut wr = BitWriter::new();
            wr.push_zeros(ps as usize);
            wr.push_u8(LEGACY_TAG_08 as u8);
            wr.push_bit_double(100.0);
            wr.push_bits(T6_BRANCH_OMIT_DATUM, 6);
            wr.push_bits(0x02, 6);
            wr.push_tv(b"TDBXDATAMAP_BLOCK_BEGIN_\0");
            wr.push_tv(b"K\0");
            wr.push_bit_short(0x08);
            wr.push_tv(b"V\0");
            wr.push_tv(b"TDBXDATAMAP_BLOCK_END_\0");
            wr.push_tv(b"{fedcba98-7654-3210-fedc-ba9876543210}\0");
            wr.push_u8(post);
            for v in [100.0, 200.0, 900.0, 200.0] {
                wr.push_raw_double(v);
            }
            wr.into_bytes()
        };
        let dr8 = decode_legacy_symbol(
            "TCH_RUPTURE",
            &build_rup08(RUPTURE_TAG06_POST as u8),
            ps,
            DxfVersion::AC1018,
        )
        .expect("tag08 rupture");
        assert_eq!(dr8.decoded_from, "tch_ac1018_tag08_rupture");
        assert_eq!(dr8.start, Some([100.0, 200.0]));
        assert_eq!(dr8.end, Some([900.0, 200.0]));
        assert!(read_legacy_rupture(&build_rup08(0x03), ps).is_none());
    }
}
