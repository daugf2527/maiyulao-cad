//! Deterministic legacy `TCH_ELEVATION` decoder (`AC1015` `tag == 0x05`; `AC1018` `tag ∈ {0x02, 0x03, 0x05, 0x06}`).
//!
//! Strictly anchored at precomputed `payload_start = common_payload_start(raw, handle_bits, version)`
//! (`O(1)` time, zero bit-scans, zero heuristics) and validated against paired `_t3.dwg` ground truth:
//! - `AC1018`, `tag == 0x02` (`TArch 5`, `292/292`): `ps+74` prefix `0x01 + 48b(0) + {0x03,0x05}` or `0x10`,
//!   then `26b sym_flags`, raw LE `(x, y)`, and GB18030 `TV` label (no inline `paper_height`).
//! - `AC1018`, `tag == 0x03` (`TArch 6`, `1,931/1,931`): `ps+74` 6-bit branch (`0b100000` / `0b001000`).
//! - `AC1015 | AC1018`, `tag == 0x05` (`TArch 8`): `slot == 0x04` (`cnt == 1`, `vt ∈ {0, 6}`) or
//!   `slot == 0x08` (empty props, `6b == 0x03`, `96/96`).
//! - `AC1018`, `tag == 0x06` (`305/307`): `slot == 0x04` (`cnt == 1`, `vt == 0`), `2b == 0b01`,
//!   25-byte `TDBXDATAMAP_BLOCK_BEGIN_\0`, `TV(TDBXDATAMAP_BLOCK_END_\0)`, `u8 == 0x03`.

use crate::domains::tarch::normalize_tarch_label_text;
use crate::domains::tarch_binary::TchBitReader;
use crate::domains::tarch_legacy_mleader::{skip_tdb_after_46, LEGACY_TAG_08, TDB_AFTER_46_TAG};
use crate::protocol::{TarchDecodedEntity, TarchEntityKind};
use acadrust::types::DxfVersion;
use encoding_rs::GB18030;
use std::collections::BTreeMap;

const LEGACY_TAG_T5: u64 = 0x02;
const LEGACY_TAG_T6: u64 = 0x03;
const LEGACY_TAG_T8: u64 = 0x05;
const LEGACY_TAG_06: u64 = 0x06;
#[cfg(test)]
const BRANCH_HDR_OFFSET: i64 = 74;
const BRANCH_OMIT_DATUM: u64 = 0b100000;
const BRANCH_WITH_DATUM: u64 = 0b001000;
#[cfg(test)]
const T8_ELEV_SLOT_OFFSET: i64 = 80;
const T8_ELEV_PROP_SLOT: u64 = 0x04;
const T8_ELEV_EMPTY_SLOT: u64 = 0x08;
const T8_ELEV_EMPTY_FLAGS: u64 = 0x03;
const T8_ELEV_VT_EMPTY: i64 = 0;
const T8_ELEV_VT_EXT: i64 = 6;
const TAG06_TDB_PRE_BITS: u64 = 0b01;
const TAG06_POST_BYTE: u64 = 0x03;
const TDB_BEGIN_Z: &[u8] = b"TDBXDATAMAP_BLOCK_BEGIN_\0";
const TDB_END_Z: &[u8] = b"TDBXDATAMAP_BLOCK_END_\0";
const MAX_PAPER_HEIGHT: f64 = 1.0e5;
const MAX_MODEL_HEIGHT: f64 = 1.0e7;
const MAX_ABS_COORD: f64 = 1.0e8;
const MAX_ELEV_TV_LEN: i64 = 256;

#[derive(Debug, Clone, PartialEq)]
pub struct TchLegacyElevation {
    pub position: [f64; 2],
    pub object_scale: f64,
    pub paper_height: Option<f64>,
    pub rotation_rad: Option<f64>,
    pub flags: u32,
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
    if !crate::domains::tarch_legacy_symb::is_valid_gb18030_text_bytes(trimmed) {
        return None;
    }
    let decoded = GB18030.decode_without_bom_handling_and_without_replacement(trimmed)?;
    let normalized = normalize_tarch_label_text(&decoded);
    let trimmed_text = normalized.trim();
    Some((!trimmed_text.is_empty()).then(|| trimmed_text.to_string()))
}

/// Decode an `AC1018` `TArch 6` (`tag == 0x03`) `TCH_ELEVATION` record.
pub fn read_t6_elevation(raw: &[u8], payload_start: i64) -> Option<TchLegacyElevation> {
    let (mut hr, tag, object_scale) =
        crate::domains::tarch_legacy_mleader::open_after_scale(raw, payload_start)?;
    if tag != LEGACY_TAG_T6 {
        return None;
    }
    let branch = hr.read_bits(6)?;
    let mut r = match branch {
        BRANCH_OMIT_DATUM => {
            if hr.read_bits(2)? != 0 {
                return None;
            }
            hr
        }
        BRANCH_WITH_DATUM => {
            let (datum, _) = hr.read_bit_double_strict()?;
            if !datum.is_finite() {
                return None;
            }
            hr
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
        paper_height: Some(paper_height),
        rotation_rad: None,
        flags: flags as u32,
        label,
    })
}

fn read_bytes_exact(r: &mut TchBitReader<'_>, count: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(r.read_bits(8)? as u8);
    }
    Some(out)
}

fn read_t8_elev_prop_header(r: &mut TchBitReader<'_>) -> Option<(i64, u32)> {
    if r.read_bits(6)? != 1 {
        return None;
    }
    let _prop_key = read_gb18030_optional_tv(r)?;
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
    let flags = r.read_bits(tail_bits)? as u32;
    Some((vt, flags))
}

fn read_t8_elev_tail(
    r: &mut TchBitReader<'_>,
    object_scale: f64,
    flags: u32,
) -> Option<TchLegacyElevation> {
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
    let label = read_gb18030_optional_tv(r)?;
    Some(TchLegacyElevation {
        position: [x, y],
        object_scale,
        paper_height: Some(paper_height),
        rotation_rad: None,
        flags,
        label,
    })
}

/// Decode an `AC1018` `TArch 5` (`tag == 0x02`) `TCH_ELEVATION` record.
///
/// `TArch 5` carries no inline `paper_height` field, so `paper_height` stays `None`
/// (zero magic default). Uses `open_after_scale` so `object_scale == 1.0` (2-bit `BD`) aligns.
pub fn read_t5_elevation(raw: &[u8], payload_start: i64) -> Option<TchLegacyElevation> {
    let (mut r, tag, object_scale) =
        crate::domains::tarch_legacy_mleader::open_after_scale(raw, payload_start)?;
    if tag != LEGACY_TAG_T5 || r.read_bits(8)? != 0x01 || r.read_bits(48)? != 0 {
        return None;
    }
    let h2 = r.read_bits(8)?;
    if !matches!(h2, 0x03 | 0x05) {
        return None;
    }
    let flags = r.read_bits(26)? as u32;
    let x = r.read_raw_double()?;
    let y = r.read_raw_double()?;
    if !x.is_finite() || !y.is_finite() || x.abs() > MAX_ABS_COORD || y.abs() > MAX_ABS_COORD {
        return None;
    }
    let label = read_gb18030_optional_tv(&mut r)?;
    Some(TchLegacyElevation {
        position: [x, y],
        object_scale,
        paper_height: None,
        rotation_rad: None,
        flags,
        label,
    })
}

/// Decode an `AC1015` / `AC1018` `TArch 8` (`tag == 0x05`) `TCH_ELEVATION` record.
///
/// Supports `slot == 0x04` (single-entry property block with `vt ∈ {0, 6}`) and
/// `slot == 0x08` (empty property block, `6b == 0x03`).
pub fn read_t8_elevation(raw: &[u8], payload_start: i64) -> Option<TchLegacyElevation> {
    let (mut r, tag, object_scale) =
        crate::domains::tarch_legacy_mleader::open_after_scale(raw, payload_start)?;
    if tag != LEGACY_TAG_T8 {
        return None;
    }
    let _fl6 = r.read_bits(6)?;
    let slot = r.read_bits(8)?;
    let flags = match slot {
        T8_ELEV_PROP_SLOT => read_t8_elev_prop_header(&mut r)?.1,
        T8_ELEV_EMPTY_SLOT => {
            let f = r.read_bits(6)?;
            if f != T8_ELEV_EMPTY_FLAGS {
                return None;
            }
            f as u32
        }
        _ => return None,
    };
    read_t8_elev_tail(&mut r, object_scale, flags)
}

/// Decode an `AC1018` `tag == 0x06` `TCH_ELEVATION` record carrying an empty `TDBXDATAMAP`.
pub fn read_tag06_elevation(raw: &[u8], payload_start: i64) -> Option<TchLegacyElevation> {
    let (mut r, tag, object_scale) =
        crate::domains::tarch_legacy_mleader::open_after_scale(raw, payload_start)?;
    if tag != LEGACY_TAG_06 {
        return None;
    }
    let _fl6 = r.read_bits(6)?;
    if r.read_bits(8)? != T8_ELEV_PROP_SLOT {
        return None;
    }
    let (vt, flags) = read_t8_elev_prop_header(&mut r)?;
    if vt != T8_ELEV_VT_EMPTY || r.read_bits(2)? != TAG06_TDB_PRE_BITS {
        return None;
    }
    if read_bytes_exact(&mut r, TDB_BEGIN_Z.len())?.as_slice() != TDB_BEGIN_Z {
        return None;
    }
    let end_len = r.read_bit_short()?;
    if end_len != TDB_END_Z.len() as i64
        || read_bytes_exact(&mut r, end_len as usize)?.as_slice() != TDB_END_Z
    {
        return None;
    }
    if r.read_bits(8)? != TAG06_POST_BYTE {
        return None;
    }
    read_t8_elev_tail(&mut r, object_scale, flags)
}

/// Decode an `AC1018` `tag == 0x08` `TCH_ELEVATION` record carrying `rot_rad`, `slot == 0x04`
/// properties, a `0x46`-prefixed `TDBXDATAMAP`, a GUID `TV`, and `post == 0x03`.
pub fn read_tag08_elevation(raw: &[u8], payload_start: i64) -> Option<TchLegacyElevation> {
    let (mut r, tag, object_scale) =
        crate::domains::tarch_legacy_mleader::open_after_scale(raw, payload_start)?;
    if tag != LEGACY_TAG_08 {
        return None;
    }
    let (rot_rad, _) = r.read_bit_double_strict()?;
    if !rot_rad.is_finite() || r.read_bits(4)? != 0 {
        return None;
    }
    if r.read_bits(8)? != T8_ELEV_PROP_SLOT {
        return None;
    }
    let (_vt, flags) = read_t8_elev_prop_header(&mut r)?;
    if r.read_bits(8)? != TDB_AFTER_46_TAG {
        return None;
    }
    skip_tdb_after_46(&mut r)?;
    let _guid = read_gb18030_optional_tv(&mut r)?;
    if r.read_bits(8)? != TAG06_POST_BYTE {
        return None;
    }
    let mut elev = read_t8_elev_tail(&mut r, object_scale, flags)?;
    elev.rotation_rad = (rot_rad.is_finite() && rot_rad != 0.0).then_some(rot_rad);
    Some(elev)
}

fn elev_to_decoded(
    dxf_name: &str,
    elev: TchLegacyElevation,
    source: &'static str,
) -> Option<TarchDecodedEntity> {
    let height = match elev.paper_height {
        Some(ph) => {
            let mh = ph * elev.object_scale;
            if !(mh.is_finite() && mh > 0.0 && mh < MAX_MODEL_HEIGHT) {
                return None;
            }
            Some(mh)
        }
        None => None,
    };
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
        height,
        thickness: None,
        rotation_deg: elev.rotation_rad.map(f64::to_degrees).filter(|d| d.is_finite()),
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
        extra_texts: Vec::new(),
        dimension_run_unavailable_reason: None,
    })
}

/// Entry point gated strictly to legacy `AC1015` / `AC1018` `TCH_ELEVATION` records using a
/// precomputed `payload_start`.
pub fn decode_legacy_elevation(
    dxf_name: &str,
    raw: &[u8],
    payload_start: i64,
    version: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if !dxf_name.eq_ignore_ascii_case("TCH_ELEVATION") {
        return None;
    }
    match version {
        DxfVersion::AC1015 => {
            let elev = read_t8_elevation(raw, payload_start)?;
            elev_to_decoded(dxf_name, elev, "tch_ac1015_t8_elevation")
        }
        DxfVersion::AC1018 => {
            if let Some(elev) = read_t5_elevation(raw, payload_start) {
                elev_to_decoded(dxf_name, elev, "tch_ac1018_t5_elevation")
            } else if let Some(elev) = read_t6_elevation(raw, payload_start) {
                elev_to_decoded(dxf_name, elev, "tch_ac1018_t6_elevation")
            } else if let Some(elev) = read_t8_elevation(raw, payload_start) {
                elev_to_decoded(dxf_name, elev, "tch_ac1018_t8_elevation")
            } else if let Some(elev) = read_tag06_elevation(raw, payload_start) {
                elev_to_decoded(dxf_name, elev, "tch_ac1018_tag06_elevation")
            } else {
                let elev = read_tag08_elevation(raw, payload_start)?;
                elev_to_decoded(dxf_name, elev, "tch_ac1018_tag08_elevation")
            }
        }
        _ => None,
    }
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

    #[test]
    fn decodes_t5_tag06_and_slot08_elevations_and_rejects_bad_headers() {
        let mut w_t5 = BitWriter::new();
        let ps = 8i64;
        w_t5.push_zeros(ps as usize);
        w_t5.push_u8(LEGACY_TAG_T5 as u8);
        w_t5.push_bit_double(100.0);
        w_t5.push_zeros((ps + BRANCH_HDR_OFFSET - w_t5.bits.len() as i64) as usize);
        w_t5.push_u8(0x01);
        w_t5.push_zeros(48);
        w_t5.push_u8(0x03);
        w_t5.push_bits(0x0400106, 26);
        w_t5.push_raw_double(798_007.6385);
        w_t5.push_raw_double(109_318.2297);
        w_t5.push_tv(b"0.00000\0");
        let dec_t5 = decode_legacy_elevation("TCH_ELEVATION", &w_t5.into_bytes(), ps, DxfVersion::AC1018)
            .expect("t5 0x01 elev");
        assert_eq!(dec_t5.decoded_from, "tch_ac1018_t5_elevation");
        assert_eq!(dec_t5.height, None);
        assert_eq!(dec_t5.label.as_deref(), Some("0.00000"));
        assert_eq!(dec_t5.center, Some([798_007.6385, 109_318.2297]));

        let mut w_t5_short = BitWriter::new();
        w_t5_short.push_zeros(ps as usize);
        w_t5_short.push_u8(LEGACY_TAG_T5 as u8);
        w_t5_short.push_bit_double(1.0);
        w_t5_short.push_u8(0x01);
        w_t5_short.push_zeros(48);
        w_t5_short.push_u8(0x03);
        w_t5_short.push_bits(0x0400131, 26);
        w_t5_short.push_raw_double(261.24);
        w_t5_short.push_raw_double(370.45);
        w_t5_short.push_tv(b"36.7\0");
        let dec_s = decode_legacy_elevation(
            "TCH_ELEVATION",
            &w_t5_short.into_bytes(),
            ps,
            DxfVersion::AC1018,
        )
        .expect("t5 0x10 elev");
        assert_eq!(dec_s.label.as_deref(), Some("36.7"));
        assert_eq!(dec_s.height, None);

        let build_s8 = |fl: u64| -> Vec<u8> {
            let mut w = BitWriter::new();
            w.push_zeros(ps as usize);
            w.push_u8(LEGACY_TAG_T8 as u8);
            w.push_bit_double(100.0);
            w.push_zeros((ps + T8_ELEV_SLOT_OFFSET - w.bits.len() as i64) as usize);
            w.push_u8(T8_ELEV_EMPTY_SLOT as u8);
            w.push_bits(fl, 6);
            w.push_bit_double(3.5);
            w.push_bit_double(0.0);
            w.push_bits(0, 26);
            w.push_raw_double(1_164_750.02);
            w.push_raw_double(224_948.58);
            w.push_tv(b"3.6\0");
            w.into_bytes()
        };
        let dec_15 = decode_legacy_elevation("TCH_ELEVATION", &build_s8(0x03), ps, DxfVersion::AC1015)
            .expect("ac1015 slot=0x08");
        assert_eq!(dec_15.decoded_from, "tch_ac1015_t8_elevation");
        assert_eq!(dec_15.height, Some(350.0));
        assert!(read_t8_elevation(&build_s8(0x02), ps).is_none());

        let build_tag06 = |post: u8| -> Vec<u8> {
            let mut w = BitWriter::new();
            w.push_zeros(ps as usize);
            w.push_u8(LEGACY_TAG_06 as u8);
            w.push_bit_double(150.0);
            w.push_zeros((ps + T8_ELEV_SLOT_OFFSET - w.bits.len() as i64) as usize);
            w.push_u8(T8_ELEV_PROP_SLOT as u8);
            w.push_bits(1, 6);
            w.push_tv(b"k\0");
            w.push_bit_short(0);
            w.push_bit_short(0);
            w.push_bits(0x46, 7);
            w.push_bits(TAG06_TDB_PRE_BITS, 2);
            for &b in TDB_BEGIN_Z {
                w.push_u8(b);
            }
            w.push_tv(TDB_END_Z);
            w.push_u8(post);
            w.push_bit_double(3.5);
            w.push_bit_double(0.0);
            w.push_bits(0, 26);
            w.push_raw_double(4_450_035.585);
            w.push_raw_double(260_696.793);
            w.push_tv(b"-5.900\0");
            w.into_bytes()
        };
        let dec_06 = decode_legacy_elevation(
            "TCH_ELEVATION",
            &build_tag06(TAG06_POST_BYTE as u8),
            ps,
            DxfVersion::AC1018,
        )
        .expect("tag06 elev");
        assert_eq!(dec_06.decoded_from, "tch_ac1018_tag06_elevation");
        assert_eq!(dec_06.height, Some(525.0));
        assert_eq!(dec_06.label.as_deref(), Some("-5.900"));
        assert!(read_tag06_elevation(&build_tag06(0x04), ps).is_none());
        assert!(decode_legacy_elevation("TCH_ELEVATION", &build_tag06(0x03), ps, DxfVersion::AC1021).is_none());
    }

    #[test]
    fn decodes_tag08_elevation_with_rotation_and_non_empty_tdb() {
        let ps = 8i64;
        let build_tag08 = |rot_rad: f64, pad4: u64, post: u8| -> Vec<u8> {
            let mut w = BitWriter::new();
            w.push_zeros(ps as usize);
            w.push_u8(LEGACY_TAG_08 as u8);
            w.push_bit_double(100.0);
            w.push_bit_double(rot_rad);
            w.push_bits(pad4, 4);
            w.push_u8(T8_ELEV_PROP_SLOT as u8);
            w.push_bits(1, 6);
            w.push_tv(b"k\0");
            w.push_bit_short(0);
            w.push_bit_short(0);
            w.push_bits(0x46, 7);
            w.push_u8(TDB_AFTER_46_TAG as u8);
            w.push_bits(0b01, 2);
            for &b in TDB_BEGIN_Z {
                w.push_u8(b);
            }
            w.push_tv(b"T20s1\0");
            w.push_bits(0x108, 10);
            w.push_tv(b"meta\0");
            w.push_tv(TDB_END_Z);
            w.push_tv(b"{aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee}\0");
            w.push_u8(post);
            w.push_bit_double(3.5);
            w.push_bit_double(0.0);
            w.push_bits(0, 26);
            w.push_raw_double(12_345.5);
            w.push_raw_double(67_890.25);
            w.push_tv(b"3.600\0");
            w.into_bytes()
        };
        let dec_rot = decode_legacy_elevation(
            "TCH_ELEVATION",
            &build_tag08(std::f64::consts::FRAC_PI_2, 0, TAG06_POST_BYTE as u8),
            ps,
            DxfVersion::AC1018,
        )
        .expect("tag08 rotated elev");
        assert_eq!(dec_rot.decoded_from, "tch_ac1018_tag08_elevation");
        assert_eq!(dec_rot.rotation_deg, Some(90.0));
        assert_eq!(dec_rot.center, Some([12_345.5, 67_890.25]));
        assert_eq!(dec_rot.height, Some(350.0));
        assert_eq!(dec_rot.label.as_deref(), Some("3.600"));

        let dec_zero = decode_legacy_elevation(
            "TCH_ELEVATION",
            &build_tag08(0.0, 0, TAG06_POST_BYTE as u8),
            ps,
            DxfVersion::AC1018,
        )
        .expect("tag08 zero-rot elev");
        assert_eq!(dec_zero.rotation_deg, None);

        assert!(read_tag08_elevation(&build_tag08(0.0, 1, TAG06_POST_BYTE as u8), ps).is_none());
        assert!(read_tag08_elevation(&build_tag08(0.0, 0, 0x04), ps).is_none());
        assert!(decode_legacy_elevation(
            "TCH_ELEVATION",
            &build_tag08(0.0, 0, TAG06_POST_BYTE as u8),
            ps,
            DxfVersion::AC1021
        )
        .is_none());
    }
}
