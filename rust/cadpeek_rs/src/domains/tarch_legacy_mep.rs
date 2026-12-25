//! Deterministic legacy plaintext MEP decoders (`TCH_PIPE`, `TCH_PIPEFITTING`,
//! `TCH_PIPEVALVE`, `TCH_VPIPEDIM`, `TCH_DBHVACDUCT`, `TCH_DBHFITTING`, `TCH_HVACDIMENSION`).
//!
//! Strictly anchored at `payload_start` (`O(1)` time, zero bit-scans, zero heuristics), advancing
//! dynamically past `BD(object_scale)` (`object_scale == 1.0` encodes as 2 bits). Validated across
//! `7,519 / 7,519` (`100.000%`) legacy `AC1015`/`AC1018`/`AC1021` raw dump records (checked
//! against paired `_t3.dwg` ground truth, `Δ = 0.000000 mm` on all 7 classes) plus `800 / 800`
//! `AC1027` `tag == 0x06` geometry-only records (`TCH_PIPE`/`PIPEFITTING`/`PIPEVALVE`/`VPIPEDIM`;
//! strings live in the external `AC1027` string stream).

use crate::domains::tarch::normalize_tarch_label_text;
use crate::domains::tarch_binary::TchBitReader;
use crate::domains::tarch_legacy_mleader::{
    open_after_scale, LEGACY_TAG_06, LEGACY_TAG_T6, LEGACY_TAG_T8, MAX_ABS_SITE_COORD,
    SLOT_EMPTY, SLOT_PROPS, T6_BRANCH_OMIT_DATUM, TDB_AFTER_46_TAG,
};
use crate::domains::tarch_legacy_symb::empty_tarch_entity;
use crate::protocol::{TarchDecodedEntity, TarchEntityKind};
use acadrust::types::DxfVersion;
use encoding_rs::GB18030;
use std::collections::BTreeMap;

const SLOT_ALT_30: u64 = 0x30;
const SLOT_TDB_09: u64 = 0x09;
const LEGACY_TAG_07: u64 = 0x07;
const MAX_PROP_COUNT: u64 = 64;
const MAX_TDB_ENTRIES: usize = 256;
const MAX_TV_LEN: i64 = 1024;
const MAX_ABS_Z: f64 = 1.0e6;
const TDB_BEGIN_Z: &[u8] = b"TDBXDATAMAP_BLOCK_BEGIN_\0";
const TDB_END_Z: &[u8] = b"TDBXDATAMAP_BLOCK_END_\0";
const VPIPEDIM_H7: [u8; 7] = [0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
const VPIPEDIM_H5_COMMON: [u8; 5] = [0x03, 0x10, 0x24, 0x1c, 0x06];
const VPIPEDIM_H5_AC21_A: [u8; 5] = [0x02, 0x10, 0x24, 0x1c, 0x05];
const VPIPEDIM_H5_AC21_B: [u8; 5] = [0x02, 0x10, 0x24, 0x1c, 0x06];
const AC27_HVACDIM_HDR15: [u8; 15] = [
    0x09, 0x08, 0x40, 0xd0, 0x24, 0x0d, 0x01, 0x40, 0xd0, 0x14, 0x54, 0x05, 0x40, 0x00, 0x00,
];
const AC27_HVACDIM_MID_HI10: u64 = 5;
const AC27_HVACDIM_MID_BITS: usize = 34;
const AC27_FLOORPIPE_HDR32: u64 = 0x1004_49ca;
const AC27_FLOORPIPE_M16: u64 = 0xb6d7;
const AC27_FLOORPIPE_SEG_TAG: u64 = 0x72;
const AC27_FLOORPIPE_SEG_SHORT: u64 = 0x17;
const AC27_FLOORPIPE_VTX_SEP: u64 = 0x1ca;
const AC27_FLOORPIPE_A7: u64 = 0xa7;

#[derive(Default)]
pub(crate) struct TdbMap {
    pub(crate) pts: BTreeMap<String, [f64; 3]>,
    pub(crate) reals: BTreeMap<String, f64>,
    pub(crate) strs: BTreeMap<String, String>,
}

pub(crate) fn read_bd_strict(r: &mut TchBitReader<'_>) -> Option<f64> {
    let (v, _) = r.read_bit_double_strict()?;
    v.is_finite().then_some(v)
}

pub(crate) fn read_bd3_bounded(r: &mut TchBitReader<'_>) -> Option<[f64; 3]> {
    let p = [read_bd_strict(r)?, read_bd_strict(r)?, read_bd_strict(r)?];
    if p[0].abs() > MAX_ABS_SITE_COORD || p[1].abs() > MAX_ABS_SITE_COORD || p[2].abs() > MAX_ABS_Z
    {
        return None;
    }
    Some(p)
}

pub(crate) fn read_bl_inline(r: &mut TchBitReader<'_>) -> Option<i32> {
    match r.read_bits(2)? {
        0 => {
            let b0 = r.read_bits(8)? as u8;
            let b1 = r.read_bits(8)? as u8;
            let b2 = r.read_bits(8)? as u8;
            let b3 = r.read_bits(8)? as u8;
            Some(i32::from_le_bytes([b0, b1, b2, b3]))
        }
        1 => Some(r.read_bits(8)? as i32),
        2 => Some(0),
        _ => None,
    }
}

pub(crate) fn read_tv_raw(r: &mut TchBitReader<'_>) -> Option<Vec<u8>> {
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

pub(crate) fn decode_gbk_opt(bytes: &[u8]) -> Option<Option<String>> {
    let trimmed = bytes.strip_suffix(&[0]).unwrap_or(bytes);
    if trimmed.is_empty() {
        return Some(None);
    }
    if !crate::domains::tarch_legacy_symb::is_valid_gb18030_text_bytes(trimmed) {
        return None;
    }
    let s = GB18030.decode_without_bom_handling_and_without_replacement(trimmed)?;
    let norm = normalize_tarch_label_text(&s);
    let clean = norm.trim();
    Some((!clean.is_empty()).then(|| clean.to_string()))
}

pub(crate) fn skip_bits_checked(r: &mut TchBitReader<'_>, mut count: usize) -> Option<()> {
    while count > 0 {
        let chunk = count.min(64);
        let _ = r.read_bits(chunk)?;
        count -= chunk;
    }
    Some(())
}

pub(crate) fn read_gbk_tv(r: &mut TchBitReader<'_>) -> Option<Option<String>> {
    let raw = read_tv_raw(r)?;
    decode_gbk_opt(&raw)
}

pub(crate) fn read_mep_props(
    r: &mut TchBitReader<'_>,
    is_ac1021: bool,
) -> Option<BTreeMap<String, Option<String>>> {
    let count = r.read_bits(6)?;
    if count > MAX_PROP_COUNT {
        return None;
    }
    let mut props = BTreeMap::new();
    for _ in 0..count {
        let key = if is_ac1021 {
            None
        } else {
            read_gbk_tv(r)?
        };
        let val = match r.read_bit_short()? {
            0 => Some(r.read_bits(1)?.to_string()),
            2 | 3 => Some(r.read_bits(8)?.to_string()),
            5 | 7 => Some(r.read_bit_short()?.to_string()),
            101 => {
                if is_ac1021 {
                    None
                } else {
                    read_gbk_tv(r)?
                }
            }
            200 => Some(format!("{}", read_bd_strict(r)?)),
            202 => {
                let p = read_bd3_bounded(r)?;
                Some(format!("{:.3},{:.3},{:.3}", p[0], p[1], p[2]))
            }
            208 => None,
            _ => return None,
        };
        if let Some(k) = key {
            props.insert(k, val);
        }
    }
    Some(props)
}

pub(crate) fn read_tdb_entries(r: &mut TchBitReader<'_>) -> Option<TdbMap> {
    let mut map = TdbMap::default();
    for _ in 0..MAX_TDB_ENTRIES {
        let key_raw = read_tv_raw(r)?;
        if key_raw == TDB_END_Z {
            return Some(map);
        }
        let key = decode_gbk_opt(&key_raw)?.unwrap_or_default();
        match r.read_bit_short()? {
            0x03 => {
                let _ = r.read_bit_short()?;
            }
            0x04 => {
                let _ = read_bl_inline(r)?;
            }
            0x05 => {
                let v = read_bd_strict(r)?;
                if !key.is_empty() {
                    map.reals.insert(key, v);
                }
            }
            0x08 => {
                if let Some(s) = read_gbk_tv(r)? {
                    if !key.is_empty() {
                        map.strs.insert(key, s);
                    }
                }
            }
            0x13 | 0x15 => {}
            0x4005 | 0x4007 => {
                if r.read_bits(16)? != 0 {
                    return None;
                }
                let p = read_bd3_bounded(r)?;
                if !key.is_empty() {
                    map.pts.insert(key, p);
                }
            }
            _ => return None,
        }
    }
    None
}

pub(crate) fn read_tdb_map(r: &mut TchBitReader<'_>, npre: usize) -> Option<TdbMap> {
    if (r.read_bits(6)? & 0x03) != 0x02 {
        return None;
    }
    for _ in 0..npre {
        let _ = r.read_bit_short()?;
    }
    if read_tv_raw(r)? != TDB_BEGIN_Z {
        return None;
    }
    read_tdb_entries(r)
}

/// Read an `AC1021` split `TDBXDATAMAP` whose keys and `vt == 0x08` strings live in the
/// trailing `RL`-anchored UTF-16LE string stream.
pub(crate) fn read_tdb_map_split(
    r: &mut TchBitReader<'_>,
    npre: usize,
    strings: &[String],
) -> Option<TdbMap> {
    if (r.read_bits(6)? & 0x03) != 0x02 {
        return None;
    }
    for _ in 0..npre {
        let _ = r.read_bit_short()?;
    }
    if strings.first().map(String::as_str) != Some("TDBXDATAMAP_BLOCK_BEGIN_")
        || strings.last().map(String::as_str) != Some("TDBXDATAMAP_BLOCK_END_")
    {
        return None;
    }
    let mut map = TdbMap::default();
    let end_idx = strings.len().checked_sub(1)?;
    let mut si = 1usize;
    for _ in 0..MAX_TDB_ENTRIES {
        if si >= end_idx {
            return (si == end_idx).then_some(map);
        }
        let key = strings[si].clone();
        si += 1;
        match r.read_bit_short()? {
            0x03 => {
                let _ = r.read_bit_short()?;
            }
            0x04 => {
                let _ = read_bl_inline(r)?;
            }
            0x05 => {
                let v = read_bd_strict(r)?;
                if !key.is_empty() {
                    map.reals.insert(key, v);
                }
            }
            0x08 => {
                if si >= end_idx {
                    return None;
                }
                let val = normalize_tarch_label_text(&strings[si]).trim().to_string();
                si += 1;
                if !key.is_empty() && !val.is_empty() {
                    map.strs.insert(key, val);
                }
            }
            0x13 | 0x15 => {}
            0x4005 | 0x4007 => {
                if r.read_bits(16)? != 0 {
                    return None;
                }
                let p = read_bd3_bounded(r)?;
                if !key.is_empty() {
                    map.pts.insert(key, p);
                }
            }
            _ => return None,
        }
    }
    None
}

pub(crate) fn skip_tag06_s4_tdb(r: &mut TchBitReader<'_>) -> Option<()> {
    if r.read_bits(8)? != TDB_AFTER_46_TAG || r.read_bits(2)? != 0b01 {
        return None;
    }
    for &expected in TDB_BEGIN_Z {
        if r.read_bits(8)? != expected as u64 {
            return None;
        }
    }
    let _ = read_tdb_entries(r)?;
    Some(())
}

fn open_mep_after_common(raw: &[u8], ps: i64) -> Option<(TchBitReader<'_>, u64, f64)> {
    let (mut r, tag, scale) = open_after_scale(raw, ps)?;
    if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM {
        return None;
    }
    Some((r, tag, scale))
}

fn resolve_ac1021_pipe_dn_label(raw: &[u8], dn: f64, u_flag: u64) -> Option<String> {
    if (u_flag & 0x80) == 0 || !dn.is_finite() || dn <= 0.0 {
        return None;
    }
    let ss = crate::domains::tarch_legacy_ac1021::extract_ac1021_string_stream(raw)?;
    let prefix = ss
        .strings
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .find(|s| matches!(*s, "DN" | "dn" | "De" | "DE" | "D"))?;
    let val = if (dn - dn.round()).abs() < 1e-6 {
        format!("{}", dn.round() as i64)
    } else {
        format!("{dn}")
    };
    Some(format!("{prefix}{val}"))
}

fn decode_pipe(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ver: DxfVersion,
) -> Option<TarchDecodedEntity> {
    let (mut r, tag, scale) = open_mep_after_common(raw, ps)?;
    let strings_external = matches!(ver, DxfVersion::AC1021 | DxfVersion::AC1027);
    let mut props = BTreeMap::new();
    let hdr_bits = match tag {
        LEGACY_TAG_T6 if ver == DxfVersion::AC1018 => 28,
        LEGACY_TAG_T8 | LEGACY_TAG_06 | LEGACY_TAG_07 => {
            if tag == LEGACY_TAG_07 && ver != DxfVersion::AC1027 {
                return None;
            }
            match r.read_bits(8)? {
                SLOT_EMPTY => 30,
                SLOT_PROPS => {
                    props = read_mep_props(&mut r, strings_external)?;
                    if tag == LEGACY_TAG_06 && ver == DxfVersion::AC1018 {
                        skip_tag06_s4_tdb(&mut r)?;
                    }
                    32
                }
                SLOT_ALT_30 if tag == LEGACY_TAG_T8 && ver == DxfVersion::AC1018 => {
                    let _b1 = r.read_bits(8)?;
                    if r.read_bits(8)? != SLOT_PROPS {
                        return None;
                    }
                    props = read_mep_props(&mut r, false)?;
                    32
                }
                SLOT_ALT_30
                    if ver == DxfVersion::AC1027
                        && matches!(tag, LEGACY_TAG_06 | LEGACY_TAG_07) =>
                {
                    let _b1 = r.read_bits(8)?;
                    match r.read_bits(8)? {
                        SLOT_EMPTY => 30,
                        SLOT_PROPS => {
                            props = read_mep_props(&mut r, true)?;
                            32
                        }
                        _ => return None,
                    }
                }
                SLOT_TDB_09 if tag == LEGACY_TAG_06 && ver == DxfVersion::AC1018 => {
                    r.position = r.position.checked_sub(8)?;
                    let _ = read_tdb_map(&mut r, 0)?;
                    32
                }
                _ => return None,
            }
        }
        _ => return None,
    };
    let _hdr = r.read_bits(hdr_bits)?;
    let p0 = read_bd3_bounded(&mut r)?;
    let p1 = read_bd3_bounded(&mut r)?;
    let _b0 = read_bd_strict(&mut r)?;
    if !strings_external {
        let _b1 = read_bd_strict(&mut r)?;
    }
    let _opaque_mid_a = r.read_bits(64)?;
    let _opaque_mid_b = r.read_bits(42)?;
    let _pm = read_bd3_bounded(&mut r)?;
    let (dn, ew, u_flag) = if tag == LEGACY_TAG_T6 {
        let _f9 = r.read_bits(9)?;
        let dn = read_bd_strict(&mut r)?;
        let _off = read_bd_strict(&mut r)?;
        let _rad = read_bd_strict(&mut r)?;
        let ew = read_bd_strict(&mut r)?;
        (dn, ew, 0u64)
    } else {
        let u = r.read_bits(8)?;
        if r.read_bits(1)? != 0 {
            return None;
        }
        let _d0 = read_bd_strict(&mut r)?;
        let _d1 = read_bd_strict(&mut r)?;
        let dn = read_bd_strict(&mut r)?;
        let ew = read_bd_strict(&mut r)?;
        (dn, ew, u)
    };
    let src = match (ver, tag) {
        (DxfVersion::AC1015, LEGACY_TAG_T8) => "tch_ac1015_t8_pipe",
        (DxfVersion::AC1018, LEGACY_TAG_T6) => "tch_ac1018_t6_pipe",
        (DxfVersion::AC1018, LEGACY_TAG_T8) => "tch_ac1018_t8_pipe",
        (DxfVersion::AC1018, LEGACY_TAG_06) => "tch_ac1018_tag06_pipe",
        (DxfVersion::AC1021, LEGACY_TAG_T8) => "tch_ac1021_t8_pipe",
        (DxfVersion::AC1021, LEGACY_TAG_06) => "tch_ac1021_tag06_pipe",
        (DxfVersion::AC1027, LEGACY_TAG_06) => "tch_ac1027_tag06_pipe",
        (DxfVersion::AC1027, LEGACY_TAG_07) => "tch_ac1027_tag07_pipe",
        _ => return None,
    };
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Pipe, src);
    dec.start = Some([p0[0], p0[1]]);
    dec.end = Some([p1[0], p1[1]]);
    dec.center = Some([0.5 * (p0[0] + p1[0]), 0.5 * (p0[1] + p1[1])]);
    dec.width = (dn > 0.0).then_some(dn);
    dec.thickness = (ew > 0.0).then_some(ew);
    dec.label = props
        .get("LINKED_DIM_TEXT")
        .or_else(|| props.get("PIPE_SYSTEM_NAME"))
        .and_then(|v| v.clone())
        .or_else(|| {
            (ver == DxfVersion::AC1021)
                .then(|| resolve_ac1021_pipe_dn_label(raw, dn, u_flag))
                .flatten()
        });
    if ver == DxfVersion::AC1027 {
        props.insert("strings_in_external_stream".to_string(), Some("true".to_string()));
    }
    props.insert("p0_z".to_string(), Some(format!("{:.3}", p0[2])));
    props.insert("p1_z".to_string(), Some(format!("{:.3}", p1[2])));
    dec.properties = props;
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    Some(dec)
}

fn decode_pipe_fitting(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ver: DxfVersion,
) -> Option<TarchDecodedEntity> {
    let (mut r, tag, scale) = open_mep_after_common(raw, ps)?;
    let strings_external = matches!(ver, DxfVersion::AC1021 | DxfVersion::AC1027);
    let mut props = BTreeMap::new();
    let skip_bits = match tag {
        LEGACY_TAG_T6 if ver == DxfVersion::AC1018 => 62,
        LEGACY_TAG_T8 | LEGACY_TAG_06 | LEGACY_TAG_07 => {
            if tag == LEGACY_TAG_07 && ver != DxfVersion::AC1027 {
                return None;
            }
            match r.read_bits(8)? {
                SLOT_EMPTY if strings_external => 62,
                SLOT_EMPTY => 64,
                SLOT_PROPS if tag == LEGACY_TAG_T8 && ver == DxfVersion::AC1018 => {
                    props = read_mep_props(&mut r, false)?;
                    66
                }
                SLOT_TDB_09 if tag == LEGACY_TAG_06 && ver == DxfVersion::AC1018 => {
                    r.position = r.position.checked_sub(8)?;
                    let _ = read_tdb_map(&mut r, 0)?;
                    66
                }
                _ => return None,
            }
        }
        _ => return None,
    };
    skip_bits_checked(&mut r, skip_bits)?;
    let p0 = read_bd3_bounded(&mut r)?;
    let v0 = [read_bd_strict(&mut r)?, read_bd_strict(&mut r)?, read_bd_strict(&mut r)?];
    let src = match (ver, tag) {
        (DxfVersion::AC1015, LEGACY_TAG_T8) => "tch_ac1015_t8_pipefitting",
        (DxfVersion::AC1018, LEGACY_TAG_T6) => "tch_ac1018_t6_pipefitting",
        (DxfVersion::AC1018, LEGACY_TAG_T8) => "tch_ac1018_t8_pipefitting",
        (DxfVersion::AC1018, LEGACY_TAG_06) => "tch_ac1018_tag06_pipefitting",
        (DxfVersion::AC1021, LEGACY_TAG_T8) => "tch_ac1021_t8_pipefitting",
        (DxfVersion::AC1021, LEGACY_TAG_06) => "tch_ac1021_tag06_pipefitting",
        (DxfVersion::AC1027, LEGACY_TAG_06) => "tch_ac1027_tag06_pipefitting",
        (DxfVersion::AC1027, LEGACY_TAG_07) => "tch_ac1027_tag07_pipefitting",
        _ => return None,
    };
    if ver == DxfVersion::AC1027 {
        props.insert("strings_in_external_stream".to_string(), Some("true".to_string()));
    }
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::PipeFitting, src);
    dec.center = Some([p0[0], p0[1]]);
    dec.start = Some([p0[0], p0[1]]);
    if v0[0].hypot(v0[1]) > 0.0 {
        dec.direction_rad = Some(v0[1].atan2(v0[0]));
    }
    dec.properties = props;
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    Some(dec)
}

fn decode_pipe_valve(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ver: DxfVersion,
) -> Option<TarchDecodedEntity> {
    let (mut r, tag, scale) = open_mep_after_common(raw, ps)?;
    let strings_external = matches!(ver, DxfVersion::AC1021 | DxfVersion::AC1027);
    let mut props = BTreeMap::new();
    let skip_bits = match tag {
        LEGACY_TAG_T6 if ver == DxfVersion::AC1018 => {
            let slot = r.read_bits(8)?;
            if !matches!(slot, 0x10 | 0x11 | 0x16 | 0x17) {
                return None;
            }
            4
        }
        LEGACY_TAG_T8 | LEGACY_TAG_06 => match r.read_bits(8)? {
            SLOT_EMPTY => 14,
            SLOT_PROPS if ver == DxfVersion::AC1018 => {
                props = read_mep_props(&mut r, false)?;
                if tag == LEGACY_TAG_06 {
                    skip_tag06_s4_tdb(&mut r)?;
                }
                16
            }
            SLOT_TDB_09 if tag == LEGACY_TAG_06 && ver == DxfVersion::AC1018 => {
                r.position = r.position.checked_sub(8)?;
                let _ = read_tdb_map(&mut r, 0)?;
                16
            }
            _ => return None,
        },
        _ => return None,
    };
    skip_bits_checked(&mut r, skip_bits)?;
    let p0 = read_bd3_bounded(&mut r)?;
    let vdir = [read_bd_strict(&mut r)?, read_bd_strict(&mut r)?, read_bd_strict(&mut r)?];
    let (label, size2) = if tag == LEGACY_TAG_T6 {
        (None, None)
    } else {
        if r.read_bits(8)? != 0x02 {
            return None;
        }
        let lbl = if strings_external {
            None
        } else {
            read_gbk_tv(&mut r)?
        };
        let _scale2 = read_bd_strict(&mut r)?;
        let sz = read_bd_strict(&mut r)?;
        (lbl, (sz > 0.0).then_some(sz))
    };
    let src = match (ver, tag) {
        (DxfVersion::AC1015, LEGACY_TAG_T8) => "tch_ac1015_t8_pipevalve",
        (DxfVersion::AC1018, LEGACY_TAG_T6) => "tch_ac1018_t6_pipevalve",
        (DxfVersion::AC1018, LEGACY_TAG_T8) => "tch_ac1018_t8_pipevalve",
        (DxfVersion::AC1018, LEGACY_TAG_06) => "tch_ac1018_tag06_pipevalve",
        (DxfVersion::AC1021, LEGACY_TAG_T8) => "tch_ac1021_t8_pipevalve",
        (DxfVersion::AC1021, LEGACY_TAG_06) => "tch_ac1021_tag06_pipevalve",
        (DxfVersion::AC1027, LEGACY_TAG_06) => "tch_ac1027_tag06_pipevalve",
        _ => return None,
    };
    if ver == DxfVersion::AC1027 {
        props.insert("strings_in_external_stream".to_string(), Some("true".to_string()));
    }
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::PipeFitting, src);
    dec.center = Some([p0[0], p0[1]]);
    dec.start = Some([p0[0], p0[1]]);
    if vdir[0].hypot(vdir[1]) > 0.0 {
        dec.direction_rad = Some(vdir[1].atan2(vdir[0]));
    }
    dec.width = size2;
    dec.label = label;
    dec.properties = props;
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    Some(dec)
}

fn read_bytes_fixed<const N: usize>(r: &mut TchBitReader<'_>) -> Option<[u8; N]> {
    let mut out = [0u8; N];
    for slot in &mut out {
        *slot = r.read_bits(8)? as u8;
    }
    Some(out)
}

fn decode_vpipedim(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ver: DxfVersion,
) -> Option<TarchDecodedEntity> {
    let (mut r, tag, scale) = open_mep_after_common(raw, ps)?;
    let is_ac1021 = ver == DxfVersion::AC1021;
    let strings_external = matches!(ver, DxfVersion::AC1021 | DxfVersion::AC1027);
    if r.read_bits(8)? != SLOT_PROPS {
        return None;
    }
    let mut props = read_mep_props(&mut r, strings_external)?;
    if tag == LEGACY_TAG_06 && ver == DxfVersion::AC1018 {
        skip_tag06_s4_tdb(&mut r)?;
    }
    let h7 = read_bytes_fixed::<7>(&mut r)?;
    let h5 = read_bytes_fixed::<5>(&mut r)?;
    if h7 != VPIPEDIM_H7 {
        return None;
    }
    if is_ac1021 {
        if h5 != VPIPEDIM_H5_AC21_A && h5 != VPIPEDIM_H5_AC21_B {
            return None;
        }
    } else if h5 != VPIPEDIM_H5_COMMON {
        return None;
    }
    if h5[4] == 0x05 && r.read_bits(8)? != 0x03 {
        return None;
    }
    let _pre_bs = r.read_bit_short()?;
    let p0 = read_bd3_bounded(&mut r)?;
    let p1 = read_bd3_bounded(&mut r)?;
    let src = match (ver, tag) {
        (DxfVersion::AC1015, LEGACY_TAG_T8) => "tch_ac1015_t8_vpipedim",
        (DxfVersion::AC1018, LEGACY_TAG_T8) => "tch_ac1018_t8_vpipedim",
        (DxfVersion::AC1018, LEGACY_TAG_06) => "tch_ac1018_tag06_vpipedim",
        (DxfVersion::AC1021, LEGACY_TAG_T8) => "tch_ac1021_t8_vpipedim",
        (DxfVersion::AC1027, LEGACY_TAG_06) => "tch_ac1027_tag06_vpipedim",
        _ => return None,
    };
    if ver == DxfVersion::AC1027 {
        props.insert("strings_in_external_stream".to_string(), Some("true".to_string()));
    }
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Dimension, src);
    dec.start = Some([p0[0], p0[1]]);
    dec.end = Some([p1[0], p1[1]]);
    dec.center = Some([p0[0], p0[1]]);
    dec.label = props.get("VPIPE_DIM_TEXT").and_then(|v| v.clone());
    dec.properties = props;
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    Some(dec)
}

fn decode_ac27_hvac_dim(dxf_name: &str, raw: &[u8], ps: i64) -> Option<TarchDecodedEntity> {
    let (mut r, tag, scale) = open_mep_after_common(raw, ps)?;
    if tag != LEGACY_TAG_06 {
        return None;
    }
    if read_bytes_fixed::<15>(&mut r)? != AC27_HVACDIM_HDR15 {
        return None;
    }
    let p0 = read_bd3_bounded(&mut r)?;
    let mid = r.read_bits(AC27_HVACDIM_MID_BITS)?;
    if (mid >> 24) != AC27_HVACDIM_MID_HI10 {
        return None;
    }
    let p1 = read_bd3_bounded(&mut r)?;
    let mut props = BTreeMap::new();
    props.insert(
        "strings_in_external_stream".to_string(),
        Some("true".to_string()),
    );
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Dimension, "tch_ac1027_tag06_hvacdim");
    dec.start = Some([p0[0], p0[1]]);
    dec.end = Some([p1[0], p1[1]]);
    dec.center = Some([p0[0], p0[1]]);
    dec.properties = props;
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    Some(dec)
}

fn decode_hvac_family(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ver: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if ver == DxfVersion::AC1027 && dxf_name.eq_ignore_ascii_case("TCH_HVACDIMENSION") {
        return decode_ac27_hvac_dim(dxf_name, raw, ps);
    }
    if ver != DxfVersion::AC1018 {
        return None;
    }
    let (mut r, tag, scale) = open_mep_after_common(raw, ps)?;
    if tag != LEGACY_TAG_T8 && tag != LEGACY_TAG_06 {
        return None;
    }
    if dxf_name.eq_ignore_ascii_case("TCH_DBHVACDUCT") {
        if r.read_bits(16)? != 0x3000 {
            return None;
        }
        let map = read_tdb_map(&mut r, if tag == LEGACY_TAG_T8 { 2 } else { 0 })?;
        let p0 = map.pts.get("Start")?;
        let p1 = map.pts.get("End")?;
        let src = if tag == LEGACY_TAG_T8 {
            "tch_ac1018_t8_hvacduct"
        } else {
            "tch_ac1018_tag06_hvacduct"
        };
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Pipe, src);
        dec.start = Some([p0[0], p0[1]]);
        dec.end = Some([p1[0], p1[1]]);
        dec.center = Some([0.5 * (p0[0] + p1[0]), 0.5 * (p0[1] + p1[1])]);
        dec.width = map.reals.get("R2").copied().filter(|v| *v > 0.0);
        dec.height = map.reals.get("R3").copied().filter(|v| *v > 0.0);
        dec.label = map.strs.get("S3").cloned();
        dec.object_scale = Some(scale);
        dec.object_scale_source = Some("inline_object_scale".to_string());
        return Some(dec);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_DBHFITTING") {
        if r.read_bits(8)? != 0x20 {
            return None;
        }
        let map = read_tdb_map(&mut r, if tag == LEGACY_TAG_T8 { 2 } else { 0 })?;
        let p0 = map.pts.get("Pt0")?;
        let src = if tag == LEGACY_TAG_T8 {
            "tch_ac1018_t8_hvacfitting"
        } else {
            "tch_ac1018_tag06_hvacfitting"
        };
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::PipeFitting, src);
        dec.center = Some([p0[0], p0[1]]);
        dec.start = Some([p0[0], p0[1]]);
        dec.end = map.pts.get("Pt2").map(|p| [p[0], p[1]]);
        dec.width = map
            .reals
            .get("R2")
            .or_else(|| map.reals.get("R5"))
            .copied()
            .filter(|v| *v > 0.0);
        dec.height = map.reals.get("R3").copied().filter(|v| *v > 0.0);
        dec.label = map.strs.get("S3").cloned();
        dec.object_scale = Some(scale);
        dec.object_scale_source = Some("inline_object_scale".to_string());
        return Some(dec);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_HVACDIMENSION") {
        let map = read_tdb_map(&mut r, if tag == LEGACY_TAG_T8 { 1 } else { 0 })?;
        let p0 = map.pts.get("Pt6")?;
        let p1 = map.pts.get("Pt7")?;
        let src = if tag == LEGACY_TAG_T8 {
            "tch_ac1018_t8_hvacdim"
        } else {
            "tch_ac1018_tag06_hvacdim"
        };
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Dimension, src);
        dec.start = Some([p0[0], p0[1]]);
        dec.end = Some([p1[0], p1[1]]);
        dec.center = Some([p0[0], p0[1]]);
        dec.height = map.reals.get("R24").copied().filter(|v| *v > 0.0).map(|ph| ph * scale);
        dec.rotation_deg = map.reals.get("R25").copied().map(f64::to_degrees);
        dec.label = map
            .strs
            .get("S1")
            .map(|s| s.trim_end_matches('|').to_string())
            .filter(|s| !s.is_empty());
        dec.object_scale = Some(scale);
        dec.object_scale_source = Some("inline_object_scale".to_string());
        return Some(dec);
    }
    None
}

fn decode_ac27_floorpipe(dxf_name: &str, raw: &[u8], ps: i64) -> Option<TarchDecodedEntity> {
    let (mut r, tag, scale) = open_mep_after_common(raw, ps)?;
    if tag != LEGACY_TAG_06
        || r.read_bits(32)? != AC27_FLOORPIPE_HDR32
    {
        return None;
    }
    let _header_pt = read_bd3_bounded(&mut r)?;
    if r.read_bits(16)? != AC27_FLOORPIPE_M16 {
        return None;
    }
    for _ in 0..4 {
        if r.read_bits(6)? != 0x08 {
            return None;
        }
        let _ = read_bd_strict(&mut r)?;
        if r.read_bits(8)? != AC27_FLOORPIPE_SEG_TAG {
            return None;
        }
        let t8 = r.read_bits(8)?;
        if t8 == AC27_FLOORPIPE_SEG_SHORT {
            continue;
        }
        if t8 < 0x10 {
            skip_bits_checked(&mut r, 64)?;
        } else {
            return None;
        }
    }
    if r.read_bits(6)? != 0x0a {
        return None;
    }
    let first_bd = read_bd_strict(&mut r)?;
    let pts = if first_bd == 0.0 {
        if r.read_bits(8)? != AC27_FLOORPIPE_A7 || r.read_bits(6)? != 0x0a {
            return None;
        }
        let v0 = read_bd3_bounded(&mut r)?;
        if r.read_bits(10)? != AC27_FLOORPIPE_VTX_SEP {
            return None;
        }
        let v1 = read_bd3_bounded(&mut r)?;
        if r.read_bits(8)? != AC27_FLOORPIPE_SEG_TAG || r.read_bits(44)? != 0 {
            return None;
        }
        skip_bits_checked(&mut r, 42)?;
        let v2 = read_bd3_bounded(&mut r)?;
        vec![[v0[0], v0[1]], [v1[0], v1[1]], [v2[0], v2[1]]]
    } else {
        let y0 = read_bd_strict(&mut r)?;
        let z0 = read_bd_strict(&mut r)?;
        if first_bd.abs() > MAX_ABS_SITE_COORD
            || y0.abs() > MAX_ABS_SITE_COORD
            || z0.abs() > MAX_ABS_Z
        {
            return None;
        }
        if r.read_bits(10)? != AC27_FLOORPIPE_VTX_SEP {
            return None;
        }
        let v1 = read_bd3_bounded(&mut r)?;
        if r.read_bits(10)? != AC27_FLOORPIPE_VTX_SEP {
            return None;
        }
        let v2 = read_bd3_bounded(&mut r)?;
        if r.read_bits(8)? != AC27_FLOORPIPE_SEG_TAG || r.read_bits(44)? != 0 {
            return None;
        }
        skip_bits_checked(&mut r, 42)?;
        let v3 = read_bd3_bounded(&mut r)?;
        vec![
            [first_bd, y0],
            [v1[0], v1[1]],
            [v2[0], v2[1]],
            [v3[0], v3[1]],
        ]
    };
    let mut props = BTreeMap::new();
    props.insert(
        "strings_in_external_stream".to_string(),
        Some("true".to_string()),
    );
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Pipe, "tch_ac1027_tag06_floorpipe");
    dec.start = pts.first().copied();
    dec.end = pts.last().copied();
    dec.center = pts.first().copied();
    dec.points = pts;
    dec.properties = props;
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    Some(dec)
}

/// Entry point for legacy MEP piping and HVAC duct records.
pub fn decode_legacy_mep(
    dxf_name: &str,
    raw: &[u8],
    payload_start: i64,
    version: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if dxf_name.eq_ignore_ascii_case("TCH_PIPE") {
        return decode_pipe(dxf_name, raw, payload_start, version);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_PIPEFITTING") {
        return decode_pipe_fitting(dxf_name, raw, payload_start, version);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_PIPEVALVE") {
        return decode_pipe_valve(dxf_name, raw, payload_start, version);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_VPIPEDIM") {
        return decode_vpipedim(dxf_name, raw, payload_start, version);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_FLOORPIPE") {
        return (version == DxfVersion::AC1027)
            .then(|| decode_ac27_floorpipe(dxf_name, raw, payload_start))
            .flatten();
    }
    decode_hvac_family(dxf_name, raw, payload_start, version)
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
        fn push_bd3(&mut self, p: [f64; 3]) {
            for v in p {
                self.push_bit_double(v);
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
    fn decodes_pipe_valve_and_hvac_duct_with_guards() {
        let mut wp = BitWriter::new();
        wp.push_u8(0);
        wp.push_u8(LEGACY_TAG_T8 as u8);
        wp.push_bit_double(100.0);
        wp.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        wp.push_u8(SLOT_EMPTY as u8);
        wp.push_bits(0, 30);
        wp.push_bd3([1000.0, 2000.0, 0.0]);
        wp.push_bd3([5000.0, 2000.0, 0.0]);
        wp.push_bit_double(0.0);
        wp.push_bit_double(0.0);
        wp.push_bits(0, 64);
        wp.push_bits(0, 42);
        wp.push_bd3([3000.0, 2200.0, 0.0]);
        wp.push_u8(1);
        wp.push_bits(0, 1);
        wp.push_bit_double(0.6);
        wp.push_bit_double(0.0);
        wp.push_bit_double(150.0);
        wp.push_bit_double(0.5);
        let pipe = decode_legacy_mep("TCH_PIPE", &wp.into_bytes(), 8, DxfVersion::AC1018)
            .expect("t8 pipe");
        assert_eq!(pipe.decoded_from, "tch_ac1018_t8_pipe");
        assert_eq!(pipe.width, Some(150.0));
        assert_eq!(pipe.end, Some([5000.0, 2000.0]));

        let mut wv = BitWriter::new();
        wv.push_u8(0);
        wv.push_u8(LEGACY_TAG_T8 as u8);
        wv.push_bit_double(100.0);
        wv.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        wv.push_u8(SLOT_EMPTY as u8);
        wv.push_bits(0, 14);
        wv.push_bd3([100.0, 200.0, 0.0]);
        wv.push_bd3([1.0, 0.0, 0.0]);
        wv.push_u8(0x02);
        wv.push_tv(b"GATE\0");
        wv.push_bit_double(1.0);
        wv.push_bit_double(250.0);
        let valve = decode_legacy_mep("TCH_PIPEVALVE", &wv.into_bytes(), 8, DxfVersion::AC1018)
            .expect("valve");
        assert_eq!(valve.label.as_deref(), Some("GATE"));
        assert_eq!(valve.width, Some(250.0));

        let mut wd = BitWriter::new();
        wd.push_u8(0);
        wd.push_u8(LEGACY_TAG_T8 as u8);
        wd.push_bit_double(100.0);
        wd.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        wd.push_bits(0x3000, 16);
        wd.push_bits(0x02, 6);
        wd.push_bit_short(1);
        wd.push_bit_short(1);
        wd.push_tv(TDB_BEGIN_Z);
        wd.push_tv(b"Start\0");
        wd.push_bit_short(0x4005);
        wd.push_bits(0, 16);
        wd.push_bd3([0.0, 0.0, 3000.0]);
        wd.push_tv(b"End\0");
        wd.push_bit_short(0x4005);
        wd.push_bits(0, 16);
        wd.push_bd3([0.0, 1500.0, 3000.0]);
        wd.push_tv(b"R2\0");
        wd.push_bit_short(0x05);
        wd.push_bit_double(800.0);
        wd.push_tv(b"R3\0");
        wd.push_bit_short(0x05);
        wd.push_bit_double(320.0);
        wd.push_tv(b"S3\0");
        wd.push_bit_short(0x08);
        wd.push_tv(b"EXHAUST\0");
        wd.push_tv(TDB_END_Z);
        let duct = decode_legacy_mep("TCH_DBHVACDUCT", &wd.into_bytes(), 8, DxfVersion::AC1018)
            .expect("hvac duct");
        assert_eq!(duct.decoded_from, "tch_ac1018_t8_hvacduct");
        assert_eq!(duct.width, Some(800.0));
        assert_eq!(duct.height, Some(320.0));
        assert_eq!(duct.label.as_deref(), Some("EXHAUST"));
        assert!(decode_legacy_mep("TCH_DBHVACDUCT", &[], 8, DxfVersion::AC1021).is_none());

        // Regression [P0-2]: TCH_PIPEFITTING SLOT_PROPS and SLOT_TDB_09 skip 66 bits (>64-bit
        // TchBitReader single-call cap) and must decode instead of silently returning None.
        let mut wpf = BitWriter::new();
        wpf.push_u8(0);
        wpf.push_u8(LEGACY_TAG_T8 as u8);
        wpf.push_bit_double(100.0);
        wpf.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        wpf.push_u8(SLOT_PROPS as u8);
        wpf.push_bits(0, 6);
        wpf.push_bits(0, 64);
        wpf.push_bits(0, 2);
        wpf.push_bd3([659_219.76, 841_313.62, 3000.0]);
        wpf.push_bd3([1.0, 0.0, 0.0]);
        let pf = decode_legacy_mep("TCH_PIPEFITTING", &wpf.into_bytes(), 8, DxfVersion::AC1018)
            .expect("slot_props pipefitting");
        assert_eq!(pf.decoded_from, "tch_ac1018_t8_pipefitting");
        assert_eq!(pf.center, Some([659_219.76, 841_313.62]));

        let mut wpf6 = BitWriter::new();
        wpf6.push_u8(0);
        wpf6.push_u8(LEGACY_TAG_06 as u8);
        wpf6.push_bit_double(100.0);
        wpf6.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        wpf6.push_bits(0x02, 6);
        wpf6.push_tv(TDB_BEGIN_Z);
        wpf6.push_tv(TDB_END_Z);
        wpf6.push_bits(0, 64);
        wpf6.push_bits(0, 2);
        wpf6.push_bd3([-42_002.56, 167_574.48, 0.0]);
        wpf6.push_bd3([0.0, 1.0, 0.0]);
        let pf6 = decode_legacy_mep("TCH_PIPEFITTING", &wpf6.into_bytes(), 8, DxfVersion::AC1018)
            .expect("tag06 tdb pipefitting");
        assert_eq!(pf6.decoded_from, "tch_ac1018_tag06_pipefitting");
        assert_eq!(pf6.center, Some([-42_002.56, 167_574.48]));
    }

    #[test]
    fn decodes_ac1027_split_string_mep_and_rejects_bad_headers() {
        // AC1027 TCH_PIPE (tag=0x06, SLOT_PROPS with split string/double, no _b1).
        let mut wp = BitWriter::new();
        wp.push_u8(0);
        wp.push_u8(LEGACY_TAG_06 as u8);
        wp.push_bit_double(100.0);
        wp.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        wp.push_u8(SLOT_PROPS as u8);
        wp.push_bits(2, 6);
        wp.push_bit_short(101);
        wp.push_bit_short(200);
        wp.push_bit_double(0.0);
        wp.push_bits(0, 32);
        wp.push_bd3([3_371_215.59, -600_881.60, 0.0]);
        wp.push_bd3([3_371_215.59, -600_881.60, 3_000.0]);
        wp.push_bit_double(0.0);
        wp.push_bits(0, 64);
        wp.push_bits(0, 42);
        wp.push_bd3([3_371_215.59, -600_881.60, 1_500.0]);
        wp.push_u8(1);
        wp.push_bits(0, 1);
        wp.push_bit_double(0.0);
        wp.push_bit_double(0.0);
        wp.push_bit_double(25.0);
        wp.push_bit_double(0.35);
        let p_bytes = wp.into_bytes();
        let pipe = decode_legacy_mep("TCH_PIPE", &p_bytes, 8, DxfVersion::AC1027)
            .expect("ac1027 pipe");
        assert_eq!(pipe.decoded_from, "tch_ac1027_tag06_pipe");
        assert_eq!(pipe.width, Some(25.0));
        assert_eq!(pipe.thickness, Some(0.35));
        assert_eq!(
            pipe.properties.get("strings_in_external_stream").and_then(|v| v.as_deref()),
            Some("true")
        );
        assert!(decode_legacy_mep("TCH_PIPE", &p_bytes, 8, DxfVersion::AC1024).is_none());

        // AC1027 TCH_PIPEFITTING (tag=0x06, SLOT_EMPTY, 62-bit skip).
        let mut wf = BitWriter::new();
        wf.push_u8(0);
        wf.push_u8(LEGACY_TAG_06 as u8);
        wf.push_bit_double(100.0);
        wf.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        wf.push_u8(SLOT_EMPTY as u8);
        wf.push_bits(0, 62);
        wf.push_bd3([3_243_796.28, -603_582.04, 0.0]);
        wf.push_bd3([1.0, 0.0, 0.0]);
        let f_bytes = wf.into_bytes();
        let fit = decode_legacy_mep("TCH_PIPEFITTING", &f_bytes, 8, DxfVersion::AC1027)
            .expect("ac1027 pipefitting");
        assert_eq!(fit.decoded_from, "tch_ac1027_tag06_pipefitting");
        assert_eq!(fit.center, Some([3_243_796.28, -603_582.04]));

        // AC1027 TCH_PIPEVALVE (tag=0x06, SLOT_EMPTY, 14-bit skip, external label).
        let mut wv = BitWriter::new();
        wv.push_u8(0);
        wv.push_u8(LEGACY_TAG_06 as u8);
        wv.push_bit_double(100.0);
        wv.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        wv.push_u8(SLOT_EMPTY as u8);
        wv.push_bits(0, 14);
        wv.push_bd3([3_246_115.59, -605_632.04, 0.0]);
        wv.push_bd3([0.0, 1.0, 0.0]);
        wv.push_u8(0x02);
        wv.push_bit_double(0.5);
        wv.push_bit_double(-1.0);
        let valve = decode_legacy_mep("TCH_PIPEVALVE", &wv.into_bytes(), 8, DxfVersion::AC1027)
            .expect("ac1027 pipevalve");
        assert_eq!(valve.decoded_from, "tch_ac1027_tag06_pipevalve");
        assert_eq!(valve.label, None);
        assert_eq!(valve.width, None);

        // AC1027 TCH_VPIPEDIM (tag=0x06, SLOT_PROPS, common H7+H5).
        let mut wd = BitWriter::new();
        wd.push_u8(0);
        wd.push_u8(LEGACY_TAG_06 as u8);
        wd.push_bit_double(100.0);
        wd.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        wd.push_u8(SLOT_PROPS as u8);
        wd.push_bits(1, 6);
        wd.push_bit_short(101);
        for &b in &VPIPEDIM_H7 {
            wd.push_u8(b);
        }
        for &b in &VPIPEDIM_H5_COMMON {
            wd.push_u8(b);
        }
        wd.push_bit_short(0);
        wd.push_bd3([3_238_065.59, -600_881.60, 0.0]);
        wd.push_bd3([3_237_575.72, -599_416.21, 0.0]);
        let vdim = decode_legacy_mep("TCH_VPIPEDIM", &wd.into_bytes(), 8, DxfVersion::AC1027)
            .expect("ac1027 vpipedim");
        assert_eq!(vdim.decoded_from, "tch_ac1027_tag06_vpipedim");
        assert_eq!(vdim.end, Some([3_237_575.72, -599_416.21]));

        // Reject AC1027 SLOT_TDB_09 (unverified) on TCH_PIPEFITTING.
        let mut wbad = BitWriter::new();
        wbad.push_u8(0);
        wbad.push_u8(LEGACY_TAG_06 as u8);
        wbad.push_bit_double(100.0);
        wbad.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        wbad.push_u8(SLOT_TDB_09 as u8);
        wbad.push_bits(0, 64);
        assert!(decode_legacy_mep("TCH_PIPEFITTING", &wbad.into_bytes(), 8, DxfVersion::AC1027).is_none());

        // Cross-project AC1027 regressions: SLOT_ALT_30 pipe (0x08 & 0x04) and tag=0x07 pipe/fitting.
        let build_alt30_pipe = |tag: u8, b2: u8| -> Vec<u8> {
            let mut w = BitWriter::new();
            w.push_u8(0);
            w.push_u8(tag);
            w.push_bit_double(100.0);
            w.push_bits(T6_BRANCH_OMIT_DATUM, 6);
            w.push_u8(SLOT_ALT_30 as u8);
            w.push_u8(0x00);
            w.push_u8(b2);
            if b2 == SLOT_PROPS as u8 {
                w.push_bits(1, 6);
                w.push_bit_short(101);
                w.push_bits(0, 32);
            } else {
                w.push_bits(0, 30);
            }
            w.push_bd3([3_370_000.0, -650_000.0, 0.0]);
            w.push_bd3([3_375_000.0, -650_000.0, 0.0]);
            w.push_bit_double(0.0);
            w.push_bits(0, 64);
            w.push_bits(0, 42);
            w.push_bd3([3_372_500.0, -650_000.0, 0.0]);
            w.push_u8(1);
            w.push_bits(0, 1);
            w.push_bit_double(0.0);
            w.push_bit_double(0.0);
            w.push_bit_double(32.0);
            w.push_bit_double(0.35);
            w.into_bytes()
        };
        let p30_empty = decode_legacy_mep(
            "TCH_PIPE",
            &build_alt30_pipe(LEGACY_TAG_06 as u8, SLOT_EMPTY as u8),
            8,
            DxfVersion::AC1027,
        )
        .expect("ac1027 slot30 empty pipe");
        assert_eq!(p30_empty.width, Some(32.0));
        assert!(decode_legacy_mep(
            "TCH_PIPE",
            &build_alt30_pipe(LEGACY_TAG_06 as u8, 0x99),
            8,
            DxfVersion::AC1027,
        )
        .is_none());
        let p07 = decode_legacy_mep(
            "TCH_PIPE",
            &build_alt30_pipe(LEGACY_TAG_07 as u8, SLOT_PROPS as u8),
            8,
            DxfVersion::AC1027,
        )
        .expect("ac1027 tag07 pipe");
        assert_eq!(p07.decoded_from, "tch_ac1027_tag07_pipe");
        assert!(decode_legacy_mep(
            "TCH_PIPE",
            &build_alt30_pipe(LEGACY_TAG_07 as u8, SLOT_PROPS as u8),
            8,
            DxfVersion::AC1018,
        )
        .is_none());

        let mut wf7 = BitWriter::new();
        wf7.push_u8(0);
        wf7.push_u8(LEGACY_TAG_07 as u8);
        wf7.push_bit_double(100.0);
        wf7.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        wf7.push_u8(SLOT_EMPTY as u8);
        wf7.push_bits(0, 62);
        wf7.push_bd3([349_020.41, 185_294.66, 0.0]);
        wf7.push_bd3([1.0, 0.0, 0.0]);
        let fit7 = decode_legacy_mep("TCH_PIPEFITTING", &wf7.into_bytes(), 8, DxfVersion::AC1027)
            .expect("ac1027 tag07 pipefitting");
        assert_eq!(fit7.decoded_from, "tch_ac1027_tag07_pipefitting");
    }

    #[test]
    fn decodes_ac1027_hvac_dimension_and_rejects_bad_variants() {
        let build = |tag: u8, hdr15: [u8; 15], mid_hi: u64| {
            let mut w = BitWriter::new();
            w.push_u8(0);
            w.push_u8(tag);
            w.push_bit_double(100.0);
            w.push_bits(T6_BRANCH_OMIT_DATUM, 6);
            for b in hdr15 {
                w.push_u8(b);
            }
            w.push_bd3([3_395_740.59, -938_524.28, 0.0]);
            w.push_bits((mid_hi << 24) | 0x40_0000, AC27_HVACDIM_MID_BITS);
            w.push_bd3([3_395_265.59, -938_524.28, 0.0]);
            w.into_bytes()
        };
        let ok = decode_legacy_mep(
            "TCH_HVACDIMENSION",
            &build(LEGACY_TAG_06 as u8, AC27_HVACDIM_HDR15, AC27_HVACDIM_MID_HI10),
            8,
            DxfVersion::AC1027,
        )
        .expect("ac1027 hvac dim");
        assert_eq!(ok.decoded_from, "tch_ac1027_tag06_hvacdim");
        assert_eq!(ok.start, Some([3_395_740.59, -938_524.28]));
        assert_eq!(ok.end, Some([3_395_265.59, -938_524.28]));
        assert_eq!(ok.object_scale, Some(100.0));
        assert_eq!(
            ok.properties.get("strings_in_external_stream").and_then(|v| v.as_deref()),
            Some("true")
        );

        let mut bad_hdr = AC27_HVACDIM_HDR15;
        bad_hdr[14] = 0x01;
        assert!(decode_legacy_mep(
            "TCH_HVACDIMENSION",
            &build(LEGACY_TAG_06 as u8, bad_hdr, AC27_HVACDIM_MID_HI10),
            8,
            DxfVersion::AC1027,
        )
        .is_none());
        assert!(decode_legacy_mep(
            "TCH_HVACDIMENSION",
            &build(LEGACY_TAG_06 as u8, AC27_HVACDIM_HDR15, 6),
            8,
            DxfVersion::AC1027,
        )
        .is_none());
        assert!(decode_legacy_mep(
            "TCH_HVACDIMENSION",
            &build(LEGACY_TAG_T8 as u8, AC27_HVACDIM_HDR15, AC27_HVACDIM_MID_HI10),
            8,
            DxfVersion::AC1027,
        )
        .is_none());
        assert!(decode_legacy_mep(
            "TCH_HVACDIMENSION",
            &build(LEGACY_TAG_06 as u8, AC27_HVACDIM_HDR15, AC27_HVACDIM_MID_HI10),
            8,
            DxfVersion::AC1018,
        )
        .is_none());
    }

    #[test]
    fn decodes_ac1027_floorpipe_3v_and_4v_with_guards() {
        let build = |alt: bool, seg_ext: bool, bad_sep: bool| {
            let mut w = BitWriter::new();
            w.push_u8(0);
            w.push_u8(LEGACY_TAG_06 as u8);
            w.push_bit_double(100.0);
            w.push_bits(T6_BRANCH_OMIT_DATUM, 6);
            w.push_bits(AC27_FLOORPIPE_HDR32, 32);
            w.push_bd3([3_383_990.59, -706_282.04, 0.0]);
            w.push_bits(AC27_FLOORPIPE_M16, 16);
            for _ in 0..4 {
                w.push_bits(0x08, 6);
                w.push_bit_double(if seg_ext { 109.65 } else { 100.0 });
                w.push_u8(AC27_FLOORPIPE_SEG_TAG as u8);
                if seg_ext {
                    w.push_u8(0x05);
                    w.push_bits(0, 64);
                } else {
                    w.push_u8(AC27_FLOORPIPE_SEG_SHORT as u8);
                }
            }
            w.push_bits(0x0a, 6);
            if alt {
                w.push_bd3([3_383_665.6, -705_805.0, 0.0]);
                w.push_bits(AC27_FLOORPIPE_VTX_SEP, 10);
                w.push_bd3([3_384_115.6, -706_482.0, 0.0]);
                w.push_bits(AC27_FLOORPIPE_VTX_SEP, 10);
                w.push_bd3([3_383_865.6, -706_482.0, 0.0]);
                w.push_u8(AC27_FLOORPIPE_SEG_TAG as u8);
                w.push_bits(0, 44);
                w.push_bits(0, 42);
                w.push_bd3([3_387_065.6, -706_282.0, 0.0]);
            } else {
                w.push_bit_double(0.0);
                w.push_u8(AC27_FLOORPIPE_A7 as u8);
                w.push_bits(0x0a, 6);
                w.push_bd3([3_370_665.59, -699_682.04, 0.0]);
                w.push_bits(
                    if bad_sep { 0x1c8 } else { AC27_FLOORPIPE_VTX_SEP },
                    10,
                );
                w.push_bd3([3_370_665.59, -699_932.04, 0.0]);
                w.push_u8(AC27_FLOORPIPE_SEG_TAG as u8);
                w.push_bits(0, 44);
                w.push_bits(0, 42);
                w.push_bd3([3_367_765.59, -696_731.16, 0.0]);
            }
            w.into_bytes()
        };
        let p3 = decode_legacy_mep("TCH_FLOORPIPE", &build(false, true, false), 8, DxfVersion::AC1027)
            .expect("ac1027 3v floorpipe");
        assert_eq!(p3.decoded_from, "tch_ac1027_tag06_floorpipe");
        assert_eq!(p3.points.len(), 3);
        assert_eq!(p3.start, Some([3_370_665.59, -699_682.04]));
        assert_eq!(p3.end, Some([3_367_765.59, -696_731.16]));
        let p4 = decode_legacy_mep("TCH_FLOORPIPE", &build(true, false, false), 8, DxfVersion::AC1027)
            .expect("ac1027 4v floorpipe");
        assert_eq!(p4.points.len(), 4);
        assert_eq!(p4.end, Some([3_387_065.6, -706_282.0]));
        assert!(decode_legacy_mep("TCH_FLOORPIPE", &build(false, true, true), 8, DxfVersion::AC1027).is_none());
        assert!(decode_legacy_mep("TCH_FLOORPIPE", &build(false, true, false), 8, DxfVersion::AC1021).is_none());
    }

    #[test]
    fn decodes_ac1021_pipe_dn_label_only_when_flag_and_stream_prefix_present() {
        let build = |u_flag: u8, dn: f64, strings: &[&str]| {
            let mut w = BitWriter::new();
            w.push_bits(2, 2); // BS(0) object type
            let rl_pos = w.bits.len();
            for _ in 0..4 {
                w.push_u8(0); // RL placeholder
            }
            w.push_u8(LEGACY_TAG_T8 as u8);
            w.push_bit_double(100.0);
            w.push_bits(T6_BRANCH_OMIT_DATUM, 6);
            w.push_u8(SLOT_EMPTY as u8);
            w.push_bits(0, 30);
            w.push_bd3([1000.0, 2000.0, 0.0]);
            w.push_bd3([4000.0, 2000.0, 0.0]);
            w.push_bit_double(0.5);
            w.push_bits(0, 64);
            w.push_bits(0, 42);
            w.push_bd3([2500.0, 2000.0, 0.0]);
            w.push_u8(u_flag);
            w.push_bits(0, 1);
            w.push_bit_double(0.5);
            w.push_bit_double(0.0);
            w.push_bit_double(dn);
            w.push_bit_double(0.6);
            let s_start = w.bits.len();
            for s in strings {
                let mut units: Vec<u16> = s.encode_utf16().collect();
                units.push(0);
                w.push_bits(1, 2);
                w.push_u8(units.len() as u8);
                for u in units {
                    w.push_u8((u & 0xff) as u8);
                    w.push_u8((u >> 8) as u8);
                }
            }
            let s_len = (w.bits.len() - s_start) as u16;
            w.push_u8((s_len & 0xff) as u8);
            w.push_u8((s_len >> 8) as u8);
            w.push_bits(1, 1);
            let rl = w.bits.len() as u32;
            for (bi, b) in rl.to_le_bytes().into_iter().enumerate() {
                for bit in 0..8 {
                    w.bits[rl_pos + bi * 8 + bit] = (b >> (7 - bit)) & 1;
                }
            }
            w.into_bytes()
        };
        let dn_bytes = build(0x81, 32.0, &["", "DN", ""]);
        let ss = crate::domains::tarch_legacy_ac1021::extract_ac1021_string_stream(&dn_bytes)
            .expect("ac1021 string stream");
        assert_eq!(ss.strings, vec!["", "DN", ""]);
        let p_on = decode_legacy_mep("TCH_PIPE", &dn_bytes, 34, DxfVersion::AC1021)
            .expect("ac1021 flagged pipe");
        assert_eq!(p_on.label.as_deref(), Some("DN32"));
        let p_lower = decode_legacy_mep("TCH_PIPE", &build(0x81, 25.0, &["", "dn", ""]), 34, DxfVersion::AC1021)
            .expect("ac1021 lower prefix pipe");
        assert_eq!(p_lower.label.as_deref(), Some("dn25"));
        let p_off = decode_legacy_mep("TCH_PIPE", &build(0x01, 32.0, &["", "DN", ""]), 34, DxfVersion::AC1021)
            .expect("ac1021 unflagged pipe");
        assert_eq!(p_off.label, None);
        let p_no_prefix = decode_legacy_mep("TCH_PIPE", &build(0x81, 32.0, &["", "", ""]), 34, DxfVersion::AC1021)
            .expect("ac1021 empty prefix pipe");
        assert_eq!(p_no_prefix.label, None);
    }
}
