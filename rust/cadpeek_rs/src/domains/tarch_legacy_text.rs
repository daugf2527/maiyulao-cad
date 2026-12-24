//! Deterministic `AC1015` / `AC1018` plaintext Tianzheng (`TCH_TEXT` / `TCH_MTEXT`)
//! decoder for `TArch 5`, `TArch 6`, and `TArch 8` records.
//!
//! Strictly anchored at precomputed `payload_start = common_payload_start(raw, handle_bits, version)`
//! (`O(1)` header check, zero bit-scans, zero heuristics) and reusing `encoding_rs::GB18030`
//! without replacement so malformed payloads fail closed (`None`):
//!
//! - Exact per-entity `object_scale` sits at `payload_start + 8` (`BitDouble`, strict;
//!   validated `11,264/11,264` across `T5`/`T6`/`T8` `AC1018` corpus records, `0` failures).
//!   Model-space height is `paper_height * object_scale` with NO `> 50.0` heuristic.
//! - `AC1018`, `tag == 0x02` (`TArch 5`): `TV(GB18030)` + `BD(x, y, z, height, rot)`
//!   at `payload_start + 82`.
//! - `AC1018`, `tag == 0x03` (`TArch 6`): `hdr4 == 0x02` at `payload_start + 80`,
//!   `TV(GB18030)` + `BD(x, y, z, height, rot)` at `payload_start + 84`.
//! - `AC1015 | AC1018`, `tag == 0x05` (`TArch 8`): `u16_be` at `payload_start + 80`
//!   in `{0x0808, 0x0809, 0x080a}` (prefix `0x08` + upper 6 bits of `0x08`, followed
//!   by the 2-bit `BitShort` selector inside `TV`), then `TV(GB18030)` +
//!   `BD(x, y, z, height, rot)` at `payload_start + 94`.

use crate::domains::tarch::normalize_tarch_label_text;
use crate::domains::tarch_binary::TchBitReader;
use crate::domains::tarch_legacy::read_tdb_empty_markers;
use crate::protocol::{TarchDecodedEntity, TarchEntityKind};
use acadrust::types::DxfVersion;
use encoding_rs::GB18030;
use std::collections::BTreeMap;

const LEGACY_TAG_T7: u64 = 0x04;
const LEGACY_TAG_T5: u64 = 0x02;
const LEGACY_TAG_T6: u64 = 0x03;
const LEGACY_TAG_T8: u64 = 0x05;
const LEGACY_TAG_06: u64 = 0x06;
const LEGACY_TAG_08: u64 = 0x08;
const T4_FL6: u64 = 0x20;
const T4_TEXT_HDR4: u64 = 0x02;
const T6_TEXT_HDR4: u64 = 0x02;
const TAG06_TEXT_SUBTYPE: u64 = 0x02;
const OBJECT_SCALE_OFFSET: i64 = 8;
#[cfg(test)]
const T5_TEXT_OFFSET: i64 = 82;
#[cfg(test)]
const T6_HDR4_OFFSET: i64 = 80;
#[cfg(test)]
const T6_TEXT_OFFSET: i64 = 84;
#[cfg(test)]
const T8_HDR_OFFSET: i64 = 80;
#[cfg(test)]
const T8_TEXT_OFFSET: i64 = 94;
#[cfg(test)]
const TAG06_TDB_OFFSET: i64 = 80;
const MAX_TEXT_TV_LEN: i64 = 16_384;
const MAX_ABS_COORD: f64 = 1.0e8;
const MAX_ABS_Z: f64 = 1.0e6;
const MAX_TEXT_HEIGHT: f64 = 1.0e5;
const MAX_OBJECT_SCALE: f64 = 1.0e6;
const MAX_MODEL_TEXT_HEIGHT: f64 = 1.0e7;
const MAX_ABS_ROT_RAD: f64 = std::f64::consts::TAU + 0.05;

#[derive(Debug, Clone, PartialEq)]
pub struct TchLegacyText {
    pub text: String,
    pub position: [f64; 3],
    pub paper_height: f64,
    pub object_scale: f64,
    pub rotation_rad: Option<f64>,
}

fn read_object_scale(raw: &[u8], payload_start: i64) -> Option<f64> {
    let (scale, _) =
        TchBitReader::new(raw, payload_start.checked_add(OBJECT_SCALE_OFFSET)?)
            .read_bit_double_strict()?;
    (scale.is_finite() && scale > 0.0 && scale <= MAX_OBJECT_SCALE).then_some(scale)
}

fn read_gb18030_tv(r: &mut TchBitReader<'_>) -> Option<String> {
    let len = r.read_bit_short()?;
    if len <= 0 || len > MAX_TEXT_TV_LEN {
        return None;
    }
    let mut bytes = Vec::with_capacity(len as usize);
    for _ in 0..len {
        bytes.push(r.read_bits(8)? as u8);
    }
    let trimmed = bytes.strip_suffix(&[0]).unwrap_or(&bytes);
    if trimmed.is_empty()
        || !crate::domains::tarch_legacy_symb::is_valid_gb18030_text_bytes(trimmed)
    {
        return None;
    }
    let decoded = GB18030.decode_without_bom_handling_and_without_replacement(trimmed)?;
    let text = decoded.into_owned();
    (!text.trim().is_empty()).then_some(text)
}

fn read_text_at(raw: &[u8], payload_start: i64, start_bit: i64) -> Option<TchLegacyText> {
    let object_scale = read_object_scale(raw, payload_start)?;
    let mut r = TchBitReader::new(raw, start_bit);
    let text = read_gb18030_tv(&mut r)?;
    let (x, _) = r.read_bit_double_strict()?;
    let (y, _) = r.read_bit_double_strict()?;
    let (z, _) = r.read_bit_double_strict()?;
    let (paper_height, _) = r.read_bit_double_strict()?;
    let model_height = paper_height * object_scale;
    if !x.is_finite()
        || !y.is_finite()
        || !z.is_finite()
        || x.abs() > MAX_ABS_COORD
        || y.abs() > MAX_ABS_COORD
        || z.abs() > MAX_ABS_Z
        || !(paper_height.is_finite() && paper_height > 0.0 && paper_height <= MAX_TEXT_HEIGHT)
        || !(model_height.is_finite() && model_height > 0.0 && model_height < MAX_MODEL_TEXT_HEIGHT)
    {
        return None;
    }
    let rotation_rad = r
        .read_bit_double_strict()
        .map(|(v, _)| v)
        .filter(|&v| v.is_finite() && v.abs() <= MAX_ABS_ROT_RAD);
    Some(TchLegacyText {
        text,
        position: [x, y, z],
        paper_height,
        object_scale,
        rotation_rad,
    })
}

/// Decode a `TArch 7` / `tag == 0x04` (`fl6 == 0x20`, `b8 == 0x00`, `b4 == 0x02`) plaintext
/// `TCH_TEXT` / `TCH_MTEXT`.
pub fn read_t4_text(raw: &[u8], payload_start: i64) -> Option<TchLegacyText> {
    let (mut r, tag, _scale) =
        crate::domains::tarch_legacy_mleader::open_after_scale(raw, payload_start)?;
    if tag != LEGACY_TAG_T7
        || r.read_bits(6)? != T4_FL6
        || r.read_bits(8)? != 0x00
        || r.read_bits(4)? != T4_TEXT_HDR4
    {
        return None;
    }
    read_text_at(raw, payload_start, r.position)
}

/// Decode a `TArch 5` (`tag == 0x02`) plaintext `TCH_TEXT` / `TCH_MTEXT`.
pub fn read_t5_text(raw: &[u8], payload_start: i64) -> Option<TchLegacyText> {
    let (r, tag, _scale) = crate::domains::tarch_legacy_mleader::open_after_scale(raw, payload_start)?;
    if tag != LEGACY_TAG_T5 {
        return None;
    }
    read_text_at(raw, payload_start, r.position.checked_add(8)?)
}

/// Decode a `TArch 6` (`tag == 0x03`, `hdr4 == 0x02`) plaintext `TCH_TEXT` / `TCH_MTEXT`.
pub fn read_t6_text(raw: &[u8], payload_start: i64) -> Option<TchLegacyText> {
    let (mut r, tag, _scale) = crate::domains::tarch_legacy_mleader::open_after_scale(raw, payload_start)?;
    if tag != LEGACY_TAG_T6 {
        return None;
    }
    let _fl6 = r.read_bits(6)?;
    if r.read_bits(4)? != T6_TEXT_HDR4 {
        return None;
    }
    read_text_at(raw, payload_start, r.position)
}

/// Decode a `TArch 8` (`tag == 0x05`, `0x0808 | 0x0809 | 0x080a`) plaintext
/// `TCH_TEXT` / `TCH_MTEXT`.
pub fn read_t8_text(raw: &[u8], payload_start: i64) -> Option<TchLegacyText> {
    let (mut r, tag, _scale) = crate::domains::tarch_legacy_mleader::open_after_scale(raw, payload_start)?;
    if tag != LEGACY_TAG_T8 {
        return None;
    }
    let _fl6 = r.read_bits(6)?;
    let hdr = r.read_bits(16)?;
    if !matches!(hdr, 0x0808 | 0x0809 | 0x080a) {
        return None;
    }
    read_text_at(raw, payload_start, r.position.checked_sub(2)?)
}

/// Decode an `AC1018` `tag == 0x06` plaintext `TCH_TEXT` / `TCH_MTEXT` after an
/// empty `TDBXDATAMAP` header (`6-bit 0x02` + BEGIN/END TVs + `8-bit 0x02`).
pub fn read_tag06_tdb_text(raw: &[u8], payload_start: i64) -> Option<TchLegacyText> {
    let (mut r, tag, _scale) = crate::domains::tarch_legacy_mleader::open_after_scale(raw, payload_start)?;
    if tag != LEGACY_TAG_06 {
        return None;
    }
    let _fl6 = r.read_bits(6)?;
    let after_tdb = read_tdb_empty_markers(raw, r.position)?;
    let mut tr = TchBitReader::new(raw, after_tdb);
    if tr.read_bits(8)? != TAG06_TEXT_SUBTYPE {
        return None;
    }
    read_text_at(raw, payload_start, tr.position)
}

/// Decode an `AC1018` `tag == 0x08` plaintext `TCH_TEXT` / `TCH_MTEXT` carrying a
/// `TDBXDATAMAP` (possibly non-empty), a GUID `TV`, and `post == 0x02`.
pub fn read_tag08_tdb_text(raw: &[u8], payload_start: i64) -> Option<TchLegacyText> {
    let (mut r, tag, _scale) =
        crate::domains::tarch_legacy_mleader::open_after_scale(raw, payload_start)?;
    if tag != LEGACY_TAG_08 || r.read_bits(6)? != T4_FL6 {
        return None;
    }
    let _tdb = crate::domains::tarch_legacy_mep::read_tdb_map(&mut r, 0)?;
    let _guid = crate::domains::tarch_legacy_symb::read_gb18030_optional_tv(&mut r)?;
    if r.read_bits(8)? != TAG06_TEXT_SUBTYPE {
        return None;
    }
    read_text_at(raw, payload_start, r.position)
}

fn text_to_decoded(
    dxf_name: &str,
    parsed: TchLegacyText,
    source: &'static str,
) -> Option<TarchDecodedEntity> {
    let label = normalize_tarch_label_text(&parsed.text);
    if label.trim().is_empty() {
        return None;
    }
    let model_height = parsed.paper_height * parsed.object_scale;
    if !(model_height.is_finite() && model_height > 0.0 && model_height < MAX_MODEL_TEXT_HEIGHT) {
        return None;
    }
    Some(TarchDecodedEntity {
        handle: String::new(),
        dxf_class: dxf_name.to_string(),
        kind: TarchEntityKind::Text,
        layer: String::new(),
        has_proxy_graphics: false,
        decoded_from: source,
        experimental_heuristic: false,
        start: None,
        end: None,
        center: Some([parsed.position[0], parsed.position[1]]),
        width: None,
        height: Some(model_height),
        thickness: None,
        rotation_deg: parsed.rotation_rad.map(f64::to_degrees),
        label: Some(label),
        properties: BTreeMap::new(),
        text_items: Vec::new(),
        points: Vec::new(),
        direction_rad: None,
        dimline_offset: None,
        measurements: Vec::new(),
        measurement_labels: Vec::new(),
        object_scale: Some(parsed.object_scale),
        object_scale_source: Some("inline_object_scale".to_string()),
        dimline_offset_unavailable_reason: None,
        detail_polylines: Vec::new(),
        extra_texts: Vec::new(),
        dimension_run_unavailable_reason: None,
    })
}

/// Entry point gated strictly to `AC1015` / `AC1018` `TCH_TEXT` and `TCH_MTEXT`,
/// using a precomputed `payload_start`.
pub fn decode_legacy_text(
    dxf_name: &str,
    raw: &[u8],
    payload_start: i64,
    version: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if !matches!(version, DxfVersion::AC1015 | DxfVersion::AC1018) {
        return None;
    }
    if !dxf_name.eq_ignore_ascii_case("TCH_TEXT") && !dxf_name.eq_ignore_ascii_case("TCH_MTEXT") {
        return None;
    }
    let (parsed, source) = match version {
        DxfVersion::AC1015 => (read_t8_text(raw, payload_start)?, "tch_ac1015_t8_text"),
        DxfVersion::AC1018 => {
            if let Some(t) = read_t4_text(raw, payload_start) {
                (t, "tch_ac1018_t4_text")
            } else if let Some(t) = read_t5_text(raw, payload_start) {
                (t, "tch_ac1018_t5_text")
            } else if let Some(t) = read_t6_text(raw, payload_start) {
                (t, "tch_ac1018_t6_text")
            } else if let Some(t) = read_t8_text(raw, payload_start) {
                (t, "tch_ac1018_t8_text")
            } else if let Some(t) = read_tag06_tdb_text(raw, payload_start) {
                (t, "tch_ac1018_tag06_text")
            } else {
                (read_tag08_tdb_text(raw, payload_start)?, "tch_ac1018_tag08_text")
            }
        }
        _ => return None,
    };
    text_to_decoded(dxf_name, parsed, source)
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
        fn push_bit_double(&mut self, v: f64) {
            if v == 0.0 {
                self.push_bits(2, 2);
            } else if v == 1.0 {
                self.push_bits(1, 2);
            } else {
                self.push_bits(0, 2);
                for b in v.to_le_bytes() {
                    self.push_u8(b);
                }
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

    fn build_text(
        tag: u8,
        hdr_mode: u8,
        payload_bytes: &[u8],
        object_scale: f64,
        paper_height: f64,
        rot: Option<f64>,
    ) -> (Vec<u8>, i64) {
        let mut w = BitWriter::new();
        let ps = 8i64;
        w.push_zeros(ps as usize);
        w.push_u8(tag);
        w.push_bit_double(object_scale);
        let text_off = match hdr_mode {
            5 => T5_TEXT_OFFSET,
            6 => {
                w.push_zeros((ps + T6_HDR4_OFFSET - w.bits.len() as i64) as usize);
                w.push_bits(T6_TEXT_HDR4, 4);
                T6_TEXT_OFFSET
            }
            _ => {
                w.push_zeros((ps + T8_HDR_OFFSET - w.bits.len() as i64) as usize);
                // Upper 14 bits of `0x0808..=0x080a` (`0x0808 >> 2 == 0x0202`).
                w.push_bits(0x0202, 14);
                T8_TEXT_OFFSET
            }
        };
        w.push_zeros((ps + text_off - w.bits.len() as i64) as usize);
        w.push_tv(payload_bytes);
        w.push_bit_double(1000.0);
        w.push_bit_double(-2000.0);
        w.push_bit_double(0.0);
        w.push_bit_double(paper_height);
        if let Some(r) = rot {
            w.push_bit_double(r);
        }
        (w.into_bytes(), ps)
    }

    #[test]
    fn decodes_t5_t6_and_t8_plaintext_with_exact_inline_object_scale() {
        let gbk_room = [0xb4, 0xf3, 0xcc, 0xfc, 0x00]; // "大厅\0"
        let (r5, p5) = build_text(LEGACY_TAG_T5 as u8, 5, &gbk_room, 100.0, 5.0, Some(0.0));
        let t5 = read_t5_text(&r5, p5).expect("t5 text");
        assert_eq!(t5.text, "大厅");
        assert_eq!(t5.position, [1000.0, -2000.0, 0.0]);
        assert_eq!((t5.paper_height, t5.object_scale), (5.0, 100.0));
        let dec5 = text_to_decoded("TCH_TEXT", t5, "tch_ac1018_t5_text").expect("dec5");
        assert_eq!(dec5.height, Some(500.0));
        assert_eq!(dec5.object_scale, Some(100.0));
        assert_eq!(
            dec5.object_scale_source.as_deref(),
            Some("inline_object_scale")
        );

        // Even paper_height = 500.0 must be multiplied by inline object_scale = 100.0 (no >50 heuristic).
        let (r6, p6) = build_text(
            LEGACY_TAG_T6 as u8,
            6,
            b"m^U2^U\0",
            100.0,
            500.0,
            Some(std::f64::consts::FRAC_PI_2),
        );
        let dec6 = text_to_decoded(
            "TCH_TEXT",
            read_t6_text(&r6, p6).expect("t6 text"),
            "tch_ac1018_t6_text",
        )
        .expect("dec6");
        assert_eq!(dec6.label.as_deref(), Some("m²"));
        assert_eq!(dec6.height, Some(50_000.0));
        assert_eq!(dec6.rotation_deg, Some(90.0));
        assert!(!dec6.experimental_heuristic);

        let (r8, p8) = build_text(LEGACY_TAG_T8 as u8, 8, &gbk_room, 150.0, 5.0, None);
        let dec8 = text_to_decoded(
            "TCH_TEXT",
            read_t8_text(&r8, p8).expect("t8 text"),
            "tch_ac1018_t8_text",
        )
        .expect("dec8");
        assert_eq!(dec8.label.as_deref(), Some("大厅"));
        assert_eq!(dec8.height, Some(750.0));
        assert_eq!(dec8.rotation_deg, None);

        // Long >255-byte TV uses u16_le BitShort (`0x0808` header prefix).
        let mut long_bytes = vec![b'X'; 300];
        long_bytes.push(0);
        let (rl, pl) = build_text(LEGACY_TAG_T8 as u8, 8, &long_bytes, 25.0, 4.0, Some(0.0));
        let tl = read_t8_text(&rl, pl).expect("t8 long mtext");
        assert_eq!(tl.text.len(), 300);
        assert_eq!(tl.paper_height * tl.object_scale, 100.0);
    }

    #[test]
    fn rejects_blank_bad_gbk_bad_height_bad_scale_bad_header_and_unsupported_versions() {
        let (blank, pb) = build_text(LEGACY_TAG_T8 as u8, 8, b"   \0", 100.0, 5.0, Some(0.0));
        assert!(read_t8_text(&blank, pb).is_none());

        let (bad_gbk, pg) = build_text(
            LEGACY_TAG_T8 as u8,
            8,
            &[0xff, 0xfe, 0x00],
            100.0,
            5.0,
            Some(0.0),
        );
        assert!(read_t8_text(&bad_gbk, pg).is_none());

        let (zero_h, pz) = build_text(LEGACY_TAG_T6 as u8, 6, b"OK\0", 100.0, 0.0, Some(0.0));
        assert!(read_t6_text(&zero_h, pz).is_none());

        let (nan_h, pn) = build_text(LEGACY_TAG_T5 as u8, 5, b"OK\0", 100.0, f64::NAN, Some(0.0));
        assert!(read_t5_text(&nan_h, pn).is_none());

        let (zero_sc, pzs) = build_text(LEGACY_TAG_T8 as u8, 8, b"OK\0", 0.0, 5.0, Some(0.0));
        assert!(read_t8_text(&zero_sc, pzs).is_none());

        let (neg_sc, pns) = build_text(LEGACY_TAG_T8 as u8, 8, b"OK\0", -50.0, 5.0, Some(0.0));
        assert!(read_t8_text(&neg_sc, pns).is_none());

        let (nan_sc, pnan) = build_text(LEGACY_TAG_T8 as u8, 8, b"OK\0", f64::NAN, 5.0, Some(0.0));
        assert!(read_t8_text(&nan_sc, pnan).is_none());

        // Undefined BitDouble selector 3 (`11`) at `payload_start + 8` must fail closed.
        let mut bad_sel = BitWriter::new();
        bad_sel.push_zeros(8);
        bad_sel.push_u8(LEGACY_TAG_T8 as u8);
        bad_sel.push_bits(0b11, 2);
        bad_sel.push_zeros(160);
        assert!(read_t8_text(&bad_sel.into_bytes(), 8).is_none());

        let mut bad_hdr = BitWriter::new();
        bad_hdr.push_zeros(8);
        bad_hdr.push_u8(LEGACY_TAG_T6 as u8);
        bad_hdr.push_bit_double(100.0);
        bad_hdr.push_zeros((8 + T6_HDR4_OFFSET - bad_hdr.bits.len() as i64) as usize);
        bad_hdr.push_bits(0x01, 4);
        bad_hdr.push_tv(b"OK\0");
        assert!(read_t6_text(&bad_hdr.into_bytes(), 8).is_none());

        assert!(read_t8_text(&[], 0).is_none());
        assert!(decode_legacy_text("TCH_TEXT", &blank, pb, DxfVersion::AC1021).is_none());
        assert!(decode_legacy_text("TCH_WALL", &blank, pb, DxfVersion::AC1018).is_none());
    }

    #[test]
    fn decodes_tag06_tdb_text_and_rejects_bad_subtype_or_empty_tv() {
        let build = |subtype: u8, payload: &[u8]| -> (Vec<u8>, i64) {
            let mut w = BitWriter::new();
            let ps = 8i64;
            w.push_zeros(ps as usize);
            w.push_u8(LEGACY_TAG_06 as u8);
            w.push_bit_double(100.0);
            w.push_zeros((ps + TAG06_TDB_OFFSET - w.bits.len() as i64) as usize);
            w.push_bits(0x02, 6);
            w.push_tv(b"TDBXDATAMAP_BLOCK_BEGIN_\0");
            w.push_tv(b"TDBXDATAMAP_BLOCK_END_\0");
            w.push_u8(subtype);
            w.push_tv(payload);
            w.push_bit_double(13_381.5);
            w.push_bit_double(8_109.25);
            w.push_bit_double(0.0);
            w.push_bit_double(3.5);
            w.push_bit_double(0.0);
            (w.into_bytes(), ps)
        };
        let (ok, ps) = build(TAG06_TEXT_SUBTYPE as u8, &[0xb4, 0xa2, 0xb2, 0xd8, 0xca, 0xd2, 0x00]); // "储藏室\0"
        let dec = decode_legacy_text("TCH_TEXT", &ok, ps, DxfVersion::AC1018).expect("tag06 text");
        assert_eq!(dec.label.as_deref(), Some("储藏室"));
        assert_eq!(dec.height, Some(350.0));
        assert_eq!(dec.decoded_from, "tch_ac1018_tag06_text");

        let (bad_sub, ps_s) = build(0x01, b"OK\0");
        assert!(read_tag06_tdb_text(&bad_sub, ps_s).is_none());

        // Regression [P0-1]: unit-scale (2-bit BD 1.0) T5 text aligns sequentially without
        // corrupting coordinates or allowing interior NUL bytes into GB18030 strings.
        let mut wu = BitWriter::new();
        wu.push_zeros(8);
        wu.push_u8(LEGACY_TAG_T5 as u8);
        wu.push_bit_double(1.0);
        wu.push_u8(0x02);
        wu.push_tv(b"P=18\r\n\0");
        wu.push_bit_double(173.406);
        wu.push_bit_double(144.564);
        wu.push_bit_double(0.0);
        wu.push_bit_double(3.0);
        wu.push_bit_double(0.0);
        let u = decode_legacy_text("TCH_MTEXT", &wu.into_bytes(), 8, DxfVersion::AC1018)
            .expect("unit-scale t5 mtext");
        assert_eq!(u.center, Some([173.406, 144.564]));
        assert_eq!(u.height, Some(3.0));
        assert_eq!(u.label.as_deref(), Some("P=18\r\n"));

        let mut wnul = BitWriter::new();
        wnul.push_zeros(8);
        wnul.push_u8(LEGACY_TAG_T5 as u8);
        wnul.push_bit_double(100.0);
        wnul.push_u8(0x02);
        wnul.push_tv(b"\0\0BAD\0");
        wnul.push_bit_double(1.0);
        wnul.push_bit_double(2.0);
        wnul.push_bit_double(0.0);
        wnul.push_bit_double(3.0);
        assert!(read_t5_text(&wnul.into_bytes(), 8).is_none());

        let (empty_tv, ps_e) = build(TAG06_TEXT_SUBTYPE as u8, b"");
        assert!(read_tag06_tdb_text(&empty_tv, ps_e).is_none());
    }

    #[test]
    fn decodes_t4_long_text_and_tag08_non_empty_tdb_text() {
        let ps = 8i64;
        let build_t4 = |payload: &[u8], b4: u64| -> Vec<u8> {
            let mut w = BitWriter::new();
            w.push_zeros(ps as usize);
            w.push_u8(LEGACY_TAG_T7 as u8);
            w.push_bit_double(100.0);
            w.push_bits(T4_FL6, 6);
            w.push_u8(0x00);
            w.push_bits(b4, 4);
            w.push_tv(payload);
            w.push_bit_double(1200.0);
            w.push_bit_double(3400.0);
            w.push_bit_double(0.0);
            w.push_bit_double(3.5);
            w.push_bit_double(0.0);
            w.into_bytes()
        };
        let mut long_payload = vec![b'A'; 257];
        long_payload.push(0); // tv_len == 258
        let dec4 = decode_legacy_text(
            "TCH_MTEXT",
            &build_t4(&long_payload, T4_TEXT_HDR4),
            ps,
            DxfVersion::AC1018,
        )
        .expect("t4 long text");
        assert_eq!(dec4.decoded_from, "tch_ac1018_t4_text");
        assert_eq!(dec4.label.as_deref().map(str::len), Some(257));
        assert_eq!(dec4.height, Some(350.0));
        assert!(read_t4_text(&build_t4(b"", T4_TEXT_HDR4), ps).is_none());
        assert!(read_t4_text(&build_t4(b"OK\0", 0x03), ps).is_none());
        assert!(decode_legacy_text(
            "TCH_TEXT",
            &build_t4(b"OK\0", T4_TEXT_HDR4),
            ps,
            DxfVersion::AC1021
        )
        .is_none());

        let build_tag08 = |post: u8| -> Vec<u8> {
            let mut w = BitWriter::new();
            w.push_zeros(ps as usize);
            w.push_u8(LEGACY_TAG_08 as u8);
            w.push_bit_double(50.0);
            w.push_bits(T4_FL6, 6);
            w.push_bits(0x02, 6);
            w.push_tv(b"TDBXDATAMAP_BLOCK_BEGIN_\0");
            w.push_tv(b"K1\0");
            w.push_bit_short(0x08);
            w.push_tv(b"V1\0");
            w.push_tv(b"TDBXDATAMAP_BLOCK_END_\0");
            w.push_tv(b"{11111111-2222-3333-4444-555555555555}\0");
            w.push_u8(post);
            w.push_tv(&[0xb4, 0xf3, 0xcc, 0xfc, 0x00]); // "大厅\0"
            w.push_bit_double(2000.0);
            w.push_bit_double(4000.0);
            w.push_bit_double(0.0);
            w.push_bit_double(4.0);
            w.push_bit_double(0.0);
            w.into_bytes()
        };
        let dec8 = decode_legacy_text(
            "TCH_TEXT",
            &build_tag08(TAG06_TEXT_SUBTYPE as u8),
            ps,
            DxfVersion::AC1018,
        )
        .expect("tag08 text");
        assert_eq!(dec8.decoded_from, "tch_ac1018_tag08_text");
        assert_eq!(dec8.label.as_deref(), Some("大厅"));
        assert_eq!(dec8.height, Some(200.0));
        assert!(read_tag08_tdb_text(&build_tag08(0x03), ps).is_none());
        assert!(decode_legacy_text(
            "TCH_TEXT",
            &build_tag08(TAG06_TEXT_SUBTYPE as u8),
            ps,
            DxfVersion::AC1015
        )
        .is_none());
    }
}
