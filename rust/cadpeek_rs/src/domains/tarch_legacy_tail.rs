//! Deterministic legacy decoders for Tail Batches B & C:
//! - Batch B (MEP/electrical, `307 / 307`, `_t3.dwg` `Δ = 0.000000 mm`):
//!   `TCH_DBHEQUIPMENT` (`AC1018`, `240/240`), `TCH_CABLETRY` (`AC1021`, `45/45`),
//!   `TCH_EFITTING` (`AC1021`, `22/22`) — reusing `tarch_legacy_mep`'s `TDBXDATAMAP` engine.
//! - Batch C (tables & section cuts, `281 / 281`):
//!   `TCH_SYMB_SECTION` (`AC1015 | AC1018 | AC1021`, `119/119`),
//!   `TCH_SHEET` (`AC1018 | AC1021`, `162/162`).
//!
//! Strictly anchored at `payload_start` (`O(1)`, zero bit-scans, zero coordinate branching).

use crate::domains::tarch::normalize_tarch_label_text;
use crate::domains::tarch_binary::TchBitReader;
use crate::domains::tarch_legacy_ac1021::extract_ac1021_string_stream;
use crate::domains::tarch_legacy_mep::{
    decode_gbk_opt, read_bd3_bounded, read_bd_strict, read_gbk_tv, read_tdb_map, read_tdb_map_split,
    read_tv_raw, TdbMap,
};
use crate::domains::tarch_legacy_mleader::{
    open_after_scale, LEGACY_TAG_06, LEGACY_TAG_08, LEGACY_TAG_T5, LEGACY_TAG_T6, LEGACY_TAG_T8,
    MAX_ABS_SITE_COORD, POST_03, SLOT_EMPTY, T6_BRANCH_OMIT_DATUM,
};
use crate::domains::tarch_legacy_symb::{empty_tarch_entity, read_raw_2d};
use crate::protocol::{TarchDecodedEntity, TarchEntityKind};
use acadrust::types::DxfVersion;

const LEGACY_TAG_04: u64 = 0x04;
const AC21_MEP_GAP_14B: u64 = 0x2901; // (BS(0), BS(0), BS(1))
const MAX_PAPER_HEIGHT: f64 = 1.0e5;
const MAX_SHEET_DIM: usize = 512;
const MAX_SHEET_MERGED: usize = 512;
const SECTION_U8B_EXT_TAIL: u64 = 0x20;
const SECTION_TAIL_TAG_16B: u64 = 0xC408;

fn read_idx(r: &mut TchBitReader<'_>, is_t5: bool) -> Option<usize> {
    let v = if is_t5 {
        r.read_bits(8)? as i64
    } else {
        r.read_bit_short()?
    };
    (v >= 0 && (v as usize) <= MAX_SHEET_DIM).then_some(v as usize)
}

fn read_ac21_split_mep_map(raw: &[u8], ps: i64) -> Option<TdbMap> {
    let (mut r, tag, _scale) = open_after_scale(raw, ps)?;
    if tag != LEGACY_TAG_T8 || r.read_bits(6)? != T6_BRANCH_OMIT_DATUM {
        return None;
    }
    let ss = extract_ac1021_string_stream(raw)?;
    let map = read_tdb_map_split(&mut r, 2, &ss.strings)?;
    if r.read_bits(14)? != AC21_MEP_GAP_14B || r.position != ss.ss_start {
        return None;
    }
    Some(map)
}

fn decode_dbhequipment(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ver: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if ver != DxfVersion::AC1018 {
        return None;
    }
    let (mut r, tag, scale) = open_after_scale(raw, ps)?;
    if !matches!(tag, LEGACY_TAG_T8 | LEGACY_TAG_06) || r.read_bits(6)? != T6_BRANCH_OMIT_DATUM {
        return None;
    }
    let peek_pos = r.position;
    if r.read_bits(8)? != 0x20 {
        r.position = peek_pos;
    }
    let npre = if tag == LEGACY_TAG_T8 { 2 } else { 0 };
    let map = read_tdb_map(&mut r, npre)?;
    if tag == LEGACY_TAG_T8 {
        if r.read_bit_short()? != 1 {
            return None;
        }
    } else if r.read_bit_short()? != 1 || r.read_bit_short()? != 2 || r.read_bit_short()? != 1 {
        return None;
    }
    let pt0 = *map.pts.get("Pt0")?;
    let src = if tag == LEGACY_TAG_T8 {
        "tch_ac1018_t8_dbhequipment"
    } else {
        "tch_ac1018_tag06_dbhequipment"
    };
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Equipment, src);
    dec.center = Some([pt0[0], pt0[1]]);
    dec.start = Some([pt0[0], pt0[1]]);
    let is_damper = map.strs.get("S4").map(String::as_str) == Some("风阀");
    if is_damper {
        // Dampers mix metres and millimetres across R2/R3/R28 within the same record;
        // keep raw values in properties and fail closed on drawing-unit fields.
        for key in ["R2", "R3", "R28"] {
            if let Some(v) = map.reals.get(key) {
                dec.properties
                    .insert(key.to_ascii_lowercase(), Some(format!("{v}")));
            }
        }
    } else {
        dec.width = map.reals.get("R2").copied();
        dec.height = map.reals.get("R3").copied();
        dec.thickness = map.reals.get("R28").copied();
    }
    dec.label = map
        .strs
        .get("S5")
        .or_else(|| map.strs.get("S4"))
        .cloned();
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    if let Some(s4) = map.strs.get("S4") {
        dec.properties.insert("category".to_string(), Some(s4.clone()));
        if s4 == "风阀" {
            dec.properties
                .insert("dim_unit".to_string(), Some("m_mixed_unverified".to_string()));
        }
    }
    if let Some(s3) = map.strs.get("S3") {
        dec.properties.insert("system".to_string(), Some(s3.clone()));
    }
    if let Some(srv) = map.strs.get("FitSrv") {
        dec.properties.insert("fit_srv".to_string(), Some(srv.clone()));
    }
    if let Some(n) = map.pts.get("Normal$vector3d") {
        dec.properties
            .insert("normal".to_string(), Some(format!("{:.4},{:.4},{:.4}", n[0], n[1], n[2])));
    }
    dec.properties.insert("pt0_z".to_string(), Some(format!("{:.3}", pt0[2])));
    for (k, v) in &map.strs {
        if k.starts_with("XData1_") {
            dec.properties.insert(k.clone(), Some(v.clone()));
        }
    }
    Some(dec)
}

fn decode_cabletry(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ver: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if ver != DxfVersion::AC1021 {
        return None;
    }
    let map = read_ac21_split_mep_map(raw, ps)?;
    let start = *map.pts.get("Start")?;
    let end = *map.pts.get("End")?;
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Other, "tch_ac1021_t8_cabletry");
    dec.start = Some([start[0], start[1]]);
    dec.end = Some([end[0], end[1]]);
    dec.center = Some([0.5 * (start[0] + end[0]), 0.5 * (start[1] + end[1])]);
    dec.width = map.reals.get("B").copied();
    dec.height = map.reals.get("H").copied();
    dec.label = map.strs.get("Type").cloned();
    if let Some(srv) = map.strs.get("FitSrv") {
        dec.properties.insert("fit_srv".to_string(), Some(srv.clone()));
    }
    Some(dec)
}

fn decode_efitting(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ver: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if ver != DxfVersion::AC1021 {
        return None;
    }
    let map = read_ac21_split_mep_map(raw, ps)?;
    let mid = *map.pts.get("Mid")?;
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Other, "tch_ac1021_t8_efitting");
    dec.center = Some([mid[0], mid[1]]);
    dec.start = Some([mid[0], mid[1]]);
    dec.width = map.reals.get("B").copied();
    dec.height = map.reals.get("H").copied();
    dec.label = map.strs.get("Type").cloned();
    for key in ["L", "L1", "L2"] {
        if let Some(v) = map.reals.get(key) {
            dec.properties
                .insert(key.to_ascii_lowercase(), Some(format!("{v:.3}")));
        }
    }
    if let Some(srv) = map.strs.get("FitSrv") {
        dec.properties.insert("fit_srv".to_string(), Some(srv.clone()));
    }
    Some(dec)
}

fn read_section_header(
    r: &mut TchBitReader<'_>,
    tag: u64,
) -> Option<(f64, u64)> {
    let (ph, u8b) = match tag {
        LEGACY_TAG_T5 => {
            if r.read_bits(8)? != 0x01 {
                return None;
            }
            let ph = read_bd_strict(r)?;
            let _fl16 = r.read_bits(16)?;
            (ph, 0)
        }
        LEGACY_TAG_T6 => {
            if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM || r.read_bits(4)? != 0x02 {
                return None;
            }
            let ph = read_bd_strict(r)?;
            let _fl18 = r.read_bits(18)?;
            (ph, 0)
        }
        LEGACY_TAG_04 => {
            if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM
                || r.read_bits(8)? != 0x00
                || r.read_bits(4)? != 0x03
            {
                return None;
            }
            let ph = read_bd_strict(r)?;
            let _fl16 = r.read_bits(16)?;
            let u8b = r.read_bits(8)?;
            let _fl4b = r.read_bits(4)?;
            (ph, u8b)
        }
        LEGACY_TAG_T8 => {
            if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM
                || r.read_bits(8)? != SLOT_EMPTY
                || r.read_bits(6)? != 0x03
            {
                return None;
            }
            let ph = read_bd_strict(r)?;
            let _fl16 = r.read_bits(16)?;
            let u8b = r.read_bits(8)?;
            let _fl4b = r.read_bits(4)?;
            (ph, u8b)
        }
        LEGACY_TAG_06 | LEGACY_TAG_08 => {
            if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM {
                return None;
            }
            let _tdb = read_tdb_map(r, 0)?;
            if tag == LEGACY_TAG_08 {
                let _guid = read_tv_raw(r)?;
            }
            if r.read_bits(8)? != POST_03 {
                return None;
            }
            let ph = read_bd_strict(r)?;
            let _fl16 = r.read_bits(16)?;
            let u8b = r.read_bits(8)?;
            let _fl4b = r.read_bits(4)?;
            (ph, u8b)
        }
        _ => return None,
    };
    if ph <= 0.0 || ph > MAX_PAPER_HEIGHT {
        return None;
    }
    Some((ph, u8b))
}

fn decode_symb_section(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ver: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if !matches!(ver, DxfVersion::AC1015 | DxfVersion::AC1018 | DxfVersion::AC1021) {
        return None;
    }
    let (mut r, tag, scale) = open_after_scale(raw, ps)?;
    let (ph, u8b) = read_section_header(&mut r, tag)?;
    let angle = read_bd_strict(&mut r)?;
    let n_pts = r.read_bits(8)? as usize;
    if !matches!(n_pts, 2 | 4) {
        return None;
    }
    let mut cut_pts = Vec::with_capacity(n_pts);
    for _ in 0..n_pts {
        cut_pts.push(read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?);
    }
    let is_ac21 = ver == DxfVersion::AC1021;
    let label = if is_ac21 {
        None
    } else {
        let bytes = read_tv_raw(&mut r)?;
        decode_gbk_opt(&bytes)?
    };
    let _ext0 = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
    let _ext1 = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
    let final_label = if is_ac21 {
        let ss = extract_ac1021_string_stream(raw)?;
        if r.position != ss.ss_start || ss.strings.is_empty() {
            return None;
        }
        let s = normalize_tarch_label_text(&ss.strings[0]).trim().to_string();
        (!s.is_empty()).then_some(s)
    } else if u8b == SECTION_U8B_EXT_TAIL {
        let _opt_tv = read_tv_raw(&mut r)?;
        for _ in 0..310 {
            if r.read_bits(1)? != 0 {
                return None;
            }
        }
        if r.read_bits(16)? != SECTION_TAIL_TAG_16B {
            return None;
        }
        let neg1000 = r.read_raw_double()?;
        let _angle2 = read_bd_strict(&mut r)?;
        if (neg1000 - (-1000.0)).abs() > 1e-9 {
            return None;
        }
        label
    } else {
        label
    };
    let src = match ver {
        DxfVersion::AC1015 => "tch_ac1015_t8_symb_section",
        DxfVersion::AC1021 => "tch_ac1021_t8_symb_section",
        _ => "tch_ac1018_symb_section",
    };
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Symbol, src);
    dec.start = cut_pts.first().copied();
    dec.end = cut_pts.last().copied();
    dec.center = dec.start;
    dec.points = cut_pts;
    dec.direction_rad = Some(angle);
    dec.height = (ph * scale).is_finite().then_some(ph * scale);
    dec.label = final_label;
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    if u8b == SECTION_U8B_EXT_TAIL {
        dec.properties
            .insert("ext_tail_semantics".to_string(), Some("unverified".to_string()));
    }
    Some(dec)
}

fn read_sheet_style(r: &mut TchBitReader<'_>) -> Option<()> {
    let mask = r.read_bits(8)?;
    match mask {
        0x00 => {}
        0x01 | 0x05 => {
            let _ah = r.read_bits(8)?;
        }
        0x20 => {
            let _wf = read_bd_strict(r)?;
        }
        0x21 => {
            let _ah = r.read_bits(8)?;
            let _wf = read_bd_strict(r)?;
        }
        0x41 => {
            let _ah = r.read_bits(8)?;
            let _ht = read_bd_strict(r)?;
        }
        0x7f => {
            let _ah = r.read_bits(8)?;
            let _av = r.read_bits(8)?;
            let _c_bs = r.read_bit_short()?;
            let _c_u8 = r.read_bits(8)?;
            let _wf = read_bd_strict(r)?;
            let _ht = read_bd_strict(r)?;
        }
        _ => return None,
    }
    Some(())
}

fn read_sheet_cell_v2(
    r: &mut TchBitReader<'_>,
    fmt: u64,
    is_ac21: bool,
) -> Option<Option<String>> {
    if r.read_bits(8)? != fmt || r.read_bits(8)? != 0x80 {
        return None;
    }
    let mask = r.read_bits(8)?;
    let base = if fmt == 2 { 0x80 } else { 0x40 };
    if (mask & base) == 0 {
        return None;
    }
    let sub = mask & !base;
    let code = r.read_bits(2)?;
    match code {
        0 => {}
        1 | 2 => {
            let _ = r.read_bits(8)?;
        }
        3 => {
            let _ = r.read_bits(16)?;
        }
        _ => return None,
    }
    // Critical verified ordering: sub & 0x04 precedes wf (0x08) and ht (0x10).
    if (sub & 0x04) != 0 {
        let _s4 = r.read_bits(8)?;
    }
    if (sub & 0x08) != 0 {
        let _wf = read_bd_strict(r)?;
    }
    if (sub & 0x10) != 0 {
        let _ht = read_bd_strict(r)?;
    }
    if fmt == 2 && r.read_bits(8)? != 0 {
        return None;
    }
    if is_ac21 {
        Some(None)
    } else {
        read_gbk_tv(r)
    }
}

fn read_sheet_prefix(r: &mut TchBitReader<'_>, tag: u64) -> Option<u64> {
    let fmt = match tag {
        LEGACY_TAG_T5 => {
            if r.read_bits(8)? != 2 {
                return None;
            }
            r.read_bits(8)?
        }
        LEGACY_TAG_T6 => {
            if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM || r.read_bits(4)? != 0x04 {
                return None;
            }
            r.read_bits(8)?
        }
        LEGACY_TAG_T8 => {
            if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM
                || r.read_bits(8)? != SLOT_EMPTY
                || r.read_bits(6)? != 0x04
            {
                return None;
            }
            r.read_bits(8)?
        }
        LEGACY_TAG_06 => {
            if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM {
                return None;
            }
            let _tdb = read_tdb_map(r, 0)?;
            if r.read_bits(8)? != 0x04 {
                return None;
            }
            r.read_bits(8)?
        }
        _ => return None,
    };
    matches!(fmt, 1 | 2).then_some(fmt)
}

fn skip_sheet_defs(r: &mut TchBitReader<'_>, fmt: u64, is_t5: bool) -> Option<(usize, usize)> {
    let n_cols = read_idx(r, is_t5)?;
    for _ in 0..n_cols {
        if r.read_bits(8)? != 1 || r.read_bits(8)? != fmt {
            return None;
        }
        read_sheet_style(r)?;
        if fmt == 2 && r.read_bits(8)? != 0 {
            return None;
        }
        for _ in 0..3 {
            let _ = r.read_bits(8)?;
        }
        let _cw = read_bd_strict(r)?;
    }
    let n_rows = read_idx(r, is_t5)?;
    for _ in 0..n_rows {
        if r.read_bits(8)? != 1 || r.read_bits(8)? != 1 {
            return None;
        }
        let rc = r.read_bits(8)?;
        if rc == 1 {
            let _col = r.read_bit_short()?;
            let _lw = read_bd_strict(r)?;
        }
        let _rf = r.read_bits(8)?;
        let rh = read_bd_strict(r)?;
        if rh <= 0.0 {
            return None;
        }
        let _rz = r.read_bits(8)?;
    }
    Some((n_cols, n_rows))
}

fn read_sheet_merged(
    r: &mut TchBitReader<'_>,
    fmt: u64,
    is_t5: bool,
    is_ac21: bool,
    dims: (usize, usize),
) -> Option<(Vec<[usize; 4]>, Vec<Option<String>>)> {
    let n_merged_i = r.read_bit_short()?;
    if n_merged_i < 0 || n_merged_i as usize > MAX_SHEET_MERGED {
        return None;
    }
    let n_merged = n_merged_i as usize;
    let mut rects = Vec::with_capacity(n_merged);
    let mut texts = Vec::with_capacity(n_merged);
    for _ in 0..n_merged {
        texts.push(read_sheet_cell_v2(r, fmt, is_ac21)?);
        let _mf = r.read_bits(8)?;
        let (r0, c0, r1, c1) = (
            read_idx(r, is_t5)?,
            read_idx(r, is_t5)?,
            read_idx(r, is_t5)?,
            read_idx(r, is_t5)?,
        );
        if r0 > r1 || c0 > c1 || r1 >= dims.1 || c1 >= dims.0 {
            return None;
        }
        rects.push([r0, c0, r1, c1]);
    }
    Some((rects, texts))
}

fn decode_sheet(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ver: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if !matches!(ver, DxfVersion::AC1018 | DxfVersion::AC1021) {
        return None;
    }
    let (mut r, tag, scale) = open_after_scale(raw, ps)?;
    let fmt = read_sheet_prefix(&mut r, tag)?;
    let is_t5 = tag == LEGACY_TAG_T5;
    let is_ac21 = ver == DxfVersion::AC1021;
    read_sheet_style(&mut r)?;
    if fmt == 2 && r.read_bits(8)? != 0 {
        return None;
    }
    for _ in 0..3 {
        let _ = (r.read_bits(16)?, r.read_bit_short()?, read_bd_strict(&mut r)?);
    }
    let _b3_ab = r.read_bits(16)?;
    if r.read_bits(8)? == 1 {
        let _ = (r.read_bit_short()?, read_bd_strict(&mut r)?);
    }
    if r.read_bits(8)? != 4 {
        return None;
    }
    let _dh = read_bd_strict(&mut r)?;
    if r.read_bits(8)? != 2 || r.read_bits(8)? != fmt || r.read_bit_short()? != 0 || r.read_bits(8)? != fmt {
        return None;
    }
    read_sheet_style(&mut r)?;
    if fmt == 2 && r.read_bits(8)? != 0 {
        return None;
    }
    let mut title = if is_ac21 { None } else { read_gbk_tv(&mut r)? };
    if r.read_bits(8)? != 1 {
        return None;
    }
    let _f2 = r.read_bits(8)?;
    let (n_cols, n_rows) = skip_sheet_defs(&mut r, fmt, is_t5)?;
    let (merged, mut merged_texts) = read_sheet_merged(&mut r, fmt, is_t5, is_ac21, (n_cols, n_rows))?;
    let mut grid_texts = Vec::with_capacity(n_rows.saturating_mul(n_cols).min(4096));
    for ri in 0..n_rows {
        for ci in 0..n_cols {
            let in_merged = merged
                .iter()
                .position(|m| ri >= m[0] && ri <= m[2] && ci >= m[1] && ci <= m[3]);
            if let Some(mid) = in_merged {
                let expected = if fmt == 2 { 0x02 } else { 0x01 };
                if r.read_bits(8)? != expected || r.read_bit_short()? != (mid + 1) as i64 {
                    return None;
                }
            } else {
                grid_texts.push(read_sheet_cell_v2(&mut r, fmt, is_ac21)?);
            }
        }
    }
    let _dt = read_bd_strict(&mut r)?;
    if r.read_bits(8)? != 1 {
        return None;
    }
    let origin = read_bd3_bounded(&mut r)?;
    if is_ac21 {
        let ss = extract_ac1021_string_stream(raw)?;
        let expected_len = 1 + merged.len() + grid_texts.len();
        if ss.strings.len() != expected_len || r.position.checked_add(10)? != ss.ss_start {
            return None;
        }
        let clean = |s: &str| {
            let t = normalize_tarch_label_text(s).trim().to_string();
            (!t.is_empty()).then_some(t)
        };
        title = clean(&ss.strings[0]);
        merged_texts = ss.strings[1..1 + merged.len()].iter().map(|s| clean(s)).collect();
        grid_texts = ss.strings[1 + merged.len()..].iter().map(|s| clean(s)).collect();
    }
    let mut text_items: Vec<String> = merged_texts.into_iter().flatten().collect();
    text_items.extend(grid_texts.into_iter().flatten());
    let src = if is_ac21 {
        "tch_ac1021_t8_sheet"
    } else {
        "tch_ac1018_sheet"
    };
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Other, src);
    dec.center = Some([origin[0], origin[1]]);
    dec.start = Some([origin[0], origin[1]]);
    dec.label = title;
    dec.text_items = text_items;
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    dec.properties.insert("rows".to_string(), Some(n_rows.to_string()));
    dec.properties.insert("cols".to_string(), Some(n_cols.to_string()));
    dec.properties
        .insert("merged_count".to_string(), Some(merged.len().to_string()));
    dec.properties
        .insert("origin_corner_semantics".to_string(), Some("unverified".to_string()));
    Some(dec)
}

/// Entry point for legacy Tail Batches B & C (`TCH_DBHEQUIPMENT`, `TCH_CABLETRY`,
/// `TCH_EFITTING`, `TCH_SYMB_SECTION`, `TCH_SHEET`).
pub fn decode_legacy_tail(
    dxf_name: &str,
    raw: &[u8],
    payload_start: i64,
    version: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if payload_start < 0 {
        return None;
    }
    if dxf_name.eq_ignore_ascii_case("TCH_DBHEQUIPMENT") {
        return decode_dbhequipment(dxf_name, raw, payload_start, version);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_CABLETRY") {
        return decode_cabletry(dxf_name, raw, payload_start, version);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_EFITTING") {
        return decode_efitting(dxf_name, raw, payload_start, version);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_SYMB_SECTION") {
        return decode_symb_section(dxf_name, raw, payload_start, version);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_SHEET") {
        return decode_sheet(dxf_name, raw, payload_start, version);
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
    fn decodes_ac1018_dbhequipment_and_symb_section_with_non_nul_label() {
        let ps = 8i64;
        let mut w = BitWriter::new();
        w.push_zeros(ps as usize);
        w.push_u8(LEGACY_TAG_T8 as u8);
        w.push_bit_double(100.0);
        w.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        w.push_bits(0x02, 6);
        w.push_bit_short(1);
        w.push_bit_short(1);
        w.push_tv(b"TDBXDATAMAP_BLOCK_BEGIN_\0");
        w.push_tv(b"Pt0\0");
        w.push_bit_short(0x4005);
        w.push_bits(0, 16);
        w.push_bit_double(1234.0);
        w.push_bit_double(5678.0);
        w.push_bit_double(0.0);
        w.push_tv(b"S4\0");
        w.push_bit_short(0x08);
        w.push_tv(b"TEST\0");
        w.push_tv(b"TDBXDATAMAP_BLOCK_END_\0");
        w.push_bit_short(1);
        let eq = decode_legacy_tail("TCH_DBHEQUIPMENT", &w.into_bytes(), ps, DxfVersion::AC1018)
            .expect("dbhequipment");
        assert_eq!(eq.decoded_from, "tch_ac1018_t8_dbhequipment");
        assert_eq!(eq.center, Some([1234.0, 5678.0]));
        assert_eq!(eq.label.as_deref(), Some("TEST"));

        let mut ws = BitWriter::new();
        ws.push_zeros(ps as usize);
        ws.push_u8(LEGACY_TAG_04 as u8);
        ws.push_bit_double(100.0);
        ws.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        ws.push_u8(0x00);
        ws.push_bits(0x03, 4);
        ws.push_bit_double(5.0);
        ws.push_bits(0x9070, 16);
        ws.push_u8(0x10);
        ws.push_bits(0x01, 4);
        ws.push_bit_double(0.0);
        ws.push_u8(2);
        ws.push_raw_double(10.0);
        ws.push_raw_double(20.0);
        ws.push_raw_double(30.0);
        ws.push_raw_double(20.0);
        ws.push_tv(b"1");
        ws.push_raw_double(1110.0);
        ws.push_raw_double(20.0);
        ws.push_raw_double(1130.0);
        ws.push_raw_double(20.0);
        let sec = decode_legacy_tail("TCH_SYMB_SECTION", &ws.into_bytes(), ps, DxfVersion::AC1018)
            .expect("symb section");
        assert_eq!(sec.label.as_deref(), Some("1"));
        assert_eq!(sec.points.len(), 2);
        assert!(decode_legacy_tail("TCH_SHEET", &[], ps, DxfVersion::AC1024).is_none());

        // Regression [P2-1]: TCH_DBHEQUIPMENT dampers mix m and mm — fail closed on width/height/thickness.
        let mut wd2 = BitWriter::new();
        wd2.push_zeros(ps as usize);
        wd2.push_u8(LEGACY_TAG_T8 as u8);
        wd2.push_bit_double(100.0);
        wd2.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        wd2.push_bits(0x02, 6);
        wd2.push_bit_short(1);
        wd2.push_bit_short(1);
        wd2.push_tv(b"TDBXDATAMAP_BLOCK_BEGIN_\0");
        wd2.push_tv(b"Pt0\0");
        wd2.push_bit_short(0x4005);
        wd2.push_bits(0, 16);
        wd2.push_bit_double(10.0);
        wd2.push_bit_double(20.0);
        wd2.push_bit_double(0.0);
        wd2.push_tv(b"R2\0");
        wd2.push_bit_short(0x05);
        wd2.push_bit_double(1.0);
        wd2.push_tv(b"R3\0");
        wd2.push_bit_short(0x05);
        wd2.push_bit_double(250.0);
        wd2.push_tv(b"S4\0");
        wd2.push_bit_short(0x08);
        wd2.push_tv(&[0xb7, 0xe7, 0xb7, 0xa7, 0x00]); // GB18030 "风阀\0"
        wd2.push_tv(b"TDBXDATAMAP_BLOCK_END_\0");
        wd2.push_bit_short(1);
        let dmp2 = decode_legacy_tail("TCH_DBHEQUIPMENT", &wd2.into_bytes(), ps, DxfVersion::AC1018)
            .expect("gbk damper");
        assert_eq!(dmp2.width, None);
        assert_eq!(dmp2.height, None);
        assert_eq!(dmp2.properties.get("r2").and_then(|v| v.as_deref()), Some("1"));
        assert_eq!(dmp2.properties.get("r3").and_then(|v| v.as_deref()), Some("250"));
        assert_eq!(
            dmp2.properties.get("dim_unit").and_then(|v| v.as_deref()),
            Some("m_mixed_unverified")
        );
    }
}
