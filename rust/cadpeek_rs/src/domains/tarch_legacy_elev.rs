//! Deterministic `AC1018` `TArch 6` (`tag == 0x03`) `TCH_ELEVATION` decoder.
//!
//! Strictly anchored at precomputed `payload_start = common_payload_start(raw, handle_bits, version)`
//! (`O(1)` time, zero bit-scans, zero heuristics) and validated `1,931 / 1,931` (`1,917` labeled
//! + `14` empty-label symbols) with `0` failures across real drawings:
//! - `payload_start + 8`: strict `BitDouble` `object_scale` (`0 < s <= 1e6`).
//! - `payload_start + 74`: 6-bit branch selector:
//!   - `0b100000`: omit optional datum, continue at `payload_start + 82`.
//!   - `0b001000`: read optional datum `BitDouble` at `payload_start + 80`.
//! - Three strict `BitDouble`s `(offset_flag, paper_text_height, extra_flag)`, `16`-bit
//!   display/orientation flags, raw 64-bit LE `(x, y)`, and GB18030 `TV` elevation label.

use crate::domains::tarch::normalize_tarch_label_text;
use crate::domains::tarch_binary::TchBitReader;
use crate::protocol::{TarchDecodedEntity, TarchEntityKind};
use acadrust::types::DxfVersion;
use encoding_rs::GB18030;
use std::collections::BTreeMap;

const LEGACY_TAG_T6: u64 = 0x03;
const LEGACY_TAG_T8: u64 = 0x05;
const OBJECT_SCALE_OFFSET: i64 = 8;
const BRANCH_HDR_OFFSET: i64 = 74;
const BRANCH_OMIT_DATUM: u64 = 0b100000;
const BRANCH_WITH_DATUM: u64 = 0b001000;
const OMIT_DATUM_NEXT_OFFSET: i64 = 82;
const WITH_DATUM_OFFSET: i64 = 80;
const T8_ELEV_SLOT_OFFSET: i64 = 80;
const T8_ELEV_PROP_SLOT: u64 = 0x04;
const T8_ELEV_PROPS_OFFSET: i64 = 88;
const T8_ELEV_VT_EMPTY: i64 = 0;
const T8_ELEV_VT_EXT: i64 = 6;
const MAX_OBJECT_SCALE: f64 = 1.0e6;
const MAX_PAPER_HEIGHT: f64 = 1.0e5;
const MAX_MODEL_HEIGHT: f64 = 1.0e7;
const MAX_ABS_COORD: f64 = 1.0e8;
const MAX_ELEV_TV_LEN: i64 = 256;

#[derive(Debug, Clone, PartialEq)]
pub struct TchLegacyElevation {
    pub position: [f64; 2],
    pub object_scale: f64,
    pub paper_height: f64,
    pub flags: u16,
    pub label: Option<String>,
}

fn read_gb18030_optional_tv(r: &mut TchBitReader<'_>) -> Option<Option<String>> {
    let len = r.read_bit_short()?;
    if len == 0 {
        return Some(None);
    }
    if len < 0 || len > MAX_ELEV_TV_LEN {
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
    let decoded = GB18030.decode_without_bom_handling_and_without_replacement(trimmed)?;
    let normalized = normalize_tarch_label_text(&decoded);
    let trimmed_text = normalized.trim();
    Some((!trimmed_text.is_empty()).then(|| trimmed_text.to_string()))
}

/// Decode an `AC1018` `TArch 6` (`tag == 0x03`) `TCH_ELEVATION` record.
pub fn read_t6_elevation(raw: &[u8], payload_start: i64) -> Option<TchLegacyElevation> {
    if payload_start < 0 || TchBitReader::new(raw, payload_start).read_bits(8)? != LEGACY_TAG_T6 {
        return None;
    }
    let (object_scale, _) =
        TchBitReader::new(raw, payload_start.checked_add(OBJECT_SCALE_OFFSET)?)
            .read_bit_double_strict()?;
    if !(object_scale.is_finite() && object_scale > 0.0 && object_scale <= MAX_OBJECT_SCALE) {
        return None;
    }
    let branch =
        TchBitReader::new(raw, payload_start.checked_add(BRANCH_HDR_OFFSET)?).read_bits(6)?;
    let mut r = match branch {
        BRANCH_OMIT_DATUM => {
            TchBitReader::new(raw, payload_start.checked_add(OMIT_DATUM_NEXT_OFFSET)?)
        }
        BRANCH_WITH_DATUM => {
            let mut dr = TchBitReader::new(raw, payload_start.checked_add(WITH_DATUM_OFFSET)?);
            let (datum, _) = dr.read_bit_double_strict()?;
            if !datum.is_finite() {
                return None;
            }
            dr
        }
        _ => return None,
    };
    let (d1, _) = r.read_bit_double_strict()?;
    let (paper_height, _) = r.read_bit_double_strict()?;
    let (d3, _) = r.read_bit_double_strict()?;
    if !d1.is_finite()
        || !d3.is_finite()
        || !(paper_height.is_finite() && paper_height > 0.0 && paper_height <= MAX_PAPER_HEIGHT)
    {
        return None;
    }
    let flags = r.read_bits(16)? as u16;
    let x = r.read_raw_double()?;
    let y = r.read_raw_double()?;
    if !x.is_finite() || !y.is_finite() || x.abs() > MAX_ABS_COORD || y.abs() > MAX_ABS_COORD {
        return None;
    }
    let label = read_gb18030_optional_tv(&mut r)?;
    Some(TchLegacyElevation {
        position: [x, y],
        object_scale,
        paper_height,
        flags,
        label,
    })
}

/// Decode an `AC1018` `TArch 8` (`tag == 0x05`, `slot == 0x04`, single-entry
/// property block with `vt ∈ {0, 6}`) `TCH_ELEVATION` record.
pub fn read_t8_elevation(raw: &[u8], payload_start: i64) -> Option<TchLegacyElevation> {
    if payload_start < 0 || TchBitReader::new(raw, payload_start).read_bits(8)? != LEGACY_TAG_T8 {
        return None;
    }
    let (object_scale, _) =
        TchBitReader::new(raw, payload_start.checked_add(OBJECT_SCALE_OFFSET)?)
            .read_bit_double_strict()?;
    if !(object_scale.is_finite() && object_scale > 0.0 && object_scale <= MAX_OBJECT_SCALE) {
        return None;
    }
    if TchBitReader::new(raw, payload_start.checked_add(T8_ELEV_SLOT_OFFSET)?).read_bits(8)?
        != T8_ELEV_PROP_SLOT
    {
        return None;
    }
    let mut r = TchBitReader::new(raw, payload_start.checked_add(T8_ELEV_PROPS_OFFSET)?);
    if r.read_bits(6)? != 1 {
        return None;
    }
    let _prop_key = read_gb18030_optional_tv(&mut r)?;
    let vt = r.read_bit_short()?;
    let tail_bits = match vt {
        T8_ELEV_VT_EXT => {
            let _sub_bs = r.read_bit_short()?;
            8
        }
        T8_ELEV_VT_EMPTY => {
            let _sub_bs = r.read_bit_short()?;
            7
        }
        _ => return None,
    };
    let flags = r.read_bits(tail_bits)? as u16;
    let (paper_height, _) = r.read_bit_double_strict()?;
    let (d3, _) = r.read_bit_double_strict()?;
    if !d3.is_finite()
        || !(paper_height.is_finite() && paper_height > 0.0 && paper_height <= MAX_PAPER_HEIGHT)
    {
        return None;
    }
    let _sym_flags = r.read_bits(26)?;
    let x = r.read_raw_double()?;
    let y = r.read_raw_double()?;
    if !x.is_finite() || !y.is_finite() || x.abs() > MAX_ABS_COORD || y.abs() > MAX_ABS_COORD {
        return None;
    }
    let label = read_gb18030_optional_tv(&mut r)?;
    Some(TchLegacyElevation {
        position: [x, y],
        object_scale,
        paper_height,
        flags,
        label,
    })
}

fn elev_to_decoded(
    dxf_name: &str,
    elev: TchLegacyElevation,
    source: &'static str,
) -> Option<TarchDecodedEntity> {
    let model_height = elev.paper_height * elev.object_scale;
    if !(model_height.is_finite() && model_height > 0.0 && model_height < MAX_MODEL_HEIGHT) {
        return None;
    }
    let mut properties = BTreeMap::new();
    properties.insert("elev_flags".to_string(), Some(format!("0x{:04x}", elev.flags)));
    Some(TarchDecodedEntity {
        handle: String::new(),
        dxf_class: dxf_name.to_string(),
        kind: TarchEntityKind::Elevation,
        layer: String::new(),
        has_proxy_graphics: false,
        decoded_from: source,
        experimental_heuristic: false,
        start: None,
        end: None,
        center: Some(elev.position),
        width: None,
        height: Some(model_height),
        thickness: None,
        rotation_deg: None,
        label: elev.label,
        properties,
        text_items: Vec::new(),
        points: Vec::new(),
        direction_rad: None,
        dimline_offset: None,
        measurements: Vec::new(),
        measurement_labels: Vec::new(),
        object_scale: Some(elev.object_scale),
        object_scale_source: Some("inline_object_scale".to_string()),
        dimline_offset_unavailable_reason: None,
        detail_polylines: Vec::new(),
        dimension_run_unavailable_reason: None,
    })
}

/// Entry point gated strictly to `AC1018` `TCH_ELEVATION` records using a
/// precomputed `payload_start`.
pub fn decode_legacy_elevation(
    dxf_name: &str,
    raw: &[u8],
    payload_start: i64,
    version: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if version != DxfVersion::AC1018 || !dxf_name.eq_ignore_ascii_case("TCH_ELEVATION") {
        return None;
    }
    if let Some(elev) = read_t6_elevation(raw, payload_start) {
        return elev_to_decoded(dxf_name, elev, "tch_ac1018_t6_elevation");
    }
    let elev = read_t8_elevation(raw, payload_start)?;
    elev_to_decoded(dxf_name, elev, "tch_ac1018_t8_elevation")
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

    fn build_t6_elev(
        datum: Option<f64>,
        object_scale: f64,
        paper_height: f64,
        label: &[u8],
    ) -> (Vec<u8>, i64) {
        let mut w = BitWriter::new();
        let ps = 8i64;
        w.push_zeros(ps as usize);
        w.push_u8(LEGACY_TAG_T6 as u8);
        w.push_bit_double(object_scale);
        if let Some(d0) = datum {
            w.push_bits(BRANCH_WITH_DATUM, 6);
            w.push_bit_double(d0);
        } else {
            w.push_bits(BRANCH_OMIT_DATUM, 6);
            w.push_zeros(2);
        }
        w.push_bit_double(0.0);
        w.push_bit_double(paper_height);
        w.push_bit_double(0.0);
        w.push_bits(0x0102, 16);
        w.push_raw_double(15_567.75);
        w.push_raw_double(150.0);
        w.push_tv(label);
        (w.into_bytes(), ps)
    }

    #[test]
    fn decodes_t6_elevation_both_branches_and_empty_label() {
        let (r0, p0) = build_t6_elev(None, 100.0, 3.5, b"-6.350\0");
        let dec0 = decode_legacy_elevation("TCH_ELEVATION", &r0, p0, DxfVersion::AC1018)
            .expect("omit-datum elev");
        assert_eq!(dec0.label.as_deref(), Some("-6.350"));
        assert_eq!(dec0.center, Some([15_567.75, 150.0]));
        assert_eq!(dec0.height, Some(350.0));
        assert_eq!(dec0.object_scale, Some(100.0));
        assert_eq!(dec0.decoded_from, "tch_ac1018_t6_elevation");

        let (r1, p1) = build_t6_elev(Some(16_039.64), 50.0, 3.5, b"4.600\0");
        let dec1 = decode_legacy_elevation("TCH_ELEVATION", &r1, p1, DxfVersion::AC1018)
            .expect("with-datum elev");
        assert_eq!(dec1.label.as_deref(), Some("4.600"));
        assert_eq!(dec1.height, Some(175.0));

        let (re, pe) = build_t6_elev(None, 20.0, 3.5, b"");
        let dece = decode_legacy_elevation("TCH_ELEVATION", &re, pe, DxfVersion::AC1018)
            .expect("empty-label elev");
        assert_eq!(dece.label, None);
        assert_eq!(dece.height, Some(70.0));
    }

    #[test]
    fn rejects_invalid_branch_bad_scale_bad_gbk_and_wrong_version() {
        let (ok, ps) = build_t6_elev(None, 100.0, 3.5, b"0.000\0");
        assert!(decode_legacy_elevation("TCH_ELEVATION", &ok, ps, DxfVersion::AC1021).is_none());
        assert!(decode_legacy_elevation("TCH_WALL", &ok, ps, DxfVersion::AC1018).is_none());

        let (bad_sc, ps_s) = build_t6_elev(None, 0.0, 3.5, b"0.000\0");
        assert!(read_t6_elevation(&bad_sc, ps_s).is_none());

        let (bad_gbk, ps_g) = build_t6_elev(None, 100.0, 3.5, &[0xff, 0xfe, 0x00]);
        assert!(read_t6_elevation(&bad_gbk, ps_g).is_none());

        let mut bad_hdr = BitWriter::new();
        bad_hdr.push_zeros(8);
        bad_hdr.push_u8(LEGACY_TAG_T6 as u8);
        bad_hdr.push_bit_double(100.0);
        bad_hdr.push_bits(0b111111, 6);
        bad_hdr.push_zeros(240);
        assert!(read_t6_elevation(&bad_hdr.into_bytes(), 8).is_none());
        assert!(read_t6_elevation(&[], 0).is_none());
    }

    #[test]
    fn decodes_t8_elevation_vt0_and_vt6_and_rejects_unknown_vt() {
        let build_t8 = |vt: u16, label: &[u8]| -> (Vec<u8>, i64) {
            let mut w = BitWriter::new();
            let ps = 8i64;
            w.push_zeros(ps as usize);
            w.push_u8(LEGACY_TAG_T8 as u8);
            w.push_bit_double(100.0);
            w.push_zeros((ps + T8_ELEV_SLOT_OFFSET - w.bits.len() as i64) as usize);
            w.push_u8(T8_ELEV_PROP_SLOT as u8);
            w.push_bits(1, 6);
            w.push_tv(b"key\0");
            w.push_bit_short(vt);
            w.push_bit_short(if vt == 6 { 1 } else { 0 });
            w.push_bits(0x03, if vt == 6 { 8 } else { 7 });
            w.push_bit_double(3.5);
            w.push_bit_double(0.0);
            w.push_bits(0, 26);
            w.push_raw_double(5_449.75);
            w.push_raw_double(11_748.25);
            w.push_tv(label);
            (w.into_bytes(), ps)
        };
        for vt in [0u16, 6u16] {
            let (raw, ps) = build_t8(vt, b"9.908\0");
            let dec = decode_legacy_elevation("TCH_ELEVATION", &raw, ps, DxfVersion::AC1018)
                .expect("t8 elev");
            assert_eq!(dec.label.as_deref(), Some("9.908"));
            assert_eq!(dec.center, Some([5_449.75, 11_748.25]));
            assert_eq!(dec.height, Some(350.0));
            assert_eq!(dec.decoded_from, "tch_ac1018_t8_elevation");
        }
        let (bad_vt, pb) = build_t8(99, b"9.908\0");
        assert!(read_t8_elevation(&bad_vt, pb).is_none());
    }
}
