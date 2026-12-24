//! Deterministic legacy `TDbSymb` decoders for annotation symbols:
//! `TCH_ARROW`, `TCH_DRAWINGINDEX`, and `TCH_DRAWINGNAME`.
//!
//! Strictly anchored at precomputed `payload_start = common_payload_start(raw, handle_bits, version)`
//! (`O(1)` time, zero bit-scans, zero heuristics) and verified against paired `_t3.dwg` ground truth:
//! - `TCH_ARROW` (`AC1015` `0x05`; `AC1018` `0x03 | 0x05 | 0x06`):
//!   - `tag == 0x03`: `ps + 74` 6-bit branch (`0b100000` -> `+82`; `0b001000` -> `BD datum` at `+80`),
//!     `BD d1`, `BD paper_height`, `BD d3`, `16b sym_flags`.
//!   - `tag == 0x05`: `slot == 0x08` at `ps + 80`, `6b flags`, `BD paper_height`, `BD d3`,
//!     `26b sym_flags`.
//!   - `tag == 0x06`: empty `TDBXDATAMAP` markers at `ps + 80`, `u8 == 0x03`, `BD paper_height`,
//!     `BD d3`, `26b sym_flags`.
//!   - Body: GB18030 `TV label`, `BD3 param_or_anchor`, `u8 == 0x00`, `BS vertex_count (1..=16)`,
//!     `v0 = RD2`, `(vertex_count - 1)` × `(BD bulge, RD2 vi)`. Curved segments reuse
//!     `cad_kernel::curves::append_bulge_arc_pts`.
//! - `TCH_DRAWINGINDEX` (`AC1015` `0x05`; `AC1018` `0x02 | 0x03 | 0x05 | 0x06`):
//!   - `tag == 0x02`: `u8 == 0x01` at `ps + 74`, `BD paper_height`, `u8 flags`, `RD2 center`,
//!     `BD paper_radius`, `BD offset`, `TV detail_no`.
//!   - `tag == 0x03`: `ps + 74` 6-bit branch, `BD d1`, `BD paper_height`, `BD d3`, `8b flags`,
//!     `RD2 center`, `BD paper_radius`, `BD offset`, `TV detail_no`, `TV sheet_no`.
//!   - `tag == 0x05`: `slot == 0x08` at `ps + 80`, `6b flags`, `BD paper_height`, `BD d3`,
//!     `18b flags`, `RD2 center`, `BD paper_radius`, `BD offset`, `TV detail_no`, `TV sheet_no`
//!     (and `AC1015` optional trailing `TV scale_label`).
//!   - `tag == 0x06`: empty `TDBXDATAMAP` markers at `ps + 80`, `u8 == 0x03`, `BD paper_height`,
//!     `BD d3`, `18b flags`, `RD2 center`, `BD paper_radius`, `BD offset`, `TV detail_no`,
//!     `TV sheet_no`.
//! - `TCH_DRAWINGNAME` (`AC1015` `0x05`; `AC1018` `0x05 | 0x06 | 0x08`):
//!   - `tag == 0x05`: `u8 == 0x09` at `ps + 80`, `14b flags`.
//!   - `tag == 0x06`: empty `TDBXDATAMAP` markers at `ps + 80`, `u8 == 0x40`, `8b flags`.
//!   - `tag == 0x08`: empty `TDBXDATAMAP` markers at `ps + 80`, `TV class_guid`, `u8 == 0x40`,
//!     `8b flags`.
//!   - Body: optional 128-bit GUID when `(flags & 0x20) == 0`, `TV title`, `TV scale_label`,
//!     `BD d0`, `BD paper_height`, 66-bit style header, `BD d1`, `BD d2`, `2b style_a`,
//!     `2b has_opt_u8` (`0` -> none, `2` -> `u8`), `9b sentinel == 0b100000111`, `BD3 anchor`.

use crate::domains::tarch_binary::TchBitReader;
use crate::domains::tarch_legacy_mleader::{
    consume_t6_prefix, open_after_scale, skip_inline_props_s4, skip_tdb_after_46, skip_tdb_empty,
    LEGACY_TAG_06, LEGACY_TAG_08, LEGACY_TAG_T5, LEGACY_TAG_T6, LEGACY_TAG_T8,
    MAX_ABS_SITE_COORD, POST_03, SLOT_EMPTY, SLOT_PROPS, T6_BRANCH_OMIT_DATUM, TDB_AFTER_46_TAG,
};
use crate::domains::tarch_legacy_symb::{
    empty_tarch_entity, read_gb18030_optional_tv, read_raw_2d,
};
use crate::protocol::{TarchDecodedEntity, TarchEntityKind};
use acadrust::types::DxfVersion;

const LEGACY_TAG_T7: u64 = 0x04;
const T4_PAD12_ARROW: u64 = 0x003;
const T5_HEADER_BYTE: u64 = 0x01;
const DRAWINGNAME_T8_SLOT: u64 = 0x09;
const DRAWINGNAME_TAG06_POST: u64 = 0x40;
const DRAWINGNAME_T4_HDR12: u64 = 0x040;
const DRAWINGNAME_T4_FL2: u64 = 0b01;
const DRAWINGNAME_T8_FL8: u64 = 0x03;
const DRAWINGNAME_T6_FL2: u64 = 0b11;
const ARROW_ZOLI_SYM_FLAGS: u64 = 0x0305_0241;
const DRAWINGNAME_STYLE_HDR_BITS: usize = 66;
const DRAWINGNAME_SENTINEL_9B: u64 = 0b100000111;
const MAX_ARROW_VERTICES: usize = 16;
const MAX_PAPER_HEIGHT: f64 = 1.0e5;
const MAX_MODEL_HEIGHT: f64 = 1.0e7;

#[derive(Debug, Clone, PartialEq)]
pub struct TchLegacyArrow {
    pub points: Vec<[f64; 2]>,
    pub object_scale: f64,
    pub paper_height: f64,
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TchLegacyDrawingIndex {
    pub center: [f64; 2],
    pub object_scale: f64,
    pub paper_height: f64,
    pub paper_radius: f64,
    pub detail_no: Option<String>,
    pub sheet_no: Option<String>,
    pub scale_label: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TchLegacyDrawingName {
    pub anchor: [f64; 2],
    pub object_scale: f64,
    pub paper_height: f64,
    pub title: String,
    pub scale_label: Option<String>,
}

fn valid_paper_height(h: f64) -> bool {
    h.is_finite() && h > 0.0 && h <= MAX_PAPER_HEIGHT
}

fn read_bd3_strict(r: &mut TchBitReader<'_>) -> Option<[f64; 3]> {
    let (x, _) = r.read_bit_double_strict()?;
    let (y, _) = r.read_bit_double_strict()?;
    let (z, _) = r.read_bit_double_strict()?;
    if !x.is_finite() || !y.is_finite() || !z.is_finite() {
        return None;
    }
    Some([x, y, z])
}

/// Decode a legacy `TCH_ARROW` directional leader/step arrow (`tag ∈ {0x02, 0x03, 0x04, 0x05, 0x06}`).
pub fn read_legacy_arrow(
    raw: &[u8],
    payload_start: i64,
    version: DxfVersion,
) -> Option<(TchLegacyArrow, u64)> {
    if version == DxfVersion::AC1021 {
        return None;
    }
    let (mut r, tag, object_scale) = open_after_scale(raw, payload_start)?;
    let is_ac1021 = version == DxfVersion::AC1021;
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
        LEGACY_TAG_T7 => {
            if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM || r.read_bits(12)? != T4_PAD12_ARROW {
                return None;
            }
            let (ph, _) = r.read_bit_double_strict()?;
            let (d3, _) = r.read_bit_double_strict()?;
            if !d3.is_finite() {
                return None;
            }
            (ph, 26)
        }
        LEGACY_TAG_T8 => {
            if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM || r.read_bits(8)? != SLOT_EMPTY {
                return None;
            }
            let _fl6 = r.read_bits(6)?;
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
            skip_tdb_empty(raw, &mut r)?;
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
    if !valid_paper_height(paper_height) {
        return None;
    }
    let sym_flags = r.read_bits(flag_bits)?;
    if flag_bits == 26 && sym_flags == ARROW_ZOLI_SYM_FLAGS {
        let mut zoli = [0u8; 4];
        for b in &mut zoli {
            *b = r.read_bits(8)? as u8;
        }
        if &zoli != b"ZOLI" {
            return None;
        }
    }
    let label = if is_ac1021 {
        None
    } else {
        read_gb18030_optional_tv(&mut r)?
    };
    let _anchor_or_param = read_bd3_strict(&mut r)?;
    if r.read_bits(8)? != 0 {
        return None;
    }
    let raw_count = r.read_bit_short()?;
    if raw_count < 1 || raw_count as usize > MAX_ARROW_VERTICES {
        return None;
    }
    let count = raw_count as usize;
    let mut prev = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
    let mut points = Vec::with_capacity(count);
    points.push(prev);
    for _ in 1..count {
        let (bulge, _) = r.read_bit_double_strict()?;
        if !bulge.is_finite() {
            return None;
        }
        let next = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
        if bulge.abs() > 0.0 {
            cad_kernel::curves::append_bulge_arc_pts(&mut points, prev, next, bulge);
        }
        points.push(next);
        prev = next;
    }
    Some((
        TchLegacyArrow {
            points,
            object_scale,
            paper_height,
            label,
        },
        tag,
    ))
}

/// Decode a legacy `TCH_DRAWINGINDEX` detail/sheet index bubble (`tag ∈ {0x02, 0x03, 0x05, 0x06, 0x08}`).
pub fn read_legacy_drawing_index(
    raw: &[u8],
    payload_start: i64,
    version: DxfVersion,
) -> Option<(TchLegacyDrawingIndex, u64)> {
    let (mut r, tag, object_scale) = open_after_scale(raw, payload_start)?;
    let (paper_height, flag_bits) = match tag {
        LEGACY_TAG_T5 => {
            if r.read_bits(8)? != T5_HEADER_BYTE {
                return None;
            }
            let (ph, _) = r.read_bit_double_strict()?;
            (ph, 8)
        }
        LEGACY_TAG_T6 => {
            consume_t6_prefix(&mut r)?;
            let (ph, _) = r.read_bit_double_strict()?;
            let (d3, _) = r.read_bit_double_strict()?;
            if !d3.is_finite() {
                return None;
            }
            (ph, 8)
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
            (ph, 18)
        }
        LEGACY_TAG_06 | LEGACY_TAG_08 => {
            if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM {
                return None;
            }
            let slot_pos = r.position;
            if tag == LEGACY_TAG_08 && r.read_bits(8)? == SLOT_PROPS {
                skip_inline_props_s4(&mut r, false)?;
                if r.read_bits(8)? != TDB_AFTER_46_TAG {
                    return None;
                }
                skip_tdb_after_46(&mut r)?;
            } else {
                r.position = slot_pos;
                skip_tdb_empty(raw, &mut r)?;
            }
            if tag == LEGACY_TAG_08 {
                let _guid = read_gb18030_optional_tv(&mut r)?;
            }
            if r.read_bits(8)? != POST_03 {
                return None;
            }
            let (ph, _) = r.read_bit_double_strict()?;
            let (d3, _) = r.read_bit_double_strict()?;
            if !d3.is_finite() {
                return None;
            }
            (ph, 18)
        }
        _ => return None,
    };
    if !valid_paper_height(paper_height) {
        return None;
    }
    let _flags = r.read_bits(flag_bits)?;
    let center = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
    let (paper_radius, _) = r.read_bit_double_strict()?;
    let (offset, _) = r.read_bit_double_strict()?;
    if !(paper_radius.is_finite() && paper_radius >= 0.0 && paper_radius <= MAX_PAPER_HEIGHT)
        || !offset.is_finite()
    {
        return None;
    }
    let detail_no = read_gb18030_optional_tv(&mut r)?;
    let sheet_no = if tag == LEGACY_TAG_T5 {
        None
    } else {
        read_gb18030_optional_tv(&mut r)?
    };
    let scale_label = if tag == LEGACY_TAG_T8 && version == DxfVersion::AC1015 {
        read_gb18030_optional_tv(&mut r)?
    } else {
        None
    };
    Some((
        TchLegacyDrawingIndex {
            center,
            object_scale,
            paper_height,
            paper_radius,
            detail_no,
            sheet_no,
            scale_label,
        },
        tag,
    ))
}

/// Decode a legacy `TCH_DRAWINGNAME` view title + scale record (`tag ∈ {0x04, 0x05, 0x06, 0x08}`).
///
/// Header stores constant flag bits (`fl8 == 0x03` / `fl2 == 0b11` / `0b01`) followed directly
/// by `p0: BD3` (no GUID field); `tag == 0x04` omits the trailing `anchor: BD3` and uses `p0`.
pub fn read_legacy_drawing_name(
    raw: &[u8],
    payload_start: i64,
) -> Option<(TchLegacyDrawingName, u64)> {
    let (mut r, tag, object_scale) = open_after_scale(raw, payload_start)?;
    if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM {
        return None;
    }
    let has_anc = match tag {
        LEGACY_TAG_T7 => {
            if r.read_bits(12)? != DRAWINGNAME_T4_HDR12 || r.read_bits(2)? != DRAWINGNAME_T4_FL2 {
                return None;
            }
            false
        }
        LEGACY_TAG_T8 => {
            if r.read_bits(8)? != DRAWINGNAME_T8_SLOT || r.read_bits(8)? != DRAWINGNAME_T8_FL8 {
                return None;
            }
            true
        }
        LEGACY_TAG_06 => {
            skip_tdb_empty(raw, &mut r)?;
            if r.read_bits(8)? != DRAWINGNAME_TAG06_POST || r.read_bits(2)? != DRAWINGNAME_T6_FL2 {
                return None;
            }
            true
        }
        LEGACY_TAG_08 => {
            let _tdb = crate::domains::tarch_legacy_mep::read_tdb_map(&mut r, 0)?;
            let _class_guid = read_gb18030_optional_tv(&mut r)?;
            if r.read_bits(8)? != DRAWINGNAME_TAG06_POST || r.read_bits(2)? != DRAWINGNAME_T6_FL2 {
                return None;
            }
            true
        }
        _ => return None,
    };
    let p0 = read_bd3_strict(&mut r)?;
    let title = read_gb18030_optional_tv(&mut r)??;
    let scale_label = read_gb18030_optional_tv(&mut r)?;
    let (d0, _) = r.read_bit_double_strict()?;
    let (paper_height, _) = r.read_bit_double_strict()?;
    if !d0.is_finite() || !valid_paper_height(paper_height) {
        return None;
    }
    for _ in 0..DRAWINGNAME_STYLE_HDR_BITS {
        let _ = r.read_bits(1)?;
    }
    let (d1, _) = r.read_bit_double_strict()?;
    let (d2, _) = r.read_bit_double_strict()?;
    if !d1.is_finite() || !d2.is_finite() {
        return None;
    }
    let _style_a = r.read_bits(2)?;
    match r.read_bits(2)? {
        0 => {}
        2 => {
            let _ = r.read_bits(8)?;
        }
        _ => return None,
    }
    if r.read_bits(9)? != DRAWINGNAME_SENTINEL_9B {
        return None;
    }
    let anchor = if has_anc { read_bd3_strict(&mut r)? } else { p0 };
    if anchor[0].abs() > MAX_ABS_SITE_COORD || anchor[1].abs() > MAX_ABS_SITE_COORD {
        return None;
    }
    Some((
        TchLegacyDrawingName {
            anchor: [anchor[0], anchor[1]],
            object_scale,
            paper_height,
            title,
            scale_label,
        },
        tag,
    ))
}

fn arrow_source(version: DxfVersion, tag: u64) -> Option<&'static str> {
    match (version, tag) {
        (DxfVersion::AC1015, LEGACY_TAG_T8) => Some("tch_ac1015_t8_arrow"),
        (DxfVersion::AC1018, LEGACY_TAG_T5) => Some("tch_ac1018_t5_arrow"),
        (DxfVersion::AC1018, LEGACY_TAG_T6) => Some("tch_ac1018_t6_arrow"),
        (DxfVersion::AC1018, LEGACY_TAG_T7) => Some("tch_ac1018_t4_arrow"),
        (DxfVersion::AC1018, LEGACY_TAG_T8) => Some("tch_ac1018_t8_arrow"),
        (DxfVersion::AC1018, LEGACY_TAG_06) => Some("tch_ac1018_tag06_arrow"),
        (DxfVersion::AC1021, LEGACY_TAG_T8) => Some("tch_ac1021_t8_arrow"),
        _ => None,
    }
}

fn drawing_index_source(version: DxfVersion, tag: u64) -> Option<&'static str> {
    match (version, tag) {
        (DxfVersion::AC1015, LEGACY_TAG_T8) => Some("tch_ac1015_t8_drawingindex"),
        (DxfVersion::AC1018, LEGACY_TAG_T5) => Some("tch_ac1018_t5_drawingindex"),
        (DxfVersion::AC1018, LEGACY_TAG_T6) => Some("tch_ac1018_t6_drawingindex"),
        (DxfVersion::AC1018, LEGACY_TAG_T8) => Some("tch_ac1018_t8_drawingindex"),
        (DxfVersion::AC1018, LEGACY_TAG_06) => Some("tch_ac1018_tag06_drawingindex"),
        (DxfVersion::AC1018, LEGACY_TAG_08) => Some("tch_ac1018_tag08_drawingindex"),
        _ => None,
    }
}

fn drawing_name_source(version: DxfVersion, tag: u64) -> Option<&'static str> {
    match (version, tag) {
        (DxfVersion::AC1015, LEGACY_TAG_T8) => Some("tch_ac1015_t8_drawingname"),
        (DxfVersion::AC1018, LEGACY_TAG_T7) => Some("tch_ac1018_t4_drawingname"),
        (DxfVersion::AC1018, LEGACY_TAG_T8) => Some("tch_ac1018_t8_drawingname"),
        (DxfVersion::AC1018, LEGACY_TAG_06) => Some("tch_ac1018_tag06_drawingname"),
        (DxfVersion::AC1018, LEGACY_TAG_08) => Some("tch_ac1018_tag08_drawingname"),
        _ => None,
    }
}

fn model_height(paper_height: f64, object_scale: f64) -> Option<f64> {
    let h = paper_height * object_scale;
    (h.is_finite() && h > 0.0 && h < MAX_MODEL_HEIGHT).then_some(h)
}

/// Entry point gated strictly to supported legacy `TCH_ARROW`, `TCH_DRAWINGINDEX`,
/// and `TCH_DRAWINGNAME` records using a precomputed `payload_start`.
pub fn decode_legacy_annot(
    dxf_name: &str,
    raw: &[u8],
    payload_start: i64,
    version: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if dxf_name.eq_ignore_ascii_case("TCH_ARROW") {
        let (arrow, tag) = read_legacy_arrow(raw, payload_start, version)?;
        let source = arrow_source(version, tag)?;
        let h = model_height(arrow.paper_height, arrow.object_scale)?;
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Symbol, source);
        dec.start = arrow.points.first().copied();
        dec.end = arrow.points.last().copied();
        dec.center = dec.start;
        dec.points = arrow.points;
        dec.height = Some(h);
        dec.label = arrow.label;
        dec.object_scale = Some(arrow.object_scale);
        dec.object_scale_source = Some("inline_object_scale".to_string());
        return Some(dec);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_DRAWINGINDEX") {
        let (idx, tag) = read_legacy_drawing_index(raw, payload_start, version)?;
        let source = drawing_index_source(version, tag)?;
        let h = model_height(idx.paper_height, idx.object_scale)?;
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Symbol, source);
        dec.center = Some(idx.center);
        dec.start = Some(idx.center);
        dec.height = Some(h);
        dec.object_scale = Some(idx.object_scale);
        dec.object_scale_source = Some("inline_object_scale".to_string());
        dec.properties
            .insert("paper_radius".to_string(), Some(format!("{:.3}", idx.paper_radius)));
        if let Some(d) = idx.detail_no {
            dec.properties.insert("detail_no".to_string(), Some(d));
        }
        if let Some(s) = idx.sheet_no {
            dec.properties.insert("sheet_no".to_string(), Some(s));
        }
        if let Some(sc) = idx.scale_label {
            dec.properties.insert("scale_label".to_string(), Some(sc));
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
    if dxf_name.eq_ignore_ascii_case("TCH_DRAWINGNAME") {
        let (name, tag) = read_legacy_drawing_name(raw, payload_start)?;
        let source = drawing_name_source(version, tag)?;
        let h = model_height(name.paper_height, name.object_scale)?;
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Text, source);
        dec.center = Some(name.anchor);
        dec.start = Some(name.anchor);
        dec.height = Some(h);
        dec.label = Some(name.title);
        dec.object_scale = Some(name.object_scale);
        dec.object_scale_source = Some("inline_object_scale".to_string());
        if let Some(sc) = name.scale_label {
            dec.properties.insert("scale_label".to_string(), Some(sc));
        }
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
        fn push_empty_tdb(&mut self) {
            self.push_bits(0x02, 6);
            self.push_tv(b"TDBXDATAMAP_BLOCK_BEGIN_\0");
            self.push_tv(b"TDBXDATAMAP_BLOCK_END_\0");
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
    fn decodes_legacy_arrow_and_rejects_empty_vertex_list() {
        let ps = 8i64;
        let build_arrow = |tag: u64, n_verts: u16, bulge: f64| -> Vec<u8> {
            let mut w = BitWriter::new();
            w.push_zeros(ps as usize);
            w.push_u8(tag as u8);
            w.push_bit_double(100.0);
            if tag == LEGACY_TAG_T6 {
                w.push_bits(T6_BRANCH_OMIT_DATUM, 6);
                w.push_bits(0, 2);
                w.push_bit_double(0.0);
                w.push_bit_double(3.5);
                w.push_bit_double(0.0);
                w.push_bits(0x0201, 16);
            } else {
                w.push_bits(T6_BRANCH_OMIT_DATUM, 6);
                if tag == LEGACY_TAG_T8 {
                    w.push_u8(SLOT_EMPTY as u8);
                    w.push_bits(0x03, 6);
                } else {
                    w.push_empty_tdb();
                    w.push_u8(POST_03 as u8);
                }
                w.push_bit_double(3.5);
                w.push_bit_double(0.0);
                w.push_bits(0x0107_0401, 26);
            }
            w.push_tv(b"UP\0");
            w.push_bit_double(1000.0);
            w.push_bit_double(2000.0);
            w.push_bit_double(0.0);
            w.push_u8(0);
            w.push_bit_short(n_verts);
            if n_verts >= 1 {
                w.push_raw_double(1000.0);
                w.push_raw_double(2100.0);
            }
            if n_verts >= 2 {
                w.push_bit_double(bulge);
                w.push_raw_double(1000.0);
                w.push_raw_double(3100.0);
            }
            w.into_bytes()
        };

        let a5 = decode_legacy_annot("TCH_ARROW", &build_arrow(LEGACY_TAG_T8, 2, 0.0), ps, DxfVersion::AC1018)
            .expect("t8 arrow");
        assert_eq!(a5.decoded_from, "tch_ac1018_t8_arrow");
        assert_eq!(a5.label.as_deref(), Some("UP"));
        assert_eq!(a5.points, vec![[1000.0, 2100.0], [1000.0, 3100.0]]);

        let a_arc = decode_legacy_annot("TCH_ARROW", &build_arrow(LEGACY_TAG_T6, 2, 0.5), ps, DxfVersion::AC1018)
            .expect("curved t6 arrow");
        assert_eq!(a_arc.decoded_from, "tch_ac1018_t6_arrow");
        assert!(a_arc.points.len() > 2);

        let a6 = decode_legacy_annot("TCH_ARROW", &build_arrow(LEGACY_TAG_06, 2, 0.0), ps, DxfVersion::AC1018)
            .expect("tag06 arrow");
        assert_eq!(a6.decoded_from, "tch_ac1018_tag06_arrow");

        assert!(read_legacy_arrow(&build_arrow(LEGACY_TAG_T8, 0, 0.0), ps, DxfVersion::AC1018).is_none());
        let mut w21 = BitWriter::new();
        w21.push_zeros(ps as usize);
        w21.push_u8(LEGACY_TAG_T8 as u8);
        w21.push_bit_double(100.0);
        w21.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        w21.push_u8(SLOT_EMPTY as u8);
        w21.push_bits(0x03, 6);
        w21.push_bit_double(3.5);
        w21.push_bit_double(0.0);
        w21.push_bits(0x0107_0401, 26);
        w21.push_bit_double(1000.0);
        w21.push_bit_double(2000.0);
        w21.push_bit_double(0.0);
        w21.push_u8(0);
        w21.push_bit_short(2);
        w21.push_raw_double(1000.0);
        w21.push_raw_double(2100.0);
        w21.push_bit_double(0.0);
        w21.push_raw_double(1000.0);
        w21.push_raw_double(3100.0);
        // [P2-5]: AC1021 TCH_ARROW is owned exclusively by `tarch_legacy_ac1021` (`ss_start`-anchored).
        assert!(decode_legacy_annot("TCH_ARROW", &w21.into_bytes(), ps, DxfVersion::AC1021).is_none());
    }

    #[test]
    fn decodes_legacy_drawing_index_and_drawing_name_with_guards() {
        let ps = 8i64;
        let mut wi = BitWriter::new();
        wi.push_zeros(ps as usize);
        wi.push_u8(LEGACY_TAG_T8 as u8);
        wi.push_bit_double(20.0);
        wi.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        wi.push_u8(SLOT_EMPTY as u8);
        wi.push_bits(0x03, 6);
        wi.push_bit_double(3.5);
        wi.push_bit_double(0.0);
        wi.push_bits(0x10702, 18);
        wi.push_raw_double(5000.0);
        wi.push_raw_double(6000.0);
        wi.push_bit_double(7.0);
        wi.push_bit_double(0.5);
        wi.push_tv(b"1\0");
        wi.push_tv(b"\0");
        wi.push_tv(b"1:100\0");
        let di = decode_legacy_annot("TCH_DRAWINGINDEX", &wi.into_bytes(), ps, DxfVersion::AC1015)
            .expect("ac1015 drawing index");
        assert_eq!(di.decoded_from, "tch_ac1015_t8_drawingindex");
        assert_eq!(di.label.as_deref(), Some("1"));
        assert_eq!(di.properties.get("scale_label").and_then(|v| v.as_deref()), Some("1:100"));

        let mut wi2 = BitWriter::new();
        wi2.push_zeros(ps as usize);
        wi2.push_u8(LEGACY_TAG_T5 as u8);
        wi2.push_bit_double(50.0);
        wi2.push_u8(T5_HEADER_BYTE as u8);
        wi2.push_bit_double(3.5);
        wi2.push_u8(0x01);
        wi2.push_raw_double(1200.0);
        wi2.push_raw_double(3400.0);
        wi2.push_bit_double(4.0);
        wi2.push_bit_double(0.0);
        wi2.push_tv(b"C\0");
        let di2 = decode_legacy_annot("TCH_DRAWINGINDEX", &wi2.into_bytes(), ps, DxfVersion::AC1018)
            .expect("t5 drawing index");
        assert_eq!(di2.decoded_from, "tch_ac1018_t5_drawingindex");
        assert_eq!(di2.label.as_deref(), Some("C"));

        let build_name = |tag: u64, p0: [f64; 3], sentinel: u64| -> Vec<u8> {
            let mut wn = BitWriter::new();
            wn.push_zeros(ps as usize);
            wn.push_u8(tag as u8);
            wn.push_bit_double(100.0);
            wn.push_bits(T6_BRANCH_OMIT_DATUM, 6);
            if tag == LEGACY_TAG_T8 {
                wn.push_u8(DRAWINGNAME_T8_SLOT as u8);
                wn.push_u8(DRAWINGNAME_T8_FL8 as u8);
            } else {
                wn.push_empty_tdb();
                if tag == LEGACY_TAG_08 {
                    wn.push_tv(b"{00000000-0000-0000-0000-000000000000}\0");
                }
                wn.push_u8(DRAWINGNAME_TAG06_POST as u8);
                wn.push_bits(DRAWINGNAME_T6_FL2, 2);
            }
            for v in p0 {
                wn.push_bit_double(v);
            }
            wn.push_tv(b"PLAN A\0");
            wn.push_tv(b"1:100\0");
            wn.push_bit_double(0.0);
            wn.push_bit_double(7.0);
            wn.push_zeros(DRAWINGNAME_STYLE_HDR_BITS);
            wn.push_bit_double(0.7);
            wn.push_bit_double(0.6);
            wn.push_bits(0b10, 2);
            wn.push_bits(2, 2);
            wn.push_u8(0x02);
            wn.push_bits(sentinel, 9);
            wn.push_bit_double(12345.5);
            wn.push_bit_double(-6789.25);
            wn.push_bit_double(0.0);
            wn.into_bytes()
        };

        let dn1 = decode_legacy_annot(
            "TCH_DRAWINGNAME",
            &build_name(LEGACY_TAG_T8, [100.0, 200.0, -1.0], DRAWINGNAME_SENTINEL_9B),
            ps,
            DxfVersion::AC1015,
        )
        .expect("ac1015 drawing name with p0.z == -1.0");
        assert_eq!(dn1.decoded_from, "tch_ac1015_t8_drawingname");
        assert_eq!(dn1.label.as_deref(), Some("PLAN A"));
        assert_eq!(dn1.center, Some([12345.5, -6789.25]));

        let dn2 = decode_legacy_annot(
            "TCH_DRAWINGNAME",
            &build_name(LEGACY_TAG_08, [0.0, 0.0, 0.0], DRAWINGNAME_SENTINEL_9B),
            ps,
            DxfVersion::AC1018,
        )
        .expect("tag08 drawing name");
        assert_eq!(dn2.decoded_from, "tch_ac1018_tag08_drawingname");

        assert!(
            read_legacy_drawing_name(&build_name(LEGACY_TAG_T8, [0.0, 0.0, 0.0], 0x155), ps)
                .is_none()
        );
    }
}
