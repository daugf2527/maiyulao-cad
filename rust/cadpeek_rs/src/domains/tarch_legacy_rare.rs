//! Deterministic legacy decoders for Tail Batch D (`21` `<30`-row rare classes, `166 / 168`).
//!
//! Covers every legacy `<30`-row class except `TCH_EFITTING` (handled by `tarch_legacy_tail.rs`
//! via split `TDBXDATAMAP` with `_t3.dwg` `Δ = 0.000000 mm`):
//! - Metadata-only `TCH_FLANGE` rows (`2/8`, zero inline XYZ) intentionally fail closed (`None`).
//! - `TCH_ARCSTAIR` decodes stair parameters only (`origin_decoded = "false"`).
//! - Unverified field semantics (`TCH_HANDRAIL` z) are explicitly tagged in `properties`.
//!
//! Strictly anchored at `payload_start` (`O(1)`, zero bit-scans, zero heuristics).

use crate::domains::tarch_binary::TchBitReader;
use crate::domains::tarch_legacy::read_tdb_empty_markers_masked;
use crate::domains::tarch_legacy_mep::{
    read_bd3_bounded, read_bd_strict, read_gbk_tv, read_tv_raw, skip_tag06_s4_tdb,
};
use crate::domains::tarch_legacy_mleader::{
    open_after_scale, skip_inline_props_s4, LEGACY_TAG_06, LEGACY_TAG_08, LEGACY_TAG_T5,
    LEGACY_TAG_T6, LEGACY_TAG_T8, MAX_ABS_SITE_COORD, SLOT_EMPTY, SLOT_PROPS,
    T6_BRANCH_OMIT_DATUM,
};
use crate::domains::tarch_legacy_symb::{empty_tarch_entity, read_raw_2d};
use crate::protocol::{TarchDecodedEntity, TarchEntityKind};
use acadrust::types::DxfVersion;

const MAX_POLY_VERTS: usize = 128;
const MAX_PATH_ARRAY_VERTS: usize = 256;
const MAX_WALL_PATCH_VERTS: usize = 64;
const TDB_BEGIN_MARKER: &[u8] = b"TDBXDATAMAP_BLOCK_BEGIN_\0";

fn read_bytes_eq(r: &mut TchBitReader<'_>, expected: &[u8]) -> Option<()> {
    for &b in expected {
        if r.read_bits(8)? as u8 != b {
            return None;
        }
    }
    Some(())
}

fn read_bd3_sep_list(r: &mut TchBitReader<'_>, count: usize) -> Option<Vec<[f64; 3]>> {
    if count == 0 || count > MAX_POLY_VERTS {
        return None;
    }
    let mut pts = Vec::with_capacity(count);
    pts.push(read_bd3_bounded(r)?);
    for _ in 1..count {
        if r.read_bits(2)? != 0b10 {
            return None;
        }
        pts.push(read_bd3_bounded(r)?);
    }
    Some(pts)
}

fn decode_norththumb(dxf_name: &str, raw: &[u8], ps: i64, ver: DxfVersion) -> Option<TarchDecodedEntity> {
    if !matches!(ver, DxfVersion::AC1018 | DxfVersion::AC1021) {
        return None;
    }
    let (mut r, tag, scale) = open_after_scale(raw, ps)?;
    match tag {
        LEGACY_TAG_T5 => r.position = r.position.checked_add(8)?,
        LEGACY_TAG_T6 => r.position = r.position.checked_add(10)?,
        0x04 => r.position = r.position.checked_add(18)?,
        LEGACY_TAG_T8 => r.position = r.position.checked_add(20)?,
        LEGACY_TAG_06 => {
            if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM {
                return None;
            }
            r.position = read_tdb_empty_markers_masked(raw, r.position, 0x3f, 0x02)?;
            if r.read_bits(8)? != 0x02 {
                return None;
            }
        }
        LEGACY_TAG_08 => {
            if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM {
                return None;
            }
            r.position = read_tdb_empty_markers_masked(raw, r.position, 0x03, 0x02)?;
            let _guid = read_tv_raw(&mut r)?;
            if r.read_bits(8)? != 0x02 {
                return None;
            }
        }
        _ => return None,
    }
    let pos = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
    let rad = read_bd_strict(&mut r)?;
    let ang = read_bd_strict(&mut r)?;
    let model_rad = rad * scale;
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Symbol, "tch_legacy_norththumb");
    dec.center = Some(pos);
    dec.start = Some(pos);
    dec.width = (model_rad.is_finite() && model_rad > 0.0).then_some(model_rad);
    dec.rotation_deg = Some(ang.to_degrees());
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    if rad.is_finite() && rad > 0.0 {
        dec.properties
            .insert("paper_radius".to_string(), Some(format!("{rad}")));
    }
    Some(dec)
}

fn decode_corner_window(dxf_name: &str, raw: &[u8], ps: i64, ver: DxfVersion) -> Option<TarchDecodedEntity> {
    let (w0_bit, h0_bit, off_bit) = match ver {
        DxfVersion::AC1018 => {
            if TchBitReader::new(raw, ps).read_bits(8)? != LEGACY_TAG_T6 {
                return None;
            }
            (ps.checked_add(218)?, ps.checked_add(416)?, ps.checked_add(614)?)
        }
        DxfVersion::AC1015 => {
            if TchBitReader::new(raw, ps).read_bits(8)? != LEGACY_TAG_T8 {
                return None;
            }
            let mut r = TchBitReader::new(raw, ps.checked_add(96)?);
            if r.read_bits(8)? != SLOT_PROPS {
                return None;
            }
            skip_inline_props_s4(&mut r, false)?;
            if r.read_bits(8)? != 0x04 {
                return None;
            }
            r.position = r.position.checked_add(12)?;
            let base = r.position;
            (base.checked_add(122)?, base.checked_add(320)?, base.checked_add(518)?)
        }
        _ => return None,
    };
    let w0 = read_bd_strict(&mut TchBitReader::new(raw, w0_bit))?;
    let h0 = read_bd_strict(&mut TchBitReader::new(raw, h0_bit))?;
    let mut r = TchBitReader::new(raw, off_bit);
    let mut offsets = Vec::with_capacity(4);
    for _ in 0..4 {
        offsets.push(read_bd_strict(&mut r)?);
    }
    let label = read_gbk_tv(&mut r)?;
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Opening, "tch_legacy_corner_window");
    dec.width = (w0 > 0.0).then_some(w0);
    dec.height = (h0 > 0.0).then_some(h0);
    dec.label = label;
    dec.measurements = offsets;
    dec.properties
        .insert("origin_decoded".to_string(), Some("false".to_string()));
    Some(dec)
}

fn decode_rare_arch(dxf_name: &str, raw: &[u8], ps: i64, ver: DxfVersion) -> Option<TarchDecodedEntity> {
    if dxf_name.eq_ignore_ascii_case("TCH_STEP") && ver == DxfVersion::AC1018 {
        let mut hr = TchBitReader::new(raw, ps.checked_add(80)?);
        if TchBitReader::new(raw, ps).read_bits(8)? != LEGACY_TAG_T5 || hr.read_bits(8)? != 0x50 {
            return None;
        }
        let mut r = TchBitReader::new(raw, ps.checked_add(112)?);
        let mut pts = Vec::with_capacity(4);
        pts.push(read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?);
        for _ in 1..4 {
            if r.read_bits(2)? != 0b10 {
                return None;
            }
            pts.push(read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?);
        }
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Other, "tch_legacy_rare_geom");
        dec.center = pts.first().copied();
        dec.start = dec.center;
        dec.points = pts;
        return Some(dec);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_HANDRAIL")
        && matches!(ver, DxfVersion::AC1015 | DxfVersion::AC1018)
    {
        let mut r = TchBitReader::new(raw, ps.checked_add(80)?);
        read_bytes_eq(&mut r, &[0x10, 0x08, 0x08, 0x08, 0x08, 0x01])?;
        let cnt = r.read_bits(8)? as usize;
        let pts3 = read_bd3_sep_list(&mut r, cnt)?;
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Other, "tch_legacy_rare_geom");
        dec.points = pts3.iter().map(|p| [p[0], p[1]]).collect();
        dec.start = dec.points.first().copied();
        dec.end = dec.points.last().copied();
        dec.center = dec.start;
        dec.properties
            .insert("z_semantics".to_string(), Some("unverified".to_string()));
        return Some(dec);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_APRON") && ver == DxfVersion::AC1018 {
        let mut r = TchBitReader::new(raw, ps.checked_add(80)?);
        if r.read_bits(8)? != 0x10 {
            return None;
        }
        r.position = read_tdb_empty_markers_masked(raw, r.position, 0x03, 0x02)?;
        if r.read_bits(8)? != 0x00 {
            return None;
        }
        let cnt = r.read_bit_short()?;
        if cnt < 1 {
            return None;
        }
        let pts3 = read_bd3_sep_list(&mut r, cnt as usize)?;
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Other, "tch_legacy_rare_geom");
        dec.points = pts3.iter().map(|p| [p[0], p[1]]).collect();
        dec.center = dec.points.first().copied();
        dec.start = dec.center;
        return Some(dec);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_SLAB") && ver == DxfVersion::AC1015 {
        let mut dr = TchBitReader::new(raw, ps.checked_add(102)?);
        let _d0 = read_bd_strict(&mut dr)?;
        let _d1 = read_bd_strict(&mut dr)?;
        let _d2 = read_bd_strict(&mut dr)?;
        let mut r = TchBitReader::new(raw, ps.checked_add(236)?);
        if r.read_bits(18)? != 0x505 {
            return None;
        }
        let mut pts = Vec::with_capacity(4);
        for _ in 0..4 {
            let p = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
            let _z = read_bd_strict(&mut r)?;
            pts.push(p);
        }
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Other, "tch_legacy_rare_geom");
        dec.points = pts;
        dec.center = dec.points.first().copied();
        dec.start = dec.center;
        return Some(dec);
    }
    None
}

fn decode_rare_stairs_and_text(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ver: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if dxf_name.eq_ignore_ascii_case("TCH_ASCENT") && ver == DxfVersion::AC1018 {
        if TchBitReader::new(raw, ps).read_bits(8)? != LEGACY_TAG_T5 {
            return None;
        }
        let p = read_bd3_bounded(&mut TchBitReader::new(raw, ps.checked_add(82)?))?;
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Other, "tch_legacy_rare_geom");
        dec.center = Some([p[0], p[1]]);
        dec.start = dec.center;
        return Some(dec);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_ARCSTAIR") && ver == DxfVersion::AC1018 {
        if TchBitReader::new(raw, ps).read_bits(8)? != LEGACY_TAG_T5
            || TchBitReader::new(raw, ps.checked_add(80)?).read_bits(8)? != 0x91
        {
            return None;
        }
        let mut r0 = TchBitReader::new(raw, ps.checked_add(166)?);
        let d0 = read_bd_strict(&mut r0)?;
        let d1 = read_bd_strict(&mut r0)?;
        let mut r1 = TchBitReader::new(raw, ps.checked_add(440)?);
        let w1 = read_bd_strict(&mut r1)?;
        let w2 = read_bd_strict(&mut r1)?;
        let a1 = read_bd_strict(&mut r1)?;
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Other, "tch_legacy_rare_geom");
        dec.measurements = vec![d0, d1, w1, w2, a1];
        dec.properties
            .insert("origin_decoded".to_string(), Some("false".to_string()));
        return Some(dec);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_PARALLELSTAIR") && ver == DxfVersion::AC1018 {
        let mut r = TchBitReader::new(raw, ps.checked_add(80)?);
        if r.read_bits(8)? != 0x10 {
            return None;
        }
        match r.read_bits(8)? {
            0x24 => {
                skip_inline_props_s4(&mut r, false)?;
                r.position = r.position.checked_add(10)?;
            }
            0x29 => {
                let _ln = r.read_bits(8)?;
            }
            _ => return None,
        }
        // Raw 25-byte BEGIN marker + entries until END.
        read_bytes_eq(&mut r, b"TDBXDATAMAP_BLOCK_BEGIN_\0")?;
        let _ = crate::domains::tarch_legacy_mep::read_tdb_entries(&mut r)?;
        r.position = r.position.checked_add(16)?;
        let p = read_bd3_bounded(&mut r)?;
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Other, "tch_legacy_rare_geom");
        dec.center = Some([p[0], p[1]]);
        dec.start = dec.center;
        return Some(dec);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_MTEXTNEW") && ver == DxfVersion::AC1018 {
        let (mut r, tag, _scale) = open_after_scale(raw, ps)?;
        if tag != LEGACY_TAG_08 || r.read_bits(6)? != T6_BRANCH_OMIT_DATUM {
            return None;
        }
        r.position = read_tdb_empty_markers_masked(raw, r.position, 0x03, 0x02)?;
        let _guid = read_tv_raw(&mut r)?;
        if r.read_bits(8)? != 0x02 {
            return None;
        }
        let text = read_gbk_tv(&mut r)??;
        let p = read_bd3_bounded(&mut r)?;
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Text, "tch_legacy_rare_geom");
        dec.center = Some([p[0], p[1]]);
        dec.start = dec.center;
        dec.label = Some(text);
        return Some(dec);
    }
    None
}

fn decode_rare_mep_a(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ver: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if dxf_name.eq_ignore_ascii_case("TCH_WATERTANK") && ver == DxfVersion::AC1018 {
        let tag = TchBitReader::new(raw, ps).read_bits(8)?;
        let mut r = TchBitReader::new(raw, ps.checked_add(80)?);
        if r.read_bits(8)? != 0x04 {
            return None;
        }
        skip_inline_props_s4(&mut r, false)?;
        if tag == LEGACY_TAG_06 {
            skip_tag06_s4_tdb(&mut r)?;
        }
        if r.read_bits(8)? != 0x02 {
            return None;
        }
        let p = read_bd3_bounded(&mut r)?;
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Equipment, "tch_legacy_rare_geom");
        dec.center = Some([p[0], p[1]]);
        dec.start = dec.center;
        dec.properties.insert("p_z".to_string(), Some(format!("{:.3}", p[2])));
        return Some(dec);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_WELL") && ver == DxfVersion::AC1018 {
        let (mut r, tag, scale) = open_after_scale(raw, ps)?;
        if tag != LEGACY_TAG_T8 || r.read_bits(6)? != T6_BRANCH_OMIT_DATUM {
            return None;
        }
        read_bytes_eq(&mut r, &[0x08, 0x04, 0x04, 0x04, 0x04])?;
        let _u = r.read_bits(8)?;
        read_bytes_eq(&mut r, &[0x04, 0x00, 0x02])?;
        let p = read_bd3_bounded(&mut r)?;
        let dir = read_bd3_bounded(&mut r)?;
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Other, "tch_legacy_rare_geom");
        dec.center = Some([p[0], p[1]]);
        dec.start = dec.center;
        if dir[0].hypot(dir[1]) > 0.0 {
            dec.direction_rad = Some(dir[1].atan2(dir[0]));
        }
        dec.object_scale = Some(scale);
        dec.object_scale_source = Some("inline_object_scale".to_string());
        return Some(dec);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_DOUBLELINEPIPE") && ver == DxfVersion::AC1018 {
        let (mut r, tag, scale) = open_after_scale(raw, ps)?;
        if tag != LEGACY_TAG_T8 || r.read_bits(6)? != T6_BRANCH_OMIT_DATUM {
            return None;
        }
        let b80 = r.read_bits(8)?;
        let (p0, p1) = match b80 {
            SLOT_EMPTY => {
                r.position = r.position.checked_add(30)?;
                let p0 = read_bd3_bounded(&mut r)?;
                let p1 = read_bd3_bounded(&mut r)?;
                (p0, p1)
            }
            0x30 => {
                let mut pr = TchBitReader::new(raw, ps.checked_add(504)?);
                (read_bd3_bounded(&mut pr)?, read_bd3_bounded(&mut pr)?)
            }
            _ => return None,
        };
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Pipe, "tch_legacy_rare_geom");
        dec.start = Some([p0[0], p0[1]]);
        dec.end = Some([p1[0], p1[1]]);
        dec.center = Some([0.5 * (p0[0] + p1[0]), 0.5 * (p0[1] + p1[1])]);
        dec.object_scale = Some(scale);
        dec.object_scale_source = Some("inline_object_scale".to_string());
        return Some(dec);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_FLANGE") && ver == DxfVersion::AC1018 {
        let (mut r, tag, scale) = open_after_scale(raw, ps)?;
        if tag != LEGACY_TAG_T8 || r.read_bits(6)? != T6_BRANCH_OMIT_DATUM {
            return None;
        }
        let b80 = r.read_bits(8)?;
        if b80 == SLOT_EMPTY {
            read_bytes_eq(&mut r, &[0x04, 0x00, 0x04, 0x04, 0x00, 0x04, 0x00])?;
            let p = read_bd3_bounded(&mut r)?;
            let dir = read_bd3_bounded(&mut r)?;
            let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::PipeFitting, "tch_legacy_rare_geom");
            dec.center = Some([p[0], p[1]]);
            dec.start = dec.center;
            if dir[0].hypot(dir[1]) > 0.0 {
                dec.direction_rad = Some(dir[1].atan2(dir[0]));
            }
            dec.object_scale = Some(scale);
            dec.object_scale_source = Some("inline_object_scale".to_string());
            return Some(dec);
        }
        if b80 == SLOT_PROPS {
            let _props = crate::domains::tarch_legacy_mep::read_mep_props(&mut r, false)?;
            crate::domains::tarch_legacy_mep::skip_bits_checked(&mut r, 66)?;
            let p = read_bd3_bounded(&mut r)?;
            let dir = read_bd3_bounded(&mut r)?;
            let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::PipeFitting, "tch_legacy_rare_geom");
            dec.center = Some([p[0], p[1]]);
            dec.start = dec.center;
            if dir[0].hypot(dir[1]) > 0.0 {
                dec.direction_rad = Some(dir[1].atan2(dir[0]));
            }
            dec.object_scale = Some(scale);
            dec.object_scale_source = Some("inline_object_scale".to_string());
            return Some(dec);
        }
        return None;
    }
    None
}

fn decode_rare_mep_b(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ver: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if dxf_name.eq_ignore_ascii_case("TCH_CUT") && ver == DxfVersion::AC1015 {
        let mut r = TchBitReader::new(raw, ps.checked_add(80)?);
        read_bytes_eq(&mut r, &[0x20, 0x08, 0x04, 0x05, 0x04])?;
        let p0 = read_raw_2d(&mut TchBitReader::new(raw, ps.checked_add(120)?), MAX_ABS_SITE_COORD)?;
        let p1 = read_raw_2d(&mut TchBitReader::new(raw, ps.checked_add(380)?), MAX_ABS_SITE_COORD)?;
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Other, "tch_legacy_rare_geom");
        dec.start = Some(p0);
        dec.end = Some(p1);
        dec.center = Some(p0);
        return Some(dec);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_PIPEMULTDIM") && ver == DxfVersion::AC1018 {
        let mut r = TchBitReader::new(raw, ps.checked_add(696)?);
        read_bytes_eq(
            &mut r,
            &[0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0x10, 0x24, 0x1c, 0x08],
        )?;
        let _fl8 = r.read_bits(8)?;
        let _d = r.read_raw_double()?;
        let p0 = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
        let p1 = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Dimension, "tch_legacy_rare_geom");
        dec.start = Some(p0);
        dec.end = Some(p1);
        dec.center = Some(p0);
        return Some(dec);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_ERRORMSG") && ver == DxfVersion::AC1021 {
        let mut r = TchBitReader::new(raw, ps.checked_add(80)?);
        read_bytes_eq(&mut r, &[0x08, 0x0e, 0x00])?;
        let p = read_raw_2d(&mut TchBitReader::new(raw, ps.checked_add(104)?), MAX_ABS_SITE_COORD)?;
        let sz = read_bd3_bounded(&mut TchBitReader::new(raw, ps.checked_add(232)?))?;
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Other, "tch_legacy_rare_geom");
        dec.center = Some(p);
        dec.start = Some(p);
        dec.width = Some(sz[0]);
        dec.height = Some(sz[1]);
        return Some(dec);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_RADIATOR") && ver == DxfVersion::AC1018 {
        let mut r = TchBitReader::new(raw, ps.checked_add(80)?);
        read_bytes_eq(&mut r, &[0x10, 0x08, 0x04, 0x04, 0x08, 0x04, 0x00, 0x0c, 0x04, 0x02])?;
        let p = read_bd3_bounded(&mut TchBitReader::new(raw, ps.checked_add(160)?))?;
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Equipment, "tch_legacy_rare_geom");
        dec.center = Some([p[0], p[1]]);
        dec.start = dec.center;
        return Some(dec);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_PUMP") && ver == DxfVersion::AC1018 {
        if TchBitReader::new(raw, ps.checked_add(80)?).read_bits(8)? != SLOT_EMPTY {
            return None;
        }
        let p = read_bd3_bounded(&mut TchBitReader::new(raw, ps.checked_add(176)?))?;
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Equipment, "tch_legacy_rare_geom");
        dec.center = Some([p[0], p[1]]);
        dec.start = dec.center;
        return Some(dec);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_MODI") && ver == DxfVersion::AC1018 {
        let mut r = TchBitReader::new(raw, ps.checked_add(80)?);
        read_bytes_eq(
            &mut r,
            &[0x08, 0x0c, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x14, 0x40, 0x90, 0x70, 0x10],
        )?;
        let p = read_raw_2d(&mut TchBitReader::new(raw, ps.checked_add(198)?), MAX_ABS_SITE_COORD)?;
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Other, "tch_legacy_rare_geom");
        dec.center = Some(p);
        dec.start = Some(p);
        return Some(dec);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_FIRE_EXTINGUISHER") && ver == DxfVersion::AC1018 {
        let (mut r, tag, scale) = open_after_scale(raw, ps)?;
        if tag != LEGACY_TAG_06
            || r.read_bits(6)? != T6_BRANCH_OMIT_DATUM
            || r.read_bits(8)? != 0x04
        {
            return None;
        }
        skip_inline_props_s4(&mut r, false)?;
        skip_tag06_s4_tdb(&mut r)?;
        let after_tdb = r.position;
        let p0 = read_bd3_bounded(&mut TchBitReader::new(raw, after_tdb.checked_add(220)?))?;
        let p1 = read_bd3_bounded(&mut TchBitReader::new(raw, after_tdb.checked_add(578)?))?;
        let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Equipment, "tch_legacy_rare_geom");
        dec.start = Some([p0[0], p0[1]]);
        dec.end = Some([p1[0], p1[1]]);
        dec.center = dec.start;
        dec.object_scale = Some(scale);
        dec.object_scale_source = Some("inline_object_scale".to_string());
        return Some(dec);
    }
    None
}

fn decode_path_array(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ver: DxfVersion,
) -> Option<TarchDecodedEntity> {
    let (mut r, tag, scale) = open_after_scale(raw, ps)?;
    if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM || r.read_bits(8)? != 0x10 {
        return None;
    }
    match (ver, tag) {
        (DxfVersion::AC1015 | DxfVersion::AC1018 | DxfVersion::AC1021, LEGACY_TAG_T8) => {
            read_bytes_eq(&mut r, &[0x08, 0x01])?;
        }
        (DxfVersion::AC1018, LEGACY_TAG_06) => {
            if (r.read_bits(6)? & 0x03) != 0x02 {
                return None;
            }
            if read_tv_raw(&mut r)? != TDB_BEGIN_MARKER {
                return None;
            }
            let _ = crate::domains::tarch_legacy_mep::read_tdb_entries(&mut r)?;
            let _pad10 = r.read_bits(10)?;
        }
        (DxfVersion::AC1018, LEGACY_TAG_08) => {
            if r.read_bits(8)? != 0x59 || r.read_bits(8)? != TDB_BEGIN_MARKER.len() as u64 {
                return None;
            }
            read_bytes_eq(&mut r, TDB_BEGIN_MARKER)?;
            let _ = crate::domains::tarch_legacy_mep::read_tdb_entries(&mut r)?;
            let _guid = read_tv_raw(&mut r)?;
            if r.read_bits(10)? != 0x01 {
                return None;
            }
        }
        _ => return None,
    }
    let cnt = r.read_bits(8)? as usize;
    if cnt < 2 || cnt > MAX_PATH_ARRAY_VERTS {
        return None;
    }
    let first3 = read_bd3_bounded(&mut r)?;
    let mut prev = [first3[0], first3[1]];
    let mut points = Vec::with_capacity(cnt);
    points.push(prev);
    for _ in 1..cnt {
        let bulge = read_bd_strict(&mut r)?;
        if bulge.abs() > 1.0e6 {
            return None;
        }
        let next3 = read_bd3_bounded(&mut r)?;
        let next = [next3[0], next3[1]];
        if bulge.abs() > 0.0 {
            cad_kernel::curves::append_bulge_arc_pts(&mut points, prev, next, bulge);
        }
        points.push(next);
        prev = next;
    }
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Other, "tch_legacy_path_array");
    dec.start = points.first().copied();
    dec.end = points.last().copied();
    dec.center = dec.start;
    dec.points = points;
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    Some(dec)
}

fn decode_wall_patch(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ver: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if ver != DxfVersion::AC1018 {
        return None;
    }
    let (mut r, tag, scale) = open_after_scale(raw, ps)?;
    if tag != LEGACY_TAG_T8
        || r.read_bits(6)? != T6_BRANCH_OMIT_DATUM
        || r.read_bits(8)? != 0x30
        || r.read_bits(32)? != 0x0008_1280
    {
        return None;
    }
    let bf = r.read_bits(8)?;
    if bf != 0x50 && bf != 0x51 {
        return None;
    }
    let n4 = r.read_bits(4)?;
    let cnt = (((bf & 0x0f) << 4) | n4) as usize;
    if cnt < 3 || cnt > MAX_WALL_PATCH_VERTS {
        return None;
    }
    let mut pts = Vec::with_capacity(cnt);
    pts.push(read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?);
    for _ in 1..cnt {
        let sel = r.read_bits(2)?;
        if sel != 2 && sel != 3 {
            return None;
        }
        pts.push(read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?);
    }
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Wall, "tch_ac1018_t8_wall_patch");
    dec.center = pts.first().copied();
    dec.start = dec.center;
    dec.points = pts;
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    Some(dec)
}

/// Entry point for legacy `<30`-row rare Tianzheng classes (`AC1015 | AC1018 | AC1021`).
pub fn decode_legacy_rare(
    dxf_name: &str,
    raw: &[u8],
    payload_start: i64,
    version: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if payload_start < 0 || !matches!(version, DxfVersion::AC1015 | DxfVersion::AC1018 | DxfVersion::AC1021) {
        return None;
    }
    if dxf_name.eq_ignore_ascii_case("TCH_PATH_ARRAY") {
        return decode_path_array(dxf_name, raw, payload_start, version);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_WALL_PATCH") {
        return decode_wall_patch(dxf_name, raw, payload_start, version);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_NORTHTHUMB") {
        return decode_norththumb(dxf_name, raw, payload_start, version);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_CORNER_WINDOW") {
        return decode_corner_window(dxf_name, raw, payload_start, version);
    }
    decode_rare_arch(dxf_name, raw, payload_start, version)
        .or_else(|| decode_rare_stairs_and_text(dxf_name, raw, payload_start, version))
        .or_else(|| decode_rare_mep_a(dxf_name, raw, payload_start, version))
        .or_else(|| decode_rare_mep_b(dxf_name, raw, payload_start, version))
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
    fn decodes_norththumb_and_rejects_modern_versions() {
        let ps = 8i64;
        let mut w = BitWriter::new();
        w.push_zeros(ps as usize);
        w.push_u8(LEGACY_TAG_T8 as u8);
        w.push_bit_double(100.0);
        w.push_zeros((ps + 94 - w.bits.len() as i64) as usize);
        w.push_raw_double(250.0);
        w.push_raw_double(350.0);
        w.push_bit_double(12.0);
        w.push_bit_double(std::f64::consts::FRAC_PI_2);
        let nt = decode_legacy_rare("TCH_NORTHTHUMB", &w.into_bytes(), ps, DxfVersion::AC1018)
            .expect("norththumb");
        assert_eq!(nt.decoded_from, "tch_legacy_norththumb");
        assert_eq!(nt.center, Some([250.0, 350.0]));
        assert_eq!(nt.width, Some(1200.0));
        assert_eq!(
            nt.properties.get("paper_radius").and_then(|v| v.as_deref()),
            Some("12")
        );
        assert!(decode_legacy_rare("TCH_NORTHTHUMB", &[], ps, DxfVersion::AC1032).is_none());

        // Regression [P1-6]: TCH_WELL reads p: BD3 followed by dir: BD3 (not scalar+flag+TV).
        let mut ww = BitWriter::new();
        ww.push_zeros(ps as usize);
        ww.push_u8(LEGACY_TAG_T8 as u8);
        ww.push_bit_double(150.0);
        ww.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        for b in [0x08u8, 0x04, 0x04, 0x04, 0x04, 0x14, 0x04, 0x00, 0x02] {
            ww.push_u8(b);
        }
        for v in [4154329.4, 224627.02, 1000.0, 1.0, 0.0, 0.0] {
            ww.push_bit_double(v);
        }
        let well = decode_legacy_rare("TCH_WELL", &ww.into_bytes(), ps, DxfVersion::AC1018)
            .expect("tch_well");
        assert_eq!(well.center, Some([4154329.4, 224627.02]));
        assert_eq!(well.direction_rad, Some(0.0));

        // Regression [P1-8]: TCH_FLANGE slot=0x04 advances sequentially past read_mep_props + 66b.
        let mut wf = BitWriter::new();
        wf.push_zeros(ps as usize);
        wf.push_u8(LEGACY_TAG_T8 as u8);
        wf.push_bit_double(100.0);
        wf.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        wf.push_u8(SLOT_PROPS as u8);
        wf.push_bits(0, 6);
        wf.push_bits(0, 64);
        wf.push_bits(0, 2);
        for v in [106743.846, 61571.846, 0.0, 0.0, 1.0, 0.0] {
            wf.push_bit_double(v);
        }
        let fl = decode_legacy_rare("TCH_FLANGE", &wf.into_bytes(), ps, DxfVersion::AC1018)
            .expect("flange slot04");
        assert_eq!(fl.center, Some([106743.846, 61571.846]));
        assert!(fl.properties.get("slot_order_semantics").is_none());
    }

    #[test]
    fn decodes_path_array_and_wall_patch_with_guards() {
        let ps = 8i64;
        // TCH_PATH_ARRAY tag=0x05 with bulge arc (3 vertices -> >3 tessellated points).
        let build_pa = |cnt: u8| -> Vec<u8> {
            let mut w = BitWriter::new();
            w.push_zeros(ps as usize);
            w.push_u8(LEGACY_TAG_T8 as u8);
            w.push_bit_double(100.0);
            w.push_bits(T6_BRANCH_OMIT_DATUM, 6);
            w.push_u8(0x10);
            w.push_u8(0x08);
            w.push_u8(0x01);
            w.push_u8(cnt);
            for (idx, p) in [[0.0, 0.0, 0.0], [1_000.0, 0.0, 0.0], [1_000.0, 1_000.0, 0.0]]
                .iter()
                .take(cnt as usize)
                .enumerate()
            {
                if idx > 0 {
                    w.push_bit_double(if idx == 1 { 0.5 } else { 0.0 });
                }
                for v in p {
                    w.push_bit_double(*v);
                }
            }
            w.into_bytes()
        };
        let pa = decode_legacy_rare("TCH_PATH_ARRAY", &build_pa(3), ps, DxfVersion::AC1021)
            .expect("path array");
        assert_eq!(pa.decoded_from, "tch_legacy_path_array");
        assert!(pa.points.len() > 3, "bulge arc must tessellate");
        assert!(decode_legacy_rare("TCH_PATH_ARRAY", &build_pa(1), ps, DxfVersion::AC1015).is_none());

        // TCH_WALL_PATCH AC1018 tag=0x05 with 4-vertex closed polygon + negative sel=1 guard.
        let build_wp = |sel: u64| -> Vec<u8> {
            let mut w = BitWriter::new();
            w.push_zeros(ps as usize);
            w.push_u8(LEGACY_TAG_T8 as u8);
            w.push_bit_double(100.0);
            w.push_bits(T6_BRANCH_OMIT_DATUM, 6);
            w.push_u8(0x30);
            w.push_bits(0x0008_1280, 32);
            w.push_u8(0x50);
            w.push_bits(4, 4);
            let pts = [[0.0, 0.0], [1_300.0, 0.0], [1_300.0, 200.0], [0.0, 200.0]];
            w.push_raw_double(pts[0][0]);
            w.push_raw_double(pts[0][1]);
            for p in &pts[1..] {
                w.push_bits(sel, 2);
                w.push_raw_double(p[0]);
                w.push_raw_double(p[1]);
            }
            w.into_bytes()
        };
        let wp = decode_legacy_rare("TCH_WALL_PATCH", &build_wp(2), ps, DxfVersion::AC1018)
            .expect("wall patch");
        assert_eq!(wp.kind, TarchEntityKind::Wall);
        assert_eq!(wp.points.len(), 4);
        assert!(decode_legacy_rare("TCH_WALL_PATCH", &build_wp(1), ps, DxfVersion::AC1018).is_none());
        assert!(decode_legacy_rare("TCH_WALL_PATCH", &build_wp(2), ps, DxfVersion::AC1021).is_none());
    }
}
