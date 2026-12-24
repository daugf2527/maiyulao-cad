//! Deterministic `AC1015` / `AC1018` plaintext Tianzheng (`TCH_TEXT` / `TCH_MTEXT`)
//! decoder for `TArch 5`, `TArch 6`, and `TArch 8` records.
//!
//! Strictly anchored at `common_payload_start(raw, handle_bits, version)` (`O(1)`
//! header check, zero bit-scans, zero heuristics) and reusing `encoding_rs::GB18030`
//! without replacement so malformed payloads fail closed (`None`):
//!
//! - `AC1018`, `tag == 0x02` (`TArch 5`): `TV(GB18030)` + `BD(x, y, z, height, rot)`
//!   at `payload_start + 82`.
//! - `AC1018`, `tag == 0x03` (`TArch 6`): `hdr4 == 0x02` at `payload_start + 80`,
//!   `TV(GB18030)` + `BD(x, y, z, height, rot)` at `payload_start + 84`.
//! - `AC1015 | AC1018`, `tag == 0x05` (`TArch 8`): `u16_be` at `payload_start + 80`
//!   in `{0x0808, 0x0809, 0x080a}` (prefix `0x08` + upper 6 bits of `0x08`, followed
//!   by the 2-bit `BitShort` selector inside `TV`), then `TV(GB18030)` +
//!   `BD(x, y, z, height, rot)` at `payload_start + 94`.

use crate::domains::tarch_binary::TchBitReader;
use crate::domains::tarch_tch::common_payload_start;
use crate::protocol::{TarchDecodedEntity, TarchEntityKind};
use acadrust::types::DxfVersion;
use encoding_rs::GB18030;
use std::collections::BTreeMap;

const LEGACY_TAG_T5: u64 = 0x02;
const LEGACY_TAG_T6: u64 = 0x03;
const LEGACY_TAG_T8: u64 = 0x05;
const T6_TEXT_HDR4: u64 = 0x02;
const T5_TEXT_OFFSET: i64 = 82;
const T6_HDR4_OFFSET: i64 = 80;
const T6_TEXT_OFFSET: i64 = 84;
const T8_HDR_OFFSET: i64 = 80;
const T8_TEXT_OFFSET: i64 = 94;
const MAX_TEXT_TV_LEN: i64 = 16_384;
const MAX_ABS_COORD: f64 = 1.0e8;
const MAX_ABS_Z: f64 = 1.0e6;
const MAX_TEXT_HEIGHT: f64 = 1.0e5;
const MAX_ABS_ROT_RAD: f64 = std::f64::consts::TAU + 0.05;

#[derive(Debug, Clone, PartialEq)]
pub struct TchLegacyText {
    pub text: String,
    pub position: [f64; 3],
    pub height: f64,
    pub rotation_rad: Option<f64>,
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
    if trimmed.is_empty() {
        return None;
    }
    let decoded = GB18030.decode_without_bom_handling_and_without_replacement(trimmed)?;
    let text = decoded.into_owned();
    (!text.trim().is_empty()).then_some(text)
}

fn read_text_at(raw: &[u8], start_bit: i64) -> Option<TchLegacyText> {
    let mut r = TchBitReader::new(raw, start_bit);
    let text = read_gb18030_tv(&mut r)?;
    let (x, _) = r.read_bit_double_strict()?;
    let (y, _) = r.read_bit_double_strict()?;
    let (z, _) = r.read_bit_double_strict()?;
    let (height, _) = r.read_bit_double_strict()?;
    if !x.is_finite()
        || !y.is_finite()
        || !z.is_finite()
        || x.abs() > MAX_ABS_COORD
        || y.abs() > MAX_ABS_COORD
        || z.abs() > MAX_ABS_Z
        || !(height.is_finite() && height > 0.0 && height <= MAX_TEXT_HEIGHT)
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
        height,
        rotation_rad,
    })
}

/// Decode a `TArch 5` (`tag == 0x02`) plaintext `TCH_TEXT` / `TCH_MTEXT`.
pub fn read_t5_text(raw: &[u8], payload_start: i64) -> Option<TchLegacyText> {
    if payload_start < 0 || TchBitReader::new(raw, payload_start).read_bits(8)? != LEGACY_TAG_T5 {
        return None;
    }
    read_text_at(raw, payload_start.checked_add(T5_TEXT_OFFSET)?)
}

/// Decode a `TArch 6` (`tag == 0x03`, `hdr4 == 0x02`) plaintext `TCH_TEXT` / `TCH_MTEXT`.
pub fn read_t6_text(raw: &[u8], payload_start: i64) -> Option<TchLegacyText> {
    if payload_start < 0 || TchBitReader::new(raw, payload_start).read_bits(8)? != LEGACY_TAG_T6 {
        return None;
    }
    let hdr4 = TchBitReader::new(raw, payload_start.checked_add(T6_HDR4_OFFSET)?).read_bits(4)?;
    if hdr4 != T6_TEXT_HDR4 {
        return None;
    }
    read_text_at(raw, payload_start.checked_add(T6_TEXT_OFFSET)?)
}

/// Decode a `TArch 8` (`tag == 0x05`, `0x0808 | 0x0809 | 0x080a`) plaintext
/// `TCH_TEXT` / `TCH_MTEXT`.
pub fn read_t8_text(raw: &[u8], payload_start: i64) -> Option<TchLegacyText> {
    if payload_start < 0 || TchBitReader::new(raw, payload_start).read_bits(8)? != LEGACY_TAG_T8 {
        return None;
    }
    let hdr = TchBitReader::new(raw, payload_start.checked_add(T8_HDR_OFFSET)?).read_bits(16)?;
    if !matches!(hdr, 0x0808 | 0x0809 | 0x080a) {
        return None;
    }
    read_text_at(raw, payload_start.checked_add(T8_TEXT_OFFSET)?)
}

fn text_to_decoded(
    dxf_name: &str,
    parsed: TchLegacyText,
    source: &'static str,
) -> TarchDecodedEntity {
    TarchDecodedEntity {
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
        height: Some(parsed.height),
        thickness: None,
        rotation_deg: parsed.rotation_rad.map(f64::to_degrees),
        label: Some(parsed.text),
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
        dimension_run_unavailable_reason: None,
    }
}

/// Entry point gated strictly to `AC1015` / `AC1018` `TCH_TEXT` and `TCH_MTEXT`.
pub fn decode_legacy_text(
    dxf_name: &str,
    raw: &[u8],
    handle_bits: i64,
    version: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if !matches!(version, DxfVersion::AC1015 | DxfVersion::AC1018) {
        return None;
    }
    if !dxf_name.eq_ignore_ascii_case("TCH_TEXT") && !dxf_name.eq_ignore_ascii_case("TCH_MTEXT") {
        return None;
    }
    let ps = common_payload_start(raw, handle_bits, version)?;
    let (parsed, source) = match version {
        DxfVersion::AC1015 => (read_t8_text(raw, ps)?, "tch_ac1015_t8_text"),
        DxfVersion::AC1018 => {
            if let Some(t) = read_t5_text(raw, ps) {
                (t, "tch_ac1018_t5_text")
            } else if let Some(t) = read_t6_text(raw, ps) {
                (t, "tch_ac1018_t6_text")
            } else {
                (read_t8_text(raw, ps)?, "tch_ac1018_t8_text")
            }
        }
        _ => return None,
    };
    Some(text_to_decoded(dxf_name, parsed, source))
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
        height: f64,
        rot: Option<f64>,
    ) -> (Vec<u8>, i64) {
        let mut w = BitWriter::new();
        let ps = 8i64;
        w.push_zeros(ps as usize);
        w.push_u8(tag);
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
        w.push_bit_double(height);
        if let Some(r) = rot {
            w.push_bit_double(r);
        }
        (w.into_bytes(), ps)
    }

    #[test]
    fn decodes_t5_t6_and_t8_plaintext_including_long_le_bs_mtext() {
        let gbk_room = [0xb4, 0xf3, 0xcc, 0xfc, 0x00]; // "大厅\0"
        let (r5, p5) = build_text(LEGACY_TAG_T5 as u8, 5, &gbk_room, 5.0, Some(0.0));
        let t5 = read_t5_text(&r5, p5).expect("t5 text");
        assert_eq!(t5.text, "大厅");
        assert_eq!(t5.position, [1000.0, -2000.0, 0.0]);
        assert_eq!(t5.height, 5.0);

        let (r6, p6) = build_text(LEGACY_TAG_T6 as u8, 6, b"A-1\0", 500.0, Some(std::f64::consts::FRAC_PI_2));
        let dec6 = text_to_decoded("TCH_TEXT", read_t6_text(&r6, p6).expect("t6 text"), "tch_ac1018_t6_text");
        assert_eq!(dec6.label.as_deref(), Some("A-1"));
        assert_eq!(dec6.rotation_deg, Some(90.0));
        assert!(!dec6.experimental_heuristic);

        let (r8, p8) = build_text(LEGACY_TAG_T8 as u8, 8, &gbk_room, 3.5, None);
        let t8 = read_t8_text(&r8, p8).expect("t8 text");
        assert_eq!(t8.text, "大厅");
        assert_eq!(t8.rotation_rad, None);

        // Long >255-byte TV uses u16_le BitShort (`0x0808` header prefix).
        let mut long_bytes = vec![b'X'; 300];
        long_bytes.push(0);
        let (rl, pl) = build_text(LEGACY_TAG_T8 as u8, 8, &long_bytes, 4.0, Some(0.0));
        let tl = read_t8_text(&rl, pl).expect("t8 long mtext");
        assert_eq!(tl.text.len(), 300);
        assert_eq!(tl.height, 4.0);
    }

    #[test]
    fn rejects_blank_bad_gbk_bad_height_bad_header_and_unsupported_versions() {
        let (blank, pb) = build_text(LEGACY_TAG_T8 as u8, 8, b"   \0", 5.0, Some(0.0));
        assert!(read_t8_text(&blank, pb).is_none());

        let (bad_gbk, pg) = build_text(LEGACY_TAG_T8 as u8, 8, &[0xff, 0xfe, 0x00], 5.0, Some(0.0));
        assert!(read_t8_text(&bad_gbk, pg).is_none());

        let (zero_h, pz) = build_text(LEGACY_TAG_T6 as u8, 6, b"OK\0", 0.0, Some(0.0));
        assert!(read_t6_text(&zero_h, pz).is_none());

        let (nan_h, pn) = build_text(LEGACY_TAG_T5 as u8, 5, b"OK\0", f64::NAN, Some(0.0));
        assert!(read_t5_text(&nan_h, pn).is_none());

        let mut bad_hdr = BitWriter::new();
        bad_hdr.push_zeros(8);
        bad_hdr.push_u8(LEGACY_TAG_T6 as u8);
        bad_hdr.push_zeros(T6_HDR4_OFFSET as usize - 8);
        bad_hdr.push_bits(0x01, 4);
        bad_hdr.push_tv(b"OK\0");
        assert!(read_t6_text(&bad_hdr.into_bytes(), 8).is_none());

        assert!(read_t8_text(&[], 0).is_none());
        assert!(decode_legacy_text("TCH_TEXT", &blank, 0, DxfVersion::AC1021).is_none());
        assert!(decode_legacy_text("TCH_WALL", &blank, 0, DxfVersion::AC1018).is_none());
    }
}
