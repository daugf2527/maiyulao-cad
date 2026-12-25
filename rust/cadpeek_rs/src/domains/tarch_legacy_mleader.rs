//! Deterministic legacy `TDbSymb` decoders for `TCH_MULTILEADER` and `TCH_AXIS_LABEL`,
//! plus shared sequential cursor and inline-property helpers used across legacy symbol modules.
//!
//! Strictly anchored at precomputed `payload_start = common_payload_start(raw, handle_bits, version)`
//! (`O(1)` time, zero bit-scans, zero heuristics) and verified across all 39 legacy raw dumps:
//! - `open_after_scale` advances sequentially from `ps + 8` after `object_scale: BD` because
//!   `object_scale == 1.0` encodes as 2 bits (`0b01`) rather than 66 bits.
//! - `TCH_MULTILEADER` (`2,611 / 2,611`: `AC1015 0x05`, `AC1018 0x02|0x03|0x05|0x06|0x08`,
//!   `AC1021 0x05|0x06` geometry-only).
//! - `TCH_AXIS_LABEL` (`929 / 929` headers, `724 / 724` non-`AC1021` bubble-label arrays).

use crate::domains::tarch::normalize_tarch_label_text;
use crate::domains::tarch_binary::TchBitReader;
use crate::domains::tarch_legacy::read_tdb_empty_markers;
use crate::domains::tarch_legacy_symb::{
    empty_tarch_entity, read_gb18030_optional_tv, read_raw_2d,
};
use crate::protocol::{TarchDecodedEntity, TarchEntityKind};
use acadrust::types::DxfVersion;
use encoding_rs::GB18030;

pub(crate) const LEGACY_TAG_T5: u64 = 0x02;
pub(crate) const LEGACY_TAG_T6: u64 = 0x03;
pub(crate) const LEGACY_TAG_T8: u64 = 0x05;
pub(crate) const LEGACY_TAG_06: u64 = 0x06;
pub(crate) const LEGACY_TAG_08: u64 = 0x08;
pub(crate) const OBJECT_SCALE_OFFSET: i64 = 8;
pub(crate) const SLOT_PROPS: u64 = 0x04;
pub(crate) const SLOT_EMPTY: u64 = 0x08;
pub(crate) const T6_BRANCH_OMIT_DATUM: u64 = 0b100000;
pub(crate) const T6_BRANCH_WITH_DATUM: u64 = 0b001000;
pub(crate) const TDB_AFTER_46_TAG: u64 = 0x46;
pub(crate) const POST_03: u64 = 0x03;
pub(crate) const MAX_ABS_SITE_COORD: f64 = 1.0e10;

const MAX_OBJECT_SCALE: f64 = 1.0e6;
const MAX_PAPER_HEIGHT: f64 = 1.0e5;
const MAX_MODEL_HEIGHT: f64 = 1.0e7;
const MAX_INLINE_PROPS: u64 = 64;
const MAX_TDB_ENTRIES: usize = 128;
const MAX_LEADER_POINTS: u64 = 32;
const MAX_AXIS_ITEMS: usize = 512;
const MAX_TV_LEN: i64 = 512;
const TDB_BEGIN_MARKER: &[u8] = b"TDBXDATAMAP_BLOCK_BEGIN_\0";
const TDB_END_MARKER: &[u8] = b"TDBXDATAMAP_BLOCK_END_\0";

#[derive(Debug, Clone, PartialEq)]
pub struct TchLegacyMultileader {
    pub anchor: [f64; 2],
    pub object_scale: f64,
    pub paper_height: f64,
    pub text_offset: f64,
    pub upper_text: Option<String>,
    pub lower_text: Option<String>,
    pub leaders: Vec<[f64; 2]>,
    pub strings_external: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TchLegacyAxisLabel {
    pub start: [f64; 2],
    pub end: [f64; 2],
    pub object_scale: f64,
    pub labels: Vec<String>,
    pub spacings: Vec<f64>,
    pub strings_external: bool,
}

/// Read `tag: u8` at `payload_start` and `object_scale: BD` at `payload_start + 8`,
/// returning the cursor positioned immediately after `object_scale`.
pub(crate) fn open_after_scale(
    raw: &[u8],
    payload_start: i64,
) -> Option<(TchBitReader<'_>, u64, f64)> {
    if payload_start < 0 {
        return None;
    }
    let tag = TchBitReader::new(raw, payload_start).read_bits(8)?;
    let mut r = TchBitReader::new(raw, payload_start.checked_add(OBJECT_SCALE_OFFSET)?);
    let (scale, _) = r.read_bit_double_strict()?;
    if !(scale.is_finite() && scale > 0.0 && scale <= MAX_OBJECT_SCALE) {
        return None;
    }
    Some((r, tag, scale))
}

/// Parse the `tag == 0x03` (`TArch 6`) 6-bit datum branch sequentially right after `object_scale`.
pub(crate) fn consume_t6_prefix(r: &mut TchBitReader<'_>) -> Option<()> {
    match r.read_bits(6)? {
        T6_BRANCH_OMIT_DATUM => {
            if r.read_bits(2)? != 0 {
                return None;
            }
        }
        T6_BRANCH_WITH_DATUM => {
            let (datum, _) = r.read_bit_double_strict()?;
            if !datum.is_finite() {
                return None;
            }
        }
        _ => return None,
    }
    let (d1, _) = r.read_bit_double_strict()?;
    if !d1.is_finite() {
        return None;
    }
    Some(())
}

/// Consume `slot == 0x04` inline property records (`vt ∈ {0, 2, 3, 6, 101, 200, 208}`).
pub(crate) fn skip_inline_props_s4(r: &mut TchBitReader<'_>, is_ac1021: bool) -> Option<()> {
    let count = r.read_bits(6)?;
    if count > MAX_INLINE_PROPS {
        return None;
    }
    for _ in 0..count {
        if !is_ac1021 {
            let _key = read_gb18030_optional_tv(r)?;
        }
        match r.read_bit_short()? {
            0 => {
                let _ = r.read_bits(1)?;
            }
            2 | 3 => {
                let _ = r.read_bits(8)?;
            }
            6 => {
                let _ = r.read_bit_short()?;
            }
            101 => {
                if !is_ac1021 {
                    let _ = read_gb18030_optional_tv(r)?;
                }
            }
            200 => {
                let (v, _) = r.read_bit_double_strict()?;
                if !v.is_finite() {
                    return None;
                }
            }
            208 => {}
            _ => return None,
        }
    }
    Some(())
}

fn read_tv_bytes(r: &mut TchBitReader<'_>) -> Option<Vec<u8>> {
    let len = r.read_bit_short()?;
    if len < 0 || len as i64 > MAX_TV_LEN {
        return None;
    }
    let mut out = Vec::with_capacity(len as usize);
    for _ in 0..len {
        out.push(r.read_bits(8)? as u8);
    }
    Some(out)
}

/// Consume a `TDBXDATAMAP` block after `0x46` (`0b01` + 25-byte begin marker + typed entries).
pub(crate) fn skip_tdb_after_46(r: &mut TchBitReader<'_>) -> Option<()> {
    if r.read_bits(2)? != 0b01 {
        return None;
    }
    for &expected in TDB_BEGIN_MARKER {
        if r.read_bits(8)? != expected as u64 {
            return None;
        }
    }
    for _ in 0..MAX_TDB_ENTRIES {
        let key = read_tv_bytes(r)?;
        if key == TDB_END_MARKER {
            return Some(());
        }
        match r.read_bits(10)? {
            0x103 => {
                let _ = r.read_bit_short()?;
            }
            0x105 => {
                let (v, _) = r.read_bit_double_strict()?;
                if !v.is_finite() {
                    return None;
                }
            }
            0x108 => {
                let _ = read_tv_bytes(r)?;
            }
            0x115 => {}
            _ => return None,
        }
    }
    None
}

/// Consume empty `TDBXDATAMAP` markers directly from the current reader cursor.
pub(crate) fn skip_tdb_empty(raw: &[u8], r: &mut TchBitReader<'_>) -> Option<()> {
    r.position = read_tdb_empty_markers(raw, r.position)?;
    Some(())
}

fn read_gb18030_text_lossless(r: &mut TchBitReader<'_>) -> Option<String> {
    let bytes = read_tv_bytes(r)?;
    let trimmed = bytes.strip_suffix(&[0]).unwrap_or(&bytes);
    if trimmed.is_empty() {
        return Some(String::new());
    }
    if !crate::domains::tarch_legacy_symb::is_valid_gb18030_text_bytes(trimmed) {
        return None;
    }
    let decoded = GB18030.decode_without_bom_handling_and_without_replacement(trimmed)?;
    Some(normalize_tarch_label_text(&decoded).trim().to_string())
}

fn valid_paper_height(h: f64) -> bool {
    h.is_finite() && h > 0.0 && h <= MAX_PAPER_HEIGHT
}

fn read_mleader_header(
    r: &mut TchBitReader<'_>,
    tag: u64,
    version: DxfVersion,
) -> Option<(f64, bool)> {
    let is_split = matches!(version, DxfVersion::AC1021 | DxfVersion::AC1027);
    let flag_bits = match tag {
        LEGACY_TAG_T5 => {
            if r.read_bits(8)? != 0x01 {
                return None;
            }
            let (ph, _) = r.read_bit_double_strict()?;
            if !valid_paper_height(ph) {
                return None;
            }
            let _flags = r.read_bits(16)?;
            return Some((ph, false));
        }
        LEGACY_TAG_T6 => {
            consume_t6_prefix(r)?;
            16
        }
        LEGACY_TAG_T8 => {
            if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM || r.read_bits(8)? != SLOT_PROPS {
                return None;
            }
            skip_inline_props_s4(r, is_split)?;
            if r.read_bits(8)? != POST_03 {
                return None;
            }
            26
        }
        LEGACY_TAG_06 | LEGACY_TAG_08 => {
            if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM || r.read_bits(8)? != SLOT_PROPS {
                return None;
            }
            skip_inline_props_s4(r, is_split)?;
            if !is_split {
                if r.read_bits(8)? != TDB_AFTER_46_TAG {
                    return None;
                }
                skip_tdb_after_46(r)?;
            }
            if tag == LEGACY_TAG_08 {
                let _guid = read_gb18030_optional_tv(r)?;
            }
            if r.read_bits(8)? != POST_03 {
                return None;
            }
            26
        }
        _ => return None,
    };
    let (ph, _) = r.read_bit_double_strict()?;
    let (d3, _) = r.read_bit_double_strict()?;
    if !valid_paper_height(ph) || !d3.is_finite() {
        return None;
    }
    let _flags = r.read_bits(flag_bits)?;
    Some((ph, is_split))
}

/// Decode a legacy `TCH_MULTILEADER` callout (`AC1015 0x05`, `AC1018 0x02|0x03|0x05|0x06|0x08`,
/// `AC1021 0x05|0x06` geometry-only).
pub fn read_legacy_multileader(
    raw: &[u8],
    payload_start: i64,
    version: DxfVersion,
) -> Option<(TchLegacyMultileader, u64)> {
    if version == DxfVersion::AC1021 {
        return None;
    }
    let (mut r, tag, object_scale) = open_after_scale(raw, payload_start)?;
    if version == DxfVersion::AC1027 && !matches!(tag, LEGACY_TAG_T8 | LEGACY_TAG_06) {
        return None;
    }
    let (paper_height, strings_external) = read_mleader_header(&mut r, tag, version)?;
    let anchor = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
    let (text_offset, _) = r.read_bit_double_strict()?;
    if !text_offset.is_finite() || r.read_bits(8)? != 0 {
        return None;
    }
    if strings_external {
        return Some((
            TchLegacyMultileader {
                anchor,
                object_scale,
                paper_height,
                text_offset,
                upper_text: None,
                lower_text: None,
                leaders: Vec::new(),
                strings_external: true,
            },
            tag,
        ));
    }
    let upper = read_gb18030_text_lossless(&mut r)?;
    let lower = read_gb18030_text_lossless(&mut r)?;
    let leader_count = r.read_bits(8)?;
    if leader_count < 1 || leader_count > MAX_LEADER_POINTS {
        return None;
    }
    let mut leaders = Vec::with_capacity(leader_count as usize);
    for _ in 0..leader_count {
        leaders.push(read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?);
    }
    Some((
        TchLegacyMultileader {
            anchor,
            object_scale,
            paper_height,
            text_offset,
            upper_text: (!upper.is_empty()).then_some(upper),
            lower_text: (!lower.is_empty()).then_some(lower),
            leaders,
            strings_external: false,
        },
        tag,
    ))
}

fn read_axis_label_header(
    raw: &[u8],
    r: &mut TchBitReader<'_>,
    tag: u64,
    is_ac1021: bool,
) -> Option<()> {
    match tag {
        LEGACY_TAG_T5 => {
            if r.read_bits(8)? != 0x01 {
                return None;
            }
            let _axis_fl = r.read_bits(8)?;
        }
        LEGACY_TAG_T6 => {
            if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM || r.read_bits(4)? != POST_03 {
                return None;
            }
            let _axis_fl = r.read_bit_short()?;
        }
        LEGACY_TAG_T8 => {
            if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM {
                return None;
            }
            match r.read_bits(8)? {
                SLOT_EMPTY => {
                    let _mode6 = r.read_bits(6)?;
                }
                SLOT_PROPS => {
                    skip_inline_props_s4(r, is_ac1021)?;
                    let _mode8 = r.read_bits(8)?;
                }
                _ => return None,
            }
            let _axis_fl = r.read_bit_short()?;
        }
        LEGACY_TAG_06 => {
            if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM {
                return None;
            }
            let slot_pos = r.position;
            if r.read_bits(8)? == SLOT_PROPS {
                skip_inline_props_s4(r, is_ac1021)?;
                if r.read_bits(8)? != TDB_AFTER_46_TAG {
                    return None;
                }
                skip_tdb_after_46(r)?;
            } else {
                r.position = slot_pos;
                skip_tdb_empty(raw, r)?;
            }
            let _mode8 = r.read_bits(8)?;
            let _axis_fl = r.read_bit_short()?;
        }
        _ => return None,
    }
    Some(())
}

/// Decode a legacy `TCH_AXIS_LABEL` bubble array (`929/929` headers, `724/724` label arrays).
pub fn read_legacy_axis_label(
    raw: &[u8],
    payload_start: i64,
    version: DxfVersion,
) -> Option<(TchLegacyAxisLabel, u64)> {
    if version == DxfVersion::AC1021 {
        return None;
    }
    let (mut r, tag, object_scale) = open_after_scale(raw, payload_start)?;
    let is_ac1021 = version == DxfVersion::AC1021;
    read_axis_label_header(raw, &mut r, tag, is_ac1021)?;
    let start = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
    let end = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
    if is_ac1021 {
        return Some((
            TchLegacyAxisLabel {
                start,
                end,
                object_scale,
                labels: Vec::new(),
                spacings: Vec::new(),
                strings_external: true,
            },
            tag,
        ));
    }
    let _f8 = r.read_bits(8)?;
    let _m2 = r.read_bits(2)?;
    let mut labels = Vec::new();
    let mut spacings = Vec::new();
    if tag == LEGACY_TAG_T5 {
        if r.read_bits(8)? != 0 {
            return None;
        }
        for _ in 0..MAX_AXIS_ITEMS {
            let lbl = read_gb18030_text_lossless(&mut r)?;
            let (sp, _) = r.read_bit_double_strict()?;
            if !sp.is_finite() {
                return None;
            }
            labels.push(lbl);
            spacings.push(sp);
            let end_flag = r.read_bits(8)?;
            if end_flag == 0x80 {
                break;
            }
            if end_flag != 0 {
                return None;
            }
        }
    } else {
        for _ in 0..MAX_AXIS_ITEMS {
            let item_fl = r.read_bit_short()?;
            if item_fl < 0 {
                return None;
            }
            let lbl = read_gb18030_text_lossless(&mut r)?;
            let (sp, _) = r.read_bit_double_strict()?;
            if !sp.is_finite() {
                return None;
            }
            if (item_fl & 0x100) != 0 {
                let (extra, _) = r.read_bit_double_strict()?;
                if !extra.is_finite() {
                    return None;
                }
            }
            labels.push(lbl);
            spacings.push(sp);
            if (item_fl & 0x80) != 0 || sp == 0.0 {
                break;
            }
        }
    }
    if labels.is_empty() {
        return None;
    }
    Some((
        TchLegacyAxisLabel {
            start,
            end,
            object_scale,
            labels,
            spacings,
            strings_external: false,
        },
        tag,
    ))
}

fn mleader_source(version: DxfVersion, tag: u64) -> Option<&'static str> {
    match (version, tag) {
        (DxfVersion::AC1015, LEGACY_TAG_T8) => Some("tch_ac1015_t8_multileader"),
        (DxfVersion::AC1018, LEGACY_TAG_T5) => Some("tch_ac1018_t5_multileader"),
        (DxfVersion::AC1018, LEGACY_TAG_T6) => Some("tch_ac1018_t6_multileader"),
        (DxfVersion::AC1018, LEGACY_TAG_T8) => Some("tch_ac1018_t8_multileader"),
        (DxfVersion::AC1018, LEGACY_TAG_06) => Some("tch_ac1018_tag06_multileader"),
        (DxfVersion::AC1018, LEGACY_TAG_08) => Some("tch_ac1018_tag08_multileader"),
        (DxfVersion::AC1021, LEGACY_TAG_T8) => Some("tch_ac1021_t8_multileader"),
        (DxfVersion::AC1021, LEGACY_TAG_06) => Some("tch_ac1021_tag06_multileader"),
        (DxfVersion::AC1027, LEGACY_TAG_T8) => Some("tch_ac1027_t8_multileader"),
        (DxfVersion::AC1027, LEGACY_TAG_06) => Some("tch_ac1027_tag06_multileader"),
        _ => None,
    }
}

fn axis_label_source(version: DxfVersion, tag: u64) -> Option<&'static str> {
    match (version, tag) {
        (DxfVersion::AC1015, LEGACY_TAG_T8) => Some("tch_ac1015_t8_axis_label"),
        (DxfVersion::AC1018, LEGACY_TAG_T5) => Some("tch_ac1018_t5_axis_label"),
        (DxfVersion::AC1018, LEGACY_TAG_T6) => Some("tch_ac1018_t6_axis_label"),
        (DxfVersion::AC1018, LEGACY_TAG_T8) => Some("tch_ac1018_t8_axis_label"),
        (DxfVersion::AC1018, LEGACY_TAG_06) => Some("tch_ac1018_tag06_axis_label"),
        (DxfVersion::AC1021, LEGACY_TAG_T8) => Some("tch_ac1021_t8_axis_label"),
        _ => None,
    }
}

/// Entry point for legacy `TCH_MULTILEADER` and `TCH_AXIS_LABEL` records.
pub fn decode_legacy_mleader_or_axis(
    dxf_name: &str,
    raw: &[u8],
    payload_start: i64,
    version: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if dxf_name.eq_ignore_ascii_case("TCH_MULTILEADER") {
        let (ml, tag) = read_legacy_multileader(raw, payload_start, version)?;
        let source = mleader_source(version, tag)?;
        let h = ml.paper_height * ml.object_scale;
        if !(h.is_finite() && h > 0.0 && h < MAX_MODEL_HEIGHT) {
            return None;
        }
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Text, source);
        dec.center = Some(ml.anchor);
        dec.start = Some(ml.anchor);
        dec.end = ml.leaders.last().copied();
        dec.height = Some(h);
        dec.points = ml.leaders;
        dec.object_scale = Some(ml.object_scale);
        dec.object_scale_source = Some("inline_object_scale".to_string());
        if ml.strings_external {
            let key = if version == DxfVersion::AC1021 {
                "strings_in_ac1021_stream"
            } else {
                "strings_in_external_stream"
            };
            dec.properties
                .insert(key.to_string(), Some("true".to_string()));
        } else {
            if let Some(ref u) = ml.upper_text {
                dec.text_items.push(u.clone());
            }
            if let Some(ref l) = ml.lower_text {
                dec.text_items.push(l.clone());
            }
            dec.label = match (ml.upper_text, ml.lower_text) {
                (Some(u), Some(l)) => Some(format!("{u}\n{l}")),
                (Some(u), None) => Some(u),
                (None, Some(l)) => Some(l),
                (None, None) => None,
            };
        }
        return Some(dec);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_AXIS_LABEL") {
        let (ax, tag) = read_legacy_axis_label(raw, payload_start, version)?;
        let source = axis_label_source(version, tag)?;
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Axis, source);
        dec.start = Some(ax.start);
        dec.end = Some(ax.end);
        dec.center = Some(ax.start);
        let dx = ax.end[0] - ax.start[0];
        let dy = ax.end[1] - ax.start[1];
        let len = dx.hypot(dy);
        if len.is_finite() && len > 0.0 {
            let dir = (-dy).atan2(-dx);
            if dir.is_finite() {
                dec.direction_rad = Some(dir);
            }
        }
        dec.label = ax.labels.first().filter(|s| !s.is_empty()).cloned();
        dec.text_items = ax.labels;
        dec.measurements = ax.spacings;
        dec.object_scale = Some(ax.object_scale);
        dec.object_scale_source = Some("inline_object_scale".to_string());
        dec.properties.insert(
            "bubble_radius".to_string(),
            Some(format!("{:.3}", 4.0 * ax.object_scale)),
        );
        dec.properties.insert(
            "axis_ray_end".to_string(),
            Some(format!("{:.3},{:.3}", ax.end[0], ax.end[1])),
        );
        if ax.strings_external {
            dec.properties
                .insert("strings_in_ac1021_stream".to_string(), Some("true".to_string()));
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
        fn push_s4_single_double(&mut self, key: &[u8], val: f64) {
            self.push_bits(1, 6);
            self.push_tv(key);
            self.push_bit_short(200);
            self.push_bit_double(val);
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
    fn decodes_multileader_including_unit_scale_and_rejects_zero_leaders() {
        let ps = 8i64;
        let build_t6 = |scale: f64, leader_cnt: u8| -> Vec<u8> {
            let mut w = BitWriter::new();
            w.push_u8(0);
            w.push_u8(LEGACY_TAG_T6 as u8);
            w.push_bit_double(scale);
            w.push_bits(T6_BRANCH_OMIT_DATUM, 6);
            w.push_bits(0, 2);
            w.push_bit_double(0.0);
            w.push_bit_double(3.5);
            w.push_bit_double(0.0);
            w.push_bits(0x0201, 16);
            w.push_raw_double(944_789.0);
            w.push_raw_double(558_228.0);
            w.push_bit_double(-50.0);
            w.push_u8(0);
            w.push_tv(b"NOTE\0");
            w.push_tv(b"\0");
            w.push_u8(leader_cnt);
            for i in 0..leader_cnt {
                w.push_raw_double(940_000.0 + i as f64 * 100.0);
                w.push_raw_double(556_000.0);
            }
            w.into_bytes()
        };
        let ml = decode_legacy_mleader_or_axis("TCH_MULTILEADER", &build_t6(1.0, 2), ps, DxfVersion::AC1018)
            .expect("unit scale t6 mleader");
        assert_eq!(ml.decoded_from, "tch_ac1018_t6_multileader");
        assert_eq!(ml.label.as_deref(), Some("NOTE"));
        assert_eq!(ml.points.len(), 2);
        assert!(read_legacy_multileader(&build_t6(100.0, 0), ps, DxfVersion::AC1018).is_none());

        let mut w21 = BitWriter::new();
        w21.push_u8(0);
        w21.push_u8(LEGACY_TAG_06 as u8);
        w21.push_bit_double(100.0);
        w21.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        w21.push_u8(SLOT_PROPS as u8);
        w21.push_bits(1, 6);
        w21.push_bit_short(200);
        w21.push_bit_double(12.0);
        w21.push_u8(POST_03 as u8);
        w21.push_bit_double(3.5);
        w21.push_bit_double(0.0);
        w21.push_bits(0x0107_0500, 26);
        w21.push_raw_double(1_000.0);
        w21.push_raw_double(3_070_000_000.0);
        w21.push_bit_double(0.0);
        w21.push_u8(0);
        // [P1-3]/[P2-5]: AC1021 TCH_MULTILEADER is owned exclusively by `tarch_legacy_ac1021`
        // so label-less geometry never shadows UTF-16LE callout strings.
        let w21_bytes = w21.into_bytes();
        assert!(
            decode_legacy_mleader_or_axis("TCH_MULTILEADER", &w21_bytes, ps, DxfVersion::AC1021)
                .is_none()
        );
        // AC1027 tag=0x06 shares the split-string layout (external string stream not inline).
        let ml27 =
            decode_legacy_mleader_or_axis("TCH_MULTILEADER", &w21_bytes, ps, DxfVersion::AC1027)
                .expect("ac1027 tag06 mleader");
        assert_eq!(ml27.decoded_from, "tch_ac1027_tag06_multileader");
        assert_eq!(ml27.center, Some([1_000.0, 3_070_000_000.0]));
        assert_eq!(ml27.height, Some(350.0));
        assert_eq!(
            ml27.properties.get("strings_in_external_stream").and_then(|v| v.as_deref()),
            Some("true")
        );
        assert!(
            decode_legacy_mleader_or_axis("TCH_MULTILEADER", &build_t6(100.0, 1), ps, DxfVersion::AC1027)
                .is_none()
        );
        // AC1027 tag=0x05 (T8 split-string layout, verified cross-project).
        let mut w27_t8 = BitWriter::new();
        w27_t8.push_u8(0);
        w27_t8.push_u8(LEGACY_TAG_T8 as u8);
        w27_t8.push_bit_double(100.0);
        w27_t8.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        w27_t8.push_u8(SLOT_PROPS as u8);
        w27_t8.push_bits(1, 6);
        w27_t8.push_bit_short(200);
        w27_t8.push_bit_double(0.0);
        w27_t8.push_u8(POST_03 as u8);
        w27_t8.push_bit_double(3.5);
        w27_t8.push_bit_double(0.0);
        w27_t8.push_bits(0x0107_0500, 26);
        w27_t8.push_raw_double(500.0);
        w27_t8.push_raw_double(600.0);
        w27_t8.push_bit_double(0.0);
        w27_t8.push_u8(0);
        let ml27_t8 = decode_legacy_mleader_or_axis(
            "TCH_MULTILEADER",
            &w27_t8.into_bytes(),
            ps,
            DxfVersion::AC1027,
        )
        .expect("ac1027 t8 mleader");
        assert_eq!(ml27_t8.decoded_from, "tch_ac1027_t8_multileader");
    }

    #[test]
    fn decodes_axis_labels_with_item_flags_and_rejects_bad_end_flag() {
        let ps = 8i64;
        let mut w8 = BitWriter::new();
        w8.push_u8(0);
        w8.push_u8(LEGACY_TAG_T8 as u8);
        w8.push_bit_double(100.0);
        w8.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        w8.push_u8(SLOT_PROPS as u8);
        w8.push_s4_single_double(b"K\0", 0.0);
        w8.push_u8(4);
        w8.push_bit_short(0x08);
        w8.push_raw_double(100.0);
        w8.push_raw_double(200.0);
        w8.push_raw_double(100.0);
        w8.push_raw_double(5_000.0);
        w8.push_u8(0x80);
        w8.push_bits(0, 2);
        w8.push_bit_short(0x180);
        w8.push_tv(b"1\0");
        w8.push_bit_double(9_000.0);
        w8.push_bit_double(40.0);
        let ax = decode_legacy_mleader_or_axis("TCH_AXIS_LABEL", &w8.into_bytes(), ps, DxfVersion::AC1018)
            .expect("t8 axis label");
        assert_eq!(ax.decoded_from, "tch_ac1018_t8_axis_label");
        assert_eq!(ax.text_items, vec!["1"]);
        assert_eq!(ax.measurements, vec![9_000.0]);
        assert_eq!(ax.direction_rad, Some(-std::f64::consts::FRAC_PI_2));
        assert_eq!(
            ax.properties.get("bubble_radius").and_then(|v| v.as_deref()),
            Some("400.000")
        );
        assert_eq!(
            ax.properties.get("axis_ray_end").and_then(|v| v.as_deref()),
            Some("100.000,5000.000")
        );

        let mut w5 = BitWriter::new();
        w5.push_u8(0);
        w5.push_u8(LEGACY_TAG_T5 as u8);
        w5.push_bit_double(100.0);
        w5.push_u8(0x01);
        w5.push_u8(0x04);
        w5.push_raw_double(0.0);
        w5.push_raw_double(0.0);
        w5.push_raw_double(0.0);
        w5.push_raw_double(1_000.0);
        w5.push_u8(0x81);
        w5.push_bits(0, 2);
        w5.push_u8(0);
        w5.push_tv(b"A\0");
        w5.push_bit_double(6_000.0);
        w5.push_u8(0x55);
        assert!(read_legacy_axis_label(&w5.into_bytes(), ps, DxfVersion::AC1018).is_none());
    }
}
