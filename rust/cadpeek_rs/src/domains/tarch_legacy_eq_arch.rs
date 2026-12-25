//! Deterministic legacy decoders for Graduation Packs 11 & 12:
//! - Equipment & electrical: `TCH_EQUIPMENT` (`2,042/2,052`), `TCH_PIPETEXT` `AC1015` (`89/89`),
//!   `TCH_WIREDIM2` (`78/78`).
//! - Remaining architectural classes: `TCH_BLOCK_INSERT` (`1,436/1,436`), `TCH_RECTSTAIR`
//!   (`266/266`), `TCH_RECT` (`216/216`), `TCH_LINESTAIR` (`185/185`, params only),
//!   `TCH_CURTAIN_WALL` (`172/172`, reusing `tarch_legacy` wall ciphers), `TCH_RADIUSDIM`
//!   (`121/121`), `TCH_BALCONY` (`46/46`), `TCH_COMPOSING` (`55/66`).
//!
//! Strictly anchored at `payload_start` (`O(1)`, zero bit-scans, zero heuristics).

use crate::domains::tarch::normalize_tarch_label_text;
use crate::domains::tarch_binary::TchBitReader;
use crate::domains::tarch_legacy::{
    read_t8_wall, read_t8_xor_wall, read_tdb_empty_markers, read_tag06_tdb_wall,
};
use crate::domains::tarch_legacy_mleader::{
    open_after_scale, LEGACY_TAG_06, LEGACY_TAG_08, LEGACY_TAG_T5, LEGACY_TAG_T6, LEGACY_TAG_T8,
    MAX_ABS_SITE_COORD, SLOT_EMPTY, SLOT_PROPS, T6_BRANCH_OMIT_DATUM,
};
use crate::domains::tarch_legacy_symb::{empty_tarch_entity, read_gb18030_optional_tv, read_raw_2d};
use crate::protocol::{TarchDecodedEntity, TarchEntityKind};
use acadrust::types::DxfVersion;
use encoding_rs::GB18030;

const MAX_ABS_Z: f64 = 1.0e6;
const MAX_TV_LEN: i64 = 512;
const MAX_PROP_COUNT: u64 = 64;
const MAX_TDB_ENTRIES: usize = 256;
const TDB_BEGIN_Z: &[u8] = b"TDBXDATAMAP_BLOCK_BEGIN_\0";
const TDB_END_Z: &[u8] = b"TDBXDATAMAP_BLOCK_END_\0";
const WIREDIM2_HDR13: [u8; 13] = [
    0x08, 0x0c, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0c, 0x40, 0x90, 0x70, 0x24,
];
const COMPOSING_T6_HDR: [u8; 19] = [
    0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x31, 0x02, 0x01, 0x01, 0x19, 0x99, 0x9f, 0x28, 0x43,
    0x3a, 0x80, 0x30,
];

fn read_bd_strict(r: &mut TchBitReader<'_>) -> Option<f64> {
    let (v, _) = r.read_bit_double_strict()?;
    v.is_finite().then_some(v)
}

fn read_bd3_bounded(r: &mut TchBitReader<'_>) -> Option<[f64; 3]> {
    let p = [read_bd_strict(r)?, read_bd_strict(r)?, read_bd_strict(r)?];
    if p[0].abs() > MAX_ABS_SITE_COORD || p[1].abs() > MAX_ABS_SITE_COORD || p[2].abs() > MAX_ABS_Z
    {
        return None;
    }
    Some(p)
}

fn read_bl_inline(r: &mut TchBitReader<'_>) -> Option<i32> {
    match r.read_bits(2)? {
        0 => {
            let b = read_bytes_fixed::<4>(r)?;
            Some(i32::from_le_bytes(b))
        }
        1 => Some(r.read_bits(8)? as i32),
        2 => Some(0),
        _ => None,
    }
}

fn read_bytes_fixed<const N: usize>(r: &mut TchBitReader<'_>) -> Option<[u8; N]> {
    let mut out = [0u8; N];
    for slot in &mut out {
        *slot = r.read_bits(8)? as u8;
    }
    Some(out)
}

fn read_dd(r: &mut TchBitReader<'_>, default: f64) -> Option<f64> {
    let v = match r.read_bits(2)? {
        0 => default,
        1 => {
            let mut b = default.to_le_bytes();
            let lo = read_bytes_fixed::<4>(r)?;
            b[..4].copy_from_slice(&lo);
            f64::from_le_bytes(b)
        }
        2 => {
            let mut b = default.to_le_bytes();
            let mid = read_bytes_fixed::<2>(r)?;
            let lo = read_bytes_fixed::<4>(r)?;
            b[4..6].copy_from_slice(&mid);
            b[..4].copy_from_slice(&lo);
            f64::from_le_bytes(b)
        }
        3 => r.read_raw_double()?,
        _ => return None,
    };
    v.is_finite().then_some(v)
}

fn read_tv_raw(r: &mut TchBitReader<'_>) -> Option<Vec<u8>> {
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

fn read_gbk_text(r: &mut TchBitReader<'_>) -> Option<Option<String>> {
    let bytes = read_tv_raw(r)?;
    let trimmed = bytes.strip_suffix(&[0]).unwrap_or(&bytes);
    if trimmed.is_empty()
        || !crate::domains::tarch_legacy_symb::is_valid_gb18030_text_bytes(trimmed)
    {
        return Some(None);
    }
    let s = GB18030.decode_without_bom_handling_and_without_replacement(trimmed)?;
    let norm = normalize_tarch_label_text(&s);
    let clean = norm.trim();
    Some((!clean.is_empty()).then(|| clean.to_string()))
}

fn read_eq_shared_body(
    raw: &[u8],
    st: i64,
) -> Option<(Option<String>, [f64; 3], [f64; 3])> {
    let b0 = TchBitReader::new(raw, st).read_bits(8)?;
    let b1 = TchBitReader::new(raw, st.checked_add(8)?).read_bits(8)?;
    let mut r = TchBitReader::new(raw, st);
    let label = if b0 == 0x01 {
        let _fl6 = r.read_bits(6)?;
        let nm1 = read_gbk_text(&mut r)?;
        let _fl8 = r.read_bits(8)?;
        let nm2 = read_gbk_text(&mut r)?;
        nm1.or(nm2)
    } else if b0 == 0x02 && b1 == 0x03 {
        r.position = st.checked_add(16)?;
        read_gbk_text(&mut r)?
    } else if matches!(b0, 0x04 | 0x08) && matches!(b1, 0x04 | 0x05) {
        r.position = st.checked_add(48)?;
        None
    } else {
        return None;
    };
    let p0 = read_bd3_bounded(&mut r)?;
    let p1 = read_bd3_bounded(&mut r)?;
    Some((label, p0, p1))
}

fn decode_ac1027_equipment(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
) -> Option<TarchDecodedEntity> {
    let (mut r, tag, scale) = open_after_scale(raw, ps)?;
    if tag != LEGACY_TAG_06
        || r.read_bits(6)? != T6_BRANCH_OMIT_DATUM
        || r.read_bits(8)? != SLOT_EMPTY
    {
        return None;
    }
    let [b0, b1, b2] = read_bytes_fixed::<3>(&mut r)?;
    if b0 != 0x04 || b1 != 0x04 {
        return None;
    }
    let skip_bits = match b2 {
        0x00 => 6,
        0x04 | 0x08 => 38,
        _ => return None,
    };
    let _ = r.read_bits(skip_bits)?;
    let p0 = read_bd3_bounded(&mut r)?;
    let p1 = read_bd3_bounded(&mut r)?;
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Equipment, "tch_ac1027_tag06_equipment");
    dec.center = Some([p0[0], p0[1]]);
    dec.start = Some([p0[0], p0[1]]);
    dec.end = Some([p1[0], p1[1]]);
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    dec.properties.insert("p0_z".to_string(), Some(format!("{:.3}", p0[2])));
    dec.properties
        .insert("p1_semantics".to_string(), Some("unverified".to_string()));
    Some(dec)
}

fn ac1027_rectstair_geom_pos(raw: &[u8], ps: i64) -> Option<i64> {
    let (mut r, tag, _scale) = open_after_scale(raw, ps)?;
    if tag != LEGACY_TAG_06
        || r.read_bits(6)? != T6_BRANCH_OMIT_DATUM
        || r.read_bits(8)? != 0x10
    {
        return None;
    }
    let b88 = r.read_bits(8)?;
    if (b88 & 0x0c) == 0x08 {
        let _ = r.read_bits(14)?;
        return Some(r.position);
    }
    if (b88 & 0x0c) == 0x04 {
        skip_rectstair_props(&mut r, true)?;
        let _sent = r.read_bits(16)?;
        return Some(r.position);
    }
    None
}

fn decode_equipment(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ver: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if ver == DxfVersion::AC1027 {
        return decode_ac1027_equipment(dxf_name, raw, ps);
    }
    if ps < 0 {
        return None;
    }
    let tag = TchBitReader::new(raw, ps).read_bits(8)?;
    let b80 = TchBitReader::new(raw, ps.checked_add(80)?).read_bits(8)?;
    let (label, p0, p1, src) = match (ver, tag, b80) {
        (DxfVersion::AC1015, LEGACY_TAG_T8, SLOT_EMPTY) => {
            let (lbl, p0, p1) = read_eq_shared_body(raw, ps.checked_add(104)?)?;
            (lbl, p0, p1, "tch_ac1015_t8_equipment")
        }
        (DxfVersion::AC1018, LEGACY_TAG_T6, 0x10) => {
            let b96 = TchBitReader::new(raw, ps.checked_add(96)?).read_bits(8)?;
            if b96 == 0x08 {
                let mut r = TchBitReader::new(raw, ps.checked_add(104)?);
                let _fl6 = r.read_bits(6)?;
                let lbl = read_gbk_text(&mut r)?;
                (lbl, read_bd3_bounded(&mut r)?, read_bd3_bounded(&mut r)?, "tch_ac1018_t6_equipment")
            } else if b96 == 0x10 {
                let mut r = TchBitReader::new(raw, ps.checked_add(142)?);
                (None, read_bd3_bounded(&mut r)?, read_bd3_bounded(&mut r)?, "tch_ac1018_t6_equipment")
            } else if b96 == 0x04 {
                let mut r = TchBitReader::new(raw, ps.checked_add(96)?);
                if r.read_bits(6)? != 1 {
                    return None;
                }
                let ln1 = r.read_bits(8)? as usize;
                let mut nm1_bytes = Vec::with_capacity(ln1);
                for _ in 0..ln1 {
                    nm1_bytes.push(r.read_bits(8)? as u8);
                }
                let nm1 = GB18030
                    .decode_without_bom_handling_and_without_replacement(
                        nm1_bytes.strip_suffix(&[0]).unwrap_or(&nm1_bytes),
                    )
                    .map(|s| normalize_tarch_label_text(&s).trim().to_string())
                    .filter(|s| !s.is_empty());
                if r.read_bits(8)? != 1 {
                    return None;
                }
                let nm2 = read_gbk_text(&mut r)?;
                (nm1.or(nm2), read_bd3_bounded(&mut r)?, read_bd3_bounded(&mut r)?, "tch_ac1018_t6_equipment")
            } else {
                return None;
            }
        }
        (DxfVersion::AC1018, LEGACY_TAG_T8, SLOT_PROPS) => {
            let mut r = TchBitReader::new(raw, ps.checked_add(88)?);
            if r.read_bits(6)? != 1
                || read_tv_raw(&mut r)? != b"EquipmentType\0"
                || r.read_bit_short()? != 2
            {
                return None;
            }
            let val = r.read_bits(8)?;
            if val > 1 || r.read_bits(18)? != 0b0000_0001_0000_0001_00 {
                return None;
            }
            let (lbl, p0, p1) = read_eq_shared_body(raw, r.position)?;
            (lbl, p0, p1, "tch_ac1018_t8_equipment")
        }
        (DxfVersion::AC1018, LEGACY_TAG_T8, SLOT_EMPTY) => {
            let (lbl, p0, p1) = read_eq_shared_body(raw, ps.checked_add(104)?)?;
            (lbl, p0, p1, "tch_ac1018_t8_equipment")
        }
        (DxfVersion::AC1018, LEGACY_TAG_06, SLOT_PROPS) => {
            let mut r = TchBitReader::new(raw, ps.checked_add(88)?);
            if r.read_bits(6)? != 1
                || read_tv_raw(&mut r)? != b"EquipmentType\0"
                || r.read_bit_short()? != 2
                || r.read_bits(8)? > 1
            {
                return None;
            }
            crate::domains::tarch_legacy_mep::skip_tag06_s4_tdb(&mut r)?;
            if read_bytes_fixed::<3>(&mut r)? != [0x01, 0x01, 0x01] {
                return None;
            }
            r.position = r.position.checked_add(42)?;
            (None, read_bd3_bounded(&mut r)?, read_bd3_bounded(&mut r)?, "tch_ac1018_tag06_equipment")
        }
        (DxfVersion::AC1018, LEGACY_TAG_06, 0x09) => {
            let st = read_tdb_empty_markers(raw, ps.checked_add(80)?)?;
            let mut r = TchBitReader::new(raw, st);
            let b3 = read_bytes_fixed::<3>(&mut r)?;
            if b3 == [0x01, 0x01, 0x00] {
                r.position = st.checked_add(34)?;
                let lbl = read_gbk_text(&mut r)?;
                (lbl, read_bd3_bounded(&mut r)?, read_bd3_bounded(&mut r)?, "tch_ac1018_tag06_equipment")
            } else if b3 == [0x01, 0x01, 0x01] {
                r.position = st.checked_add(66)?;
                (None, read_bd3_bounded(&mut r)?, read_bd3_bounded(&mut r)?, "tch_ac1018_tag06_equipment")
            } else {
                return None;
            }
        }
        (DxfVersion::AC1021, LEGACY_TAG_T8, SLOT_EMPTY)
        | (DxfVersion::AC1021, LEGACY_TAG_06, SLOT_EMPTY) => {
            let u16_hdr = {
                let mut hr = TchBitReader::new(raw, ps.checked_add(104)?);
                ((hr.read_bits(8)? as u16) << 8) | hr.read_bits(8)? as u16
            };
            let off = match u16_hdr {
                0x000c => 118,
                0x0404 | 0x0804 | 0x0408 => 150,
                _ => return None,
            };
            let mut r = TchBitReader::new(raw, ps.checked_add(off)?);
            let src = if tag == LEGACY_TAG_T8 {
                "tch_ac1021_t8_equipment"
            } else {
                "tch_ac1021_tag06_equipment"
            };
            (None, read_bd3_bounded(&mut r)?, read_bd3_bounded(&mut r)?, src)
        }
        (DxfVersion::AC1021, LEGACY_TAG_06, SLOT_PROPS) => {
            let mut hr = TchBitReader::new(raw, ps.checked_add(104)?);
            let b5 = read_bytes_fixed::<5>(&mut hr)?;
            let off = if b5 == [0x00, 0x01, 0x01, 0x00, 0x03] {
                144
            } else if b5 == [0x01, 0x01, 0x01, 0x01, 0x02]
                || b5 == [0x01, 0x01, 0x01, 0x02, 0x02]
            {
                176
            } else {
                return None;
            };
            let mut r = TchBitReader::new(raw, ps.checked_add(off)?);
            (None, read_bd3_bounded(&mut r)?, read_bd3_bounded(&mut r)?, "tch_ac1021_tag06_equipment")
        }
        _ => return None,
    };
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Equipment, src);
    dec.center = Some([p0[0], p0[1]]);
    dec.start = Some([p0[0], p0[1]]);
    dec.end = Some([p1[0], p1[1]]);
    dec.label = label;
    dec.properties.insert("p0_z".to_string(), Some(format!("{:.3}", p0[2])));
    dec.properties
        .insert("p1_semantics".to_string(), Some("unverified".to_string()));
    Some(dec)
}

fn decode_block_insert(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ver: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if !matches!(
        ver,
        DxfVersion::AC1015 | DxfVersion::AC1018 | DxfVersion::AC1021 | DxfVersion::AC1027
    ) || ps < 0
    {
        return None;
    }
    let mut r = TchBitReader::new(raw, ps);
    let ins = read_bd3_bounded(&mut r)?;
    let (sx, sy, sz) = match r.read_bits(2)? {
        3 => (1.0, 1.0, 1.0),
        2 => {
            let x = r.read_raw_double()?;
            (x, x, x)
        }
        1 => {
            let y = read_dd(&mut r, 1.0)?;
            let z = read_dd(&mut r, 1.0)?;
            (1.0, y, z)
        }
        0 => {
            let x = r.read_raw_double()?;
            let y = read_dd(&mut r, x)?;
            let z = read_dd(&mut r, x)?;
            (x, y, z)
        }
        _ => return None,
    };
    if !sx.is_finite() || !sy.is_finite() || !sz.is_finite() {
        return None;
    }
    let rot_rad = read_bd_strict(&mut r)?;
    let _ext = read_bd3_bounded(&mut r)?;
    let _has_attribs = r.read_bits(1)?;
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Other, "tch_legacy_block_insert");
    dec.center = Some([ins[0], ins[1]]);
    dec.start = Some([ins[0], ins[1]]);
    dec.rotation_deg = Some(rot_rad.to_degrees());
    dec.properties
        .insert("scale_xyz".to_string(), Some(format!("{sx:.4},{sy:.4},{sz:.4}")));
    Some(dec)
}

fn skip_rectstair_props(r: &mut TchBitReader<'_>, is_ac1021: bool) -> Option<()> {
    let count = r.read_bits(6)?;
    if count > MAX_PROP_COUNT {
        return None;
    }
    for _ in 0..count {
        if !is_ac1021 {
            let _key = read_tv_raw(r)?;
        }
        match r.read_bit_short()? {
            2 => {
                let _ = r.read_bit_short()?;
            }
            7 => {
                let _ = read_bl_inline(r)?;
            }
            101 => {
                if !is_ac1021 {
                    let _ = read_tv_raw(r)?;
                }
            }
            200 => {
                let _ = read_bd_strict(r)?;
            }
            _ => return None,
        }
    }
    Some(())
}

fn skip_rectstair_tdb(r: &mut TchBitReader<'_>) -> Option<()> {
    for &expected in TDB_BEGIN_Z {
        if r.read_bits(8)? != expected as u64 {
            return None;
        }
    }
    for _ in 0..MAX_TDB_ENTRIES {
        if read_tv_raw(r)? == TDB_END_Z {
            return Some(());
        }
        match r.read_bit_short()? {
            2 => {
                let _ = r.read_bit_short()?;
            }
            7 => {
                let _ = read_bl_inline(r)?;
            }
            101 => {
                let _ = read_tv_raw(r)?;
            }
            200 => {
                let _ = read_bd_strict(r)?;
            }
            _ => return None,
        }
    }
    None
}

fn decode_rectstair(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ver: DxfVersion,
) -> Option<TarchDecodedEntity> {
    let geom_pos = if ver == DxfVersion::AC1027 {
        ac1027_rectstair_geom_pos(raw, ps)?
    } else {
        if !matches!(ver, DxfVersion::AC1015 | DxfVersion::AC1018 | DxfVersion::AC1021) || ps < 0 {
            return None;
        }
        let tag = TchBitReader::new(raw, ps).read_bits(8)?;
        let is_ac1021 = ver == DxfVersion::AC1021;
        match (ver, tag) {
            (DxfVersion::AC1015, LEGACY_TAG_T8) => ps.checked_add(110)?,
            (DxfVersion::AC1018, LEGACY_TAG_T5) => ps.checked_add(90)?,
            (DxfVersion::AC1018, LEGACY_TAG_T6) => ps.checked_add(92)?,
            (_, LEGACY_TAG_T8) | (DxfVersion::AC1018, LEGACY_TAG_06) => {
                let mut r = TchBitReader::new(raw, ps.checked_add(80)?);
                let _b80 = r.read_bits(8)?;
                let b88 = r.read_bits(8)?;
                if tag == LEGACY_TAG_06 && b88 == 0x19 {
                    if r.read_bits(8)? != TDB_BEGIN_Z.len() as u64 {
                        return None;
                    }
                    skip_rectstair_tdb(&mut r)?;
                    let _sent = r.read_bits(16)?;
                    r.position
                } else if (b88 & 0x0c) == 0x08 {
                    ps.checked_add(110)?
                } else if (b88 & 0x0c) == 0x04 {
                    skip_rectstair_props(&mut r, is_ac1021)?;
                    if tag == LEGACY_TAG_06 {
                        let _pad10 = r.read_bits(10)?;
                        skip_rectstair_tdb(&mut r)?;
                    }
                    let _sent = r.read_bits(16)?;
                    r.position
                } else {
                    return None;
                }
            }
            _ => return None,
        }
    };
    let mut r = TchBitReader::new(raw, geom_pos);
    let origin = read_bd3_bounded(&mut r)?;
    let rot_rad = read_bd_strict(&mut r)?;
    let riser_h = read_bd_strict(&mut r)?;
    let tread_w = read_bd_strict(&mut r)?;
    let flight_w = read_bd_strict(&mut r)?;
    let landing_w = read_bd_strict(&mut r)?;
    let src = if ver == DxfVersion::AC1027 {
        "tch_ac1027_tag06_rectstair"
    } else {
        "tch_legacy_rectstair"
    };
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Other, src);
    dec.center = Some([origin[0], origin[1]]);
    dec.start = Some([origin[0], origin[1]]);
    dec.rotation_deg = Some(rot_rad.to_degrees());
    dec.width = (flight_w > 0.0).then_some(flight_w);
    dec.properties.insert("riser_h".to_string(), Some(format!("{riser_h:.2}")));
    dec.properties.insert("tread_w".to_string(), Some(format!("{tread_w:.2}")));
    dec.properties.insert("landing_w".to_string(), Some(format!("{landing_w:.2}")));
    Some(dec)
}

fn decode_curtain_wall(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ver: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if !matches!(ver, DxfVersion::AC1018 | DxfVersion::AC1021 | DxfVersion::AC1027) || ps < 0 {
        return None;
    }
    let wall = read_t8_wall(raw, ps)
        .or_else(|| read_t8_xor_wall(raw, ps))
        .or_else(|| (ver == DxfVersion::AC1018).then(|| read_tag06_tdb_wall(raw, ps)).flatten())?;
    crate::domains::tarch_legacy::wall_to_decoded(dxf_name, wall, "tch_legacy_curtain_wall")
}

fn decode_linestair(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ver: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if !matches!(ver, DxfVersion::AC1015 | DxfVersion::AC1018 | DxfVersion::AC1021) {
        return None;
    }
    let (mut r, tag, scale) = open_after_scale(raw, ps)?;
    if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM {
        return None;
    }
    let is_t6 = if ver == DxfVersion::AC1018 && tag == LEGACY_TAG_T6 {
        if r.read_bits(8)? != 0x34 {
            return None;
        }
        let _fl6 = r.read_bits(6)?;
        true
    } else if tag == LEGACY_TAG_T8 {
        if r.read_bits(24)? != 0x10_080d {
            return None;
        }
        let _b104 = r.read_bits(8)?;
        false
    } else {
        return None;
    };
    let d0 = read_bd_strict(&mut r)?;
    let steps = r.read_bits(8)?;
    let _d1 = read_bd_strict(&mut r)?;
    let _d2 = read_bd_strict(&mut r)?;
    if is_t6 {
        let _fl10 = r.read_bits(10)?;
    } else {
        let _bs_fl = r.read_bit_short()?;
    }
    let rail_w = read_bd_strict(&mut r)?;
    let _h1 = read_bd_strict(&mut r)?;
    let _h2 = read_bd_strict(&mut r)?;
    let pre48 = r.read_bits(48)?;
    let h16 = r.read_bits(16)?;
    let _b8 = r.read_bits(8)?;
    let _b2 = r.read_bits(2)?;
    let header_ok = if is_t6 {
        pre48 == 0x0100_0000_0000 && matches!(h16, 0x101c | 0x201a)
    } else {
        pre48 == 0x0200_0000_0000 && matches!(h16, 0x101c | 0x201c | 0x381c)
    };
    if !header_ok {
        return None;
    }
    let flight_w = read_bd_strict(&mut r)?;
    let origin = read_bd3_bounded(&mut r)?;
    let rot_rad = read_bd_strict(&mut r)?;
    if !rot_rad.is_finite() || rot_rad.abs() > std::f64::consts::TAU + 0.05 {
        return None;
    }
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Other, "tch_legacy_linestair");
    dec.center = Some([origin[0], origin[1]]);
    dec.start = Some([origin[0], origin[1]]);
    dec.width = (flight_w > 0.0).then_some(flight_w);
    dec.rotation_deg = Some(rot_rad.to_degrees());
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    dec.properties.insert("steps".to_string(), Some(steps.to_string()));
    dec.properties
        .insert("step_param_d0".to_string(), Some(format!("{d0:.2}")));
    if rail_w > 0.0 {
        dec.properties
            .insert("rail_width".to_string(), Some(format!("{rail_w:.2}")));
    }
    dec.properties
        .insert("origin_decoded".to_string(), Some("true".to_string()));
    Some(dec)
}

fn decode_rect_or_linestair(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ver: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if dxf_name.eq_ignore_ascii_case("TCH_RECT") {
        let (mut gr, scale, src) = if ver == DxfVersion::AC1027 {
            let (mut r, tag, scale) = open_after_scale(raw, ps)?;
            if tag != LEGACY_TAG_06
                || r.read_bits(6)? != T6_BRANCH_OMIT_DATUM
                || r.read_bits(24)? != 0x10_080a
            {
                return None;
            }
            (r, Some(scale), "tch_ac1027_tag06_rect")
        } else {
            let mut r = TchBitReader::new(raw, ps);
            if r.read_bits(8)? != LEGACY_TAG_T8 {
                return None;
            }
            let scale = read_bd_strict(&mut r)?;
            if TchBitReader::new(raw, ps.checked_add(80)?).read_bits(24)? != 0x10_080a {
                return None;
            }
            (TchBitReader::new(raw, ps.checked_add(104)?), Some(scale), "tch_legacy_rect")
        };
        let origin = read_bd3_bounded(&mut gr)?;
        let rot = read_bd_strict(&mut gr)?;
        let w = read_bd_strict(&mut gr)?;
        let h = read_bd_strict(&mut gr)?;
        let post = gr.read_bits(8)?;
        if (ver == DxfVersion::AC1018 && post != 0xa9)
            || (ver == DxfVersion::AC1021 && post != 0xa8)
            || (ver == DxfVersion::AC1027 && !matches!(post, 0xa8 | 0xa9))
            || ver == DxfVersion::AC1015
        {
            return None;
        }
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Other, src);
        dec.center = Some([origin[0], origin[1]]);
        dec.start = Some([origin[0], origin[1]]);
        dec.width = (w > 0.0).then_some(w);
        dec.height = (h > 0.0).then_some(h);
        dec.rotation_deg = Some(rot.to_degrees());
        dec.object_scale = scale.filter(|s| s.is_finite() && *s > 0.0);
        if dec.object_scale.is_some() {
            dec.object_scale_source = Some("inline_object_scale".to_string());
        }
        return Some(dec);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_LINESTAIR") {
        return decode_linestair(dxf_name, raw, ps, ver);
    }
    None
}

fn decode_radiusdim_or_balcony(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ver: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if dxf_name.eq_ignore_ascii_case("TCH_RADIUSDIM") {
        let tag = TchBitReader::new(raw, ps).read_bits(8)?;
        let mut r = match (ver, tag) {
            (DxfVersion::AC1018, LEGACY_TAG_T6) => TchBitReader::new(raw, ps.checked_add(152)?),
            (DxfVersion::AC1018 | DxfVersion::AC1021, LEGACY_TAG_T8) => {
                let b88 = TchBitReader::new(raw, ps.checked_add(88)?).read_bits(8)?;
                let off = match b88 {
                    0x05 => 170,
                    0x06 => 162,
                    _ => return None,
                };
                TchBitReader::new(raw, ps.checked_add(off)?)
            }
            (DxfVersion::AC1018, LEGACY_TAG_06 | LEGACY_TAG_08) => {
                let after = read_tdb_empty_markers(raw, ps.checked_add(80)?)?;
                let mut hr = TchBitReader::new(raw, after);
                if tag == LEGACY_TAG_08 {
                    let _guid = read_gb18030_optional_tv(&mut hr)?;
                }
                let _fl = hr.read_bits(8)?;
                let d0_pos = hr.position;
                let code = TchBitReader::new(raw, d0_pos).read_bits(2)?;
                let _d0 = read_bd_strict(&mut hr)?;
                if tag == LEGACY_TAG_06 && code == 1 && hr.read_bits(8)? != 0x04 {
                    return None;
                }
                let _d1 = read_bd_strict(&mut hr)?;
                hr
            }
            _ => return None,
        };
        let center = read_bd3_bounded(&mut r)?;
        let pt_on_arc = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Dimension, "tch_legacy_radiusdim");
        dec.center = Some([center[0], center[1]]);
        dec.start = Some([center[0], center[1]]);
        dec.end = Some(pt_on_arc);
        dec.width = Some((pt_on_arc[0] - center[0]).hypot(pt_on_arc[1] - center[1]));
        return Some(dec);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_BALCONY") && ver == DxfVersion::AC1021 {
        let mut hr = TchBitReader::new(raw, ps.checked_add(80)?);
        if read_bytes_fixed::<5>(&mut hr)? != [0x30, 0x00, 0x08, 0x08, 0x11] {
            return None;
        }
        let _b120 = hr.read_bits(8)?;
        let _d0 = read_bd_strict(&mut hr)?;
        if hr.read_bits(8)? != 0x01 || hr.read_bit_short()? != 4 {
            return None;
        }
        let mut pts = Vec::with_capacity(4);
        pts.push(read_raw_2d(&mut hr, MAX_ABS_SITE_COORD)?);
        for _ in 1..4 {
            if hr.read_bits(2)? != 0b10 {
                return None;
            }
            pts.push(read_raw_2d(&mut hr, MAX_ABS_SITE_COORD)?);
        }
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Other, "tch_ac1021_balcony");
        dec.center = Some(pts[0]);
        dec.start = Some(pts[0]);
        dec.points = pts;
        return Some(dec);
    }
    None
}

fn decode_composing_pipetext_wiredim(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ver: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if dxf_name.eq_ignore_ascii_case("TCH_COMPOSING") {
        let tag = TchBitReader::new(raw, ps).read_bits(8)?;
        let b80 = TchBitReader::new(raw, ps.checked_add(80)?).read_bits(8)?;
        if ver == DxfVersion::AC1021 && tag == LEGACY_TAG_T8 && b80 == SLOT_PROPS {
            let mut r = TchBitReader::new(raw, ps.checked_add(88)?);
            if r.read_bits(6)? != 1 || r.read_bit_short()? != 200 {
                return None;
            }
            let _ = read_bd_strict(&mut r)?;
            let mut pr = TchBitReader::new(raw, ps.checked_add(338)?);
            let p1 = read_raw_2d(&mut pr, MAX_ABS_SITE_COORD)?;
            let p2 = read_raw_2d(&mut pr, MAX_ABS_SITE_COORD)?;
            let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Other, "tch_legacy_composing");
            dec.start = Some(p1);
            dec.end = Some(p2);
            dec.center = Some([0.5 * (p1[0] + p2[0]), 0.5 * (p1[1] + p2[1])]);
            return Some(dec);
        }
        if ver == DxfVersion::AC1018 && tag == LEGACY_TAG_08 {
            let mut r = TchBitReader::new(raw, ps.checked_add(80)?);
            let mut b = r.read_bits(8)?;
            if matches!(b, 0x40 | 0x22) {
                r.position = r.position.checked_add(56)?;
                b = r.read_bits(8)?;
            }
            if b != 0x04 || r.read_bits(6)? != 3 {
                return None;
            }
            let _k0 = read_tv_raw(&mut r)?;
            if r.read_bit_short()? != 200 {
                return None;
            }
            let _v0 = read_bd_strict(&mut r)?;
            let _k1 = read_tv_raw(&mut r)?;
            if r.read_bit_short()? != 100 {
                return None;
            }
            let hdr22 = r.read_bits(22)?;
            if !matches!(hdr22, 0x1019ca | 0x1029ca | 0x1039ca) {
                return None;
            }
            let p1 = read_bd3_bounded(&mut r)?;
            let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Other, "tch_legacy_composing");
            dec.center = Some([p1[0], p1[1]]);
            dec.start = Some([p1[0], p1[1]]);
            return Some(dec);
        }
        let off = match (ver, tag, b80) {
            (DxfVersion::AC1018, LEGACY_TAG_T6, 0x20) => {
                let mut hr = TchBitReader::new(raw, ps.checked_add(80)?);
                if read_bytes_fixed::<19>(&mut hr)? != COMPOSING_T6_HDR {
                    return None;
                }
                234
            }
            (DxfVersion::AC1018 | DxfVersion::AC1021, LEGACY_TAG_T8, SLOT_EMPTY) => 254,
            _ => return None,
        };
        let mut r = TchBitReader::new(raw, ps.checked_add(off)?);
        let p1 = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
        let p2 = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Other, "tch_legacy_composing");
        dec.start = Some(p1);
        dec.end = Some(p2);
        dec.center = Some([0.5 * (p1[0] + p2[0]), 0.5 * (p1[1] + p2[1])]);
        return Some(dec);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_PIPETEXT") && ver == DxfVersion::AC1015 {
        let (mut r, tag, scale) = crate::domains::tarch_legacy_mleader::open_after_scale(raw, ps)?;
        if tag != LEGACY_TAG_T8
            || r.read_bits(6)? != 0x20
            || r.read_bits(16)? != 0x0804
            || r.read_bits(6)? != 0
        {
            return None;
        }
        let pos = read_bd3_bounded(&mut r)?;
        let _dir = read_bd3_bounded(&mut r)?;
        if r.read_bits(8)? != 0x01 {
            return None;
        }
        let ph = read_bd_strict(&mut r)?;
        if r.read_bits(10)? != 0b10_0000_0001 {
            return None;
        }
        let label = read_gbk_text(&mut r)?;
        let mh = ph * scale;
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Text, "tch_ac1015_t8_pipetext");
        dec.center = Some([pos[0], pos[1]]);
        dec.start = Some([pos[0], pos[1]]);
        dec.height = (mh.is_finite() && mh > 0.0).then_some(mh);
        dec.label = label;
        dec.object_scale = Some(scale);
        dec.object_scale_source = Some("inline_object_scale".to_string());
        return Some(dec);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_WIREDIM2") && ver == DxfVersion::AC1021 {
        let mut hr = TchBitReader::new(raw, ps.checked_add(80)?);
        if read_bytes_fixed::<13>(&mut hr)? != WIREDIM2_HDR13 || hr.read_bits(6)? != 1 {
            return None;
        }
        let p1 = read_bd3_bounded(&mut hr)?;
        let p2 = read_bd3_bounded(&mut hr)?;
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Dimension, "tch_ac1021_wiredim2");
        dec.start = Some([p1[0], p1[1]]);
        dec.end = Some([p2[0], p2[1]]);
        dec.center = Some([p1[0], p1[1]]);
        return Some(dec);
    }
    None
}

fn decode_misc_arch(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ver: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if ps < 0 || !matches!(ver, DxfVersion::AC1015 | DxfVersion::AC1018 | DxfVersion::AC1021) {
        return None;
    }
    decode_rect_or_linestair(dxf_name, raw, ps, ver)
        .or_else(|| decode_radiusdim_or_balcony(dxf_name, raw, ps, ver))
        .or_else(|| decode_composing_pipetext_wiredim(dxf_name, raw, ps, ver))
}

/// Entry point for legacy equipment, electrical, and remaining architectural classes.
pub fn decode_legacy_eq_or_arch(
    dxf_name: &str,
    raw: &[u8],
    payload_start: i64,
    version: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if dxf_name.eq_ignore_ascii_case("TCH_EQUIPMENT") {
        return decode_equipment(dxf_name, raw, payload_start, version);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_BLOCK_INSERT") {
        return decode_block_insert(dxf_name, raw, payload_start, version);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_RECTSTAIR") {
        return decode_rectstair(dxf_name, raw, payload_start, version);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_CURTAIN_WALL") {
        return decode_curtain_wall(dxf_name, raw, payload_start, version);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_RECT")
        && payload_start >= 0
        && matches!(
            version,
            DxfVersion::AC1018 | DxfVersion::AC1021 | DxfVersion::AC1027
        )
    {
        return decode_rect_or_linestair(dxf_name, raw, payload_start, version);
    }
    decode_misc_arch(dxf_name, raw, payload_start, version)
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
    fn decodes_block_insert_equipment_and_balcony_with_guards() {
        let ps = 8i64;
        let mut wb = BitWriter::new();
        wb.push_zeros(ps as usize);
        wb.push_bd3([500.0, 600.0, 0.0]);
        wb.push_bits(3, 2);
        wb.push_bit_double(std::f64::consts::FRAC_PI_2);
        wb.push_bd3([0.0, 0.0, 1.0]);
        wb.push_bits(0, 1);
        let blk = decode_legacy_eq_or_arch("TCH_BLOCK_INSERT", &wb.into_bytes(), ps, DxfVersion::AC1018)
            .expect("block insert");
        assert_eq!(blk.decoded_from, "tch_legacy_block_insert");
        assert_eq!(blk.center, Some([500.0, 600.0]));

        let mut we = BitWriter::new();
        we.push_zeros(ps as usize);
        we.push_u8(LEGACY_TAG_T8 as u8);
        we.push_bit_double(100.0);
        we.push_zeros((ps + 80 - we.bits.len() as i64) as usize);
        we.push_u8(SLOT_EMPTY as u8);
        we.push_zeros((ps + 104 - we.bits.len() as i64) as usize);
        we.push_u8(0x02);
        we.push_u8(0x03);
        we.push_tv(b"UNIT\0");
        we.push_bd3([1000.0, 2000.0, 0.0]);
        we.push_bd3([1000.0, 2000.0, 0.0]);
        let eq = decode_legacy_eq_or_arch("TCH_EQUIPMENT", &we.into_bytes(), ps, DxfVersion::AC1018)
            .expect("equipment");
        assert_eq!(eq.decoded_from, "tch_ac1018_t8_equipment");
        assert_eq!(eq.label.as_deref(), Some("UNIT"));

        let mut wal = BitWriter::new();
        wal.push_zeros(ps as usize);
        wal.push_u8(LEGACY_TAG_T8 as u8);
        wal.push_zeros((ps + 80 - wal.bits.len() as i64) as usize);
        for b in [0x30u8, 0x00, 0x08, 0x08, 0x11, 0x01] {
            wal.push_u8(b);
        }
        wal.push_bit_double(-100.0);
        wal.push_u8(0x01);
        wal.push_bit_short(4);
        wal.push_raw_double(0.0);
        wal.push_raw_double(0.0);
        for [x, y] in [[100.0, 0.0], [100.0, 200.0], [0.0, 200.0]] {
            wal.push_bits(0b10, 2);
            wal.push_raw_double(x);
            wal.push_raw_double(y);
        }
        let bal = decode_legacy_eq_or_arch("TCH_BALCONY", &wal.into_bytes(), ps, DxfVersion::AC1021)
            .expect("balcony");
        assert_eq!(bal.decoded_from, "tch_ac1021_balcony");
        assert_eq!(bal.points.len(), 4);
        assert!(decode_legacy_eq_or_arch("TCH_BALCONY", &[], ps, DxfVersion::AC1018).is_none());

        // Regression [P1-4]: AC1015 TCH_PIPETEXT reads 10-bit trailer + GB18030 label and scales height.
        let mut wpt = BitWriter::new();
        wpt.push_zeros(ps as usize);
        wpt.push_u8(LEGACY_TAG_T8 as u8);
        wpt.push_bit_double(100.0);
        wpt.push_bits(0x20, 6);
        wpt.push_bits(0x0804, 16);
        wpt.push_bits(0, 6);
        wpt.push_bd3([10.0, 20.0, 0.0]);
        wpt.push_bd3([1.0, 0.0, 0.0]);
        wpt.push_u8(0x01);
        wpt.push_bit_double(3.5);
        wpt.push_bits(0b10_0000_0001, 10);
        wpt.push_tv(b"J\0");
        let pt = decode_legacy_eq_or_arch("TCH_PIPETEXT", &wpt.into_bytes(), ps, DxfVersion::AC1015)
            .expect("ac1015 pipetext");
        assert_eq!(pt.label.as_deref(), Some("J"));
        assert_eq!(pt.height, Some(350.0));
        assert_eq!(pt.object_scale, Some(100.0));
    }

    #[test]
    fn decodes_ac1027_equipment_and_rectstair_with_guards() {
        let ps = 8i64;
        // AC1027 TCH_EQUIPMENT b2=0x00 (6-bit skip) and b2=0x04 (38-bit skip).
        let build_eq27 = |b2: u8, skip: usize, p0: [f64; 3], p1: [f64; 3]| -> Vec<u8> {
            let mut w = BitWriter::new();
            w.push_zeros(ps as usize);
            w.push_u8(LEGACY_TAG_06 as u8);
            w.push_bit_double(100.0);
            w.push_bits(T6_BRANCH_OMIT_DATUM, 6);
            w.push_u8(SLOT_EMPTY as u8);
            w.push_u8(0x04);
            w.push_u8(0x04);
            w.push_u8(b2);
            w.push_zeros(skip);
            w.push_bd3(p0);
            w.push_bd3(p1);
            w.into_bytes()
        };
        let eq0 = decode_legacy_eq_or_arch(
            "TCH_EQUIPMENT",
            &build_eq27(0x00, 6, [3_378_030.74, -603_591.57, 0.0], [3_378_030.74, -603_591.57, 0.0]),
            ps,
            DxfVersion::AC1027,
        )
        .expect("ac1027 eq b2=0x00");
        assert_eq!(eq0.decoded_from, "tch_ac1027_tag06_equipment");
        assert_eq!(eq0.center, Some([3_378_030.74, -603_591.57]));
        let eq4 = decode_legacy_eq_or_arch(
            "TCH_EQUIPMENT",
            &build_eq27(0x04, 38, [3_371_515.59, -601_281.60, 0.0], [-1.0, 0.0, 0.0]),
            ps,
            DxfVersion::AC1027,
        )
        .expect("ac1027 eq b2=0x04");
        assert_eq!(eq4.end, Some([-1.0, 0.0]));
        assert!(decode_legacy_eq_or_arch(
            "TCH_EQUIPMENT",
            &build_eq27(0xff, 38, [0.0, 0.0, 0.0], [1.0, 0.0, 0.0]),
            ps,
            DxfVersion::AC1027,
        )
        .is_none());

        // AC1027 TCH_RECTSTAIR: generic SLOT_PROPS (vt=7/101, no hardcoded 9-byte hdr) & SLOT_EMPTY.
        let mut wrs_p = BitWriter::new();
        wrs_p.push_zeros(ps as usize);
        wrs_p.push_u8(LEGACY_TAG_06 as u8);
        wrs_p.push_bit_double(100.0);
        wrs_p.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        wrs_p.push_u8(0x10);
        wrs_p.push_u8(0x04);
        wrs_p.push_bits(2, 6);
        wrs_p.push_bit_short(7);
        wrs_p.push_bits(0, 2);
        wrs_p.push_bits(0x4000_30c0, 32);
        wrs_p.push_bit_short(101);
        wrs_p.push_bits(0, 16);
        wrs_p.push_bd3([3_451_965.59, -843_232.04, 0.0]);
        wrs_p.push_bit_double(std::f64::consts::PI);
        wrs_p.push_bit_double(161.11);
        wrs_p.push_bit_double(260.0);
        wrs_p.push_bit_double(1_200.0);
        wrs_p.push_bit_double(1_270.0);
        let rs = decode_legacy_eq_or_arch("TCH_RECTSTAIR", &wrs_p.into_bytes(), ps, DxfVersion::AC1027)
            .expect("ac1027 rectstair props");
        assert_eq!(rs.decoded_from, "tch_ac1027_tag06_rectstair");
        assert_eq!(rs.width, Some(1_200.0));
        assert_eq!(rs.properties.get("riser_h").and_then(|v| v.as_deref()), Some("161.11"));

        let mut wrs_e = BitWriter::new();
        wrs_e.push_zeros(ps as usize);
        wrs_e.push_u8(LEGACY_TAG_06 as u8);
        wrs_e.push_bit_double(100.0);
        wrs_e.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        wrs_e.push_u8(0x10);
        wrs_e.push_u8(0x08);
        wrs_e.push_bits(0, 14);
        wrs_e.push_bd3([3_377_665.6, -651_232.0, 0.0]);
        wrs_e.push_bit_double(0.0);
        wrs_e.push_bit_double(160.0);
        wrs_e.push_bit_double(260.0);
        wrs_e.push_bit_double(1_050.0);
        wrs_e.push_bit_double(1_100.0);
        let rs_e = decode_legacy_eq_or_arch("TCH_RECTSTAIR", &wrs_e.into_bytes(), ps, DxfVersion::AC1027)
            .expect("ac1027 rectstair empty");
        assert_eq!(rs_e.width, Some(1_050.0));

        let mut wrs_bad = BitWriter::new();
        wrs_bad.push_zeros(ps as usize);
        wrs_bad.push_u8(LEGACY_TAG_06 as u8);
        wrs_bad.push_bit_double(100.0);
        wrs_bad.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        wrs_bad.push_u8(0x10);
        wrs_bad.push_u8(0x00);
        wrs_bad.push_bits(0, 16);
        assert!(decode_legacy_eq_or_arch("TCH_RECTSTAIR", &wrs_bad.into_bytes(), ps, DxfVersion::AC1027).is_none());
    }

    #[test]
    fn decodes_linestair_origin_and_flight_width_with_guards() {
        let ps = 8i64;
        // AC1018 tag=0x03 (T6) with pre48=0x0100_0000_0000, h16=0x101c.
        let mut w6 = BitWriter::new();
        w6.push_zeros(ps as usize);
        w6.push_u8(LEGACY_TAG_T6 as u8);
        w6.push_bit_double(50.0);
        w6.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        w6.push_u8(0x34);
        w6.push_bits(0, 6);
        w6.push_bit_double(350.0);
        w6.push_u8(17);
        w6.push_bit_double(0.4);
        w6.push_bit_double(0.6);
        w6.push_bits(0, 10);
        w6.push_bit_double(200.0);
        w6.push_bit_double(120.0);
        w6.push_bit_double(120.0);
        w6.push_bits(0x0100_0000_0000, 48);
        w6.push_bits(0x101c, 16);
        w6.push_u8(0x10);
        w6.push_bits(0, 2);
        w6.push_bit_double(1_290.0);
        w6.push_bd3([10_700.0, 9_070.0, 0.0]);
        w6.push_bit_double(0.0);
        let ls6 = decode_legacy_eq_or_arch("TCH_LINESTAIR", &w6.into_bytes(), ps, DxfVersion::AC1018)
            .expect("t6 linestair");
        assert_eq!(ls6.center, Some([10_700.0, 9_070.0]));
        assert_eq!(ls6.width, Some(1_290.0));
        assert_eq!(ls6.properties.get("rail_width").and_then(|v| v.as_deref()), Some("200.00"));
        assert_eq!(ls6.properties.get("origin_decoded").and_then(|v| v.as_deref()), Some("true"));

        // AC1015 tag=0x05 (T8) without bogus 6-bit f6 skip; pre48=0x0200_0000_0000, h16=0x381c.
        let build_t8 = |h16: u64| -> Vec<u8> {
            let mut w = BitWriter::new();
            w.push_zeros(ps as usize);
            w.push_u8(LEGACY_TAG_T8 as u8);
            w.push_bit_double(100.0);
            w.push_bits(T6_BRANCH_OMIT_DATUM, 6);
            w.push_bits(0x10_080d, 24);
            w.push_u8(0);
            w.push_bit_double(253.85);
            w.push_u8(17);
            w.push_bit_double(0.4);
            w.push_bit_double(0.6);
            w.push_bit_short(5);
            w.push_bit_double(200.0);
            w.push_bit_double(120.0);
            w.push_bit_double(120.0);
            w.push_bits(0x0200_0000_0000, 48);
            w.push_bits(h16, 16);
            w.push_u8(0x10);
            w.push_bits(0, 2);
            w.push_bit_double(1_400.0);
            w.push_bd3([664_533.6, 182_473.2, 0.0]);
            w.push_bit_double(std::f64::consts::FRAC_PI_2);
            w.into_bytes()
        };
        let ls8 = decode_legacy_eq_or_arch("TCH_LINESTAIR", &build_t8(0x381c), ps, DxfVersion::AC1021)
            .expect("t8 linestair");
        assert_eq!(ls8.center, Some([664_533.6, 182_473.2]));
        assert_eq!(ls8.width, Some(1_400.0));
        assert!(ls8.rotation_deg.is_some_and(|d| (d - 90.0).abs() < 1e-6));
        assert!(decode_legacy_eq_or_arch("TCH_LINESTAIR", &build_t8(0x9999), ps, DxfVersion::AC1015).is_none());
    }

    #[test]
    fn decodes_ac1027_rect_with_strict_post_and_header_guards() {
        let ps = 8i64;
        let build = |tag: u8, m24: u64, post: u8| {
            let mut w = BitWriter::new();
            w.push_zeros(ps as usize);
            w.push_u8(tag);
            w.push_bit_double(80.0);
            w.push_bits(T6_BRANCH_OMIT_DATUM, 6);
            w.push_bits(m24, 24);
            w.push_bd3([3_309_262.73, -759_655.07, 0.0]);
            w.push_bit_double(0.0);
            w.push_bit_double(1_306.88);
            w.push_bit_double(652.99);
            w.push_u8(post);
            w.into_bytes()
        };
        let r9 = decode_legacy_eq_or_arch(
            "TCH_RECT",
            &build(LEGACY_TAG_06 as u8, 0x10_080a, 0xa9),
            ps,
            DxfVersion::AC1027,
        )
        .expect("ac1027 rect 0xa9");
        assert_eq!(r9.decoded_from, "tch_ac1027_tag06_rect");
        assert_eq!(r9.width, Some(1_306.88));
        assert_eq!(r9.height, Some(652.99));
        assert_eq!(r9.object_scale, Some(80.0));
        assert!(decode_legacy_eq_or_arch(
            "TCH_RECT",
            &build(LEGACY_TAG_06 as u8, 0x10_080a, 0xa8),
            ps,
            DxfVersion::AC1027,
        )
        .is_some());
        assert!(decode_legacy_eq_or_arch(
            "TCH_RECT",
            &build(LEGACY_TAG_06 as u8, 0x10_080a, 0xa7),
            ps,
            DxfVersion::AC1027,
        )
        .is_none());
        assert!(decode_legacy_eq_or_arch(
            "TCH_RECT",
            &build(LEGACY_TAG_06 as u8, 0x10_080b, 0xa9),
            ps,
            DxfVersion::AC1027,
        )
        .is_none());
        assert!(decode_legacy_eq_or_arch(
            "TCH_RECT",
            &build(LEGACY_TAG_T8 as u8, 0x10_080a, 0xa9),
            ps,
            DxfVersion::AC1027,
        )
        .is_none());
    }
}
