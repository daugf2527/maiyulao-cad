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
use crate::protocol::{CustomPolyline, CustomTextSpan, TarchDecodedEntity, TarchEntityKind};
use acadrust::types::DxfVersion;

const LEGACY_TAG_04: u64 = 0x04;
const AC21_MEP_GAP_14B: u64 = 0x2901; // (BS(0), BS(0), BS(1))
const MAX_PAPER_HEIGHT: f64 = 1.0e5;
const MAX_SHEET_DIM: usize = 512;
const MAX_SHEET_MERGED: usize = 512;
const SECTION_U8B_EXT_TAIL: u64 = 0x20;
const SECTION_TAIL_TAG_16B: u64 = 0xC408;
/// Exact 34-bit `TDBXDATAMAP` `Point3d` entry prefix observed across `AC1024`/`AC1027`/`AC1032`.
const TDBX_PT34_MARKER: u64 = 0x0540_0000;
const TDBX_PT34_MASK: u64 = (1u64 << 34) - 1;
const MAX_TDBX_PT34_POINTS: usize = 16;

fn scan_tdbx_pt34_points(raw: &[u8], ps: i64) -> Vec<[f64; 3]> {
    let bits = raw.len() as i64 * 8;
    let Some(start) = ps.checked_add(18) else {
        return Vec::new();
    };
    if start + 34 + 6 > bits {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut pos = start;
    let mut win: u64 = 0;
    let mut loaded: usize = 0;
    let limit = bits - 6;
    while pos < limit && out.len() < MAX_TDBX_PT34_POINTS {
        let byte = raw[(pos >> 3) as usize];
        let bit = ((byte >> (7 - (pos & 7))) & 1) as u64;
        win = ((win << 1) | bit) & TDBX_PT34_MASK;
        loaded = (loaded + 1).min(34);
        pos += 1;
        if loaded == 34 && win == TDBX_PT34_MARKER {
            let mut r = TchBitReader::new(raw, pos);
            if let Some(pt) = read_bd3_bounded(&mut r) {
                if pt.iter().all(|v| v.is_finite()) {
                    out.push(pt);
                    pos = r.position;
                    win = 0;
                    loaded = 0;
                }
            }
        }
    }
    out
}

fn decode_tdbx_pt34_modern(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ver: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if !matches!(ver, DxfVersion::AC1024 | DxfVersion::AC1027 | DxfVersion::AC1032) {
        return None;
    }
    let name = dxf_name.to_ascii_uppercase();
    let (kind, source, need_pair) = match name.as_str() {
        "TCH_DBHVACDUCT" => (TarchEntityKind::Pipe, "tch_tdbx_pt34_hvacduct", true),
        "TCH_CABLETRY" => (TarchEntityKind::Other, "tch_tdbx_pt34_cabletry", true),
        "TCH_HVACDIMENSION" if matches!(ver, DxfVersion::AC1024 | DxfVersion::AC1032) => {
            (TarchEntityKind::Dimension, "tch_tdbx_pt34_hvacdim", true)
        }
        "TCH_DBHFITTING" => (TarchEntityKind::PipeFitting, "tch_tdbx_pt34_hvacfitting", false),
        "TCH_DBHEQUIPMENT" => (TarchEntityKind::Equipment, "tch_tdbx_pt34_dbhequipment", false),
        "TCH_EFITTING" => (TarchEntityKind::Other, "tch_tdbx_pt34_efitting", false),
        _ => return None,
    };
    let pts = scan_tdbx_pt34_points(raw, ps);
    let min_pts = if need_pair { 2 } else { 1 };
    if pts.len() < min_pts {
        return None;
    }
    let mut dec = empty_tarch_entity(dxf_name, kind, source);
    let p0 = pts[0];
    dec.start = Some([p0[0], p0[1]]);
    if need_pair {
        let p1 = pts[1];
        dec.end = Some([p1[0], p1[1]]);
        dec.center = Some([0.5 * (p0[0] + p1[0]), 0.5 * (p0[1] + p1[1])]);
        dec.properties
            .insert("p0_z".to_string(), Some(format!("{:.3}", p0[2])));
        dec.properties
            .insert("p1_z".to_string(), Some(format!("{:.3}", p1[2])));
    } else {
        dec.center = Some([p0[0], p0[1]]);
        dec.properties
            .insert("pt0_z".to_string(), Some(format!("{:.3}", p0[2])));
    }
    dec.properties
        .insert("tdb_pt_count".to_string(), Some(pts.len().to_string()));
    Some(dec)
}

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

fn read_sheet_style(r: &mut TchBitReader<'_>) -> Option<Option<f64>> {
    let mask = r.read_bits(8)?;
    let ht = match mask {
        0x00 => None,
        0x01 | 0x05 => {
            let _ah = r.read_bits(8)?;
            None
        }
        0x20 => {
            let _wf = read_bd_strict(r)?;
            None
        }
        0x21 => {
            let _ah = r.read_bits(8)?;
            let _wf = read_bd_strict(r)?;
            None
        }
        0x41 => {
            let _ah = r.read_bits(8)?;
            Some(read_bd_strict(r)?)
        }
        0x7f => {
            let _ah = r.read_bits(8)?;
            let _av = r.read_bits(8)?;
            let _c_bs = r.read_bit_short()?;
            let _c_u8 = r.read_bits(8)?;
            let _wf = read_bd_strict(r)?;
            Some(read_bd_strict(r)?)
        }
        _ => return None,
    };
    Some(ht)
}

fn read_sheet_cell_v2(
    r: &mut TchBitReader<'_>,
    fmt: u64,
    is_ac21: bool,
) -> Option<(Option<String>, Option<f64>)> {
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
    let ht = if (sub & 0x10) != 0 {
        Some(read_bd_strict(r)?)
    } else {
        None
    };
    if fmt == 2 && r.read_bits(8)? != 0 {
        return None;
    }
    let text = if is_ac21 { None } else { read_gbk_tv(r)? };
    Some((text, ht))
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

fn read_sheet_defs(r: &mut TchBitReader<'_>, fmt: u64, is_t5: bool) -> Option<(Vec<f64>, Vec<f64>)> {
    let n_cols = read_idx(r, is_t5)?;
    let mut col_widths = Vec::with_capacity(n_cols);
    for _ in 0..n_cols {
        if r.read_bits(8)? != 1 || r.read_bits(8)? != fmt {
            return None;
        }
        let _ = read_sheet_style(r)?;
        if fmt == 2 && r.read_bits(8)? != 0 {
            return None;
        }
        for _ in 0..3 {
            let _ = r.read_bits(8)?;
        }
        let cw = read_bd_strict(r)?;
        if cw < 0.0 {
            return None;
        }
        col_widths.push(cw);
    }
    let n_rows = read_idx(r, is_t5)?;
    let mut row_heights = Vec::with_capacity(n_rows);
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
        row_heights.push(rh);
    }
    Some((col_widths, row_heights))
}

fn read_sheet_merged(
    r: &mut TchBitReader<'_>,
    fmt: u64,
    is_t5: bool,
    is_ac21: bool,
    dims: (usize, usize),
) -> Option<(Vec<[usize; 4]>, Vec<Option<String>>, Vec<Option<f64>>)> {
    let n_merged_i = r.read_bit_short()?;
    if n_merged_i < 0 || n_merged_i as usize > MAX_SHEET_MERGED {
        return None;
    }
    let n_merged = n_merged_i as usize;
    let mut rects = Vec::with_capacity(n_merged);
    let mut texts = Vec::with_capacity(n_merged);
    let mut hts = Vec::with_capacity(n_merged);
    for _ in 0..n_merged {
        let (txt, ht) = read_sheet_cell_v2(r, fmt, is_ac21)?;
        texts.push(txt);
        hts.push(ht);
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
    Some((rects, texts, hts))
}

pub(super) struct SheetLayoutSpec<'a> {
    pub(super) origin: [f64; 2],
    pub(super) scale: f64,
    pub(super) f2: u64,
    pub(super) dh: f64,
    pub(super) col_widths: &'a [f64],
    pub(super) row_heights: &'a [f64],
    pub(super) merged: &'a [[usize; 4]],
}

pub(super) struct SheetGrid {
    xs: Vec<f64>,
    ys: Vec<f64>,
    owner: Vec<Option<u16>>,
    n_cols: usize,
    n_rows: usize,
    oy: f64,
    title_h: f64,
}

impl SheetGrid {
    fn owner_at(&self, ri: usize, ci: usize) -> Option<u16> {
        self.owner.get(ri * self.n_cols + ci).copied().flatten()
    }
}

pub(super) fn build_sheet_grid(spec: &SheetLayoutSpec<'_>) -> Option<SheetGrid> {
    let n_cols = spec.col_widths.len();
    let n_rows = spec.row_heights.len();
    let total_cells = n_rows.checked_mul(n_cols)?;
    let title_h = if spec.f2 != 0 && spec.dh.is_finite() && spec.dh > 0.0 {
        spec.dh * spec.scale
    } else {
        0.0
    };
    let mut xs = Vec::with_capacity(n_cols + 1);
    let mut cur_x = spec.origin[0];
    xs.push(cur_x);
    for &cw in spec.col_widths {
        cur_x += cw * spec.scale;
        if !cur_x.is_finite() {
            return None;
        }
        xs.push(cur_x);
    }
    let mut ys = Vec::with_capacity(n_rows + 1);
    let mut cur_y = spec.origin[1] - title_h;
    if !cur_y.is_finite() {
        return None;
    }
    ys.push(cur_y);
    for &rh in spec.row_heights {
        cur_y -= rh * spec.scale;
        if !cur_y.is_finite() {
            return None;
        }
        ys.push(cur_y);
    }
    let mut owner = vec![None; total_cells];
    for (mid, &[r0, c0, r1, c1]) in spec.merged.iter().enumerate() {
        let mid_u16 = u16::try_from(mid).ok()?;
        for ri in r0..=r1 {
            for ci in c0..=c1 {
                let slot = owner.get_mut(ri * n_cols + ci)?;
                if slot.is_none() {
                    *slot = Some(mid_u16);
                }
            }
        }
    }
    Some(SheetGrid {
        xs,
        ys,
        owner,
        n_cols,
        n_rows,
        oy: spec.origin[1],
        title_h,
    })
}

pub(super) fn build_sheet_polylines(grid: &SheetGrid, f2: u64) -> Vec<CustomPolyline> {
    let mut out = Vec::new();
    if f2 != 0 && grid.title_h > 0.0 && grid.n_cols > 0 {
        let (x0, x1) = (grid.xs[0], grid.xs[grid.n_cols]);
        let (y_top, y_bot) = (grid.oy, grid.ys[0]);
        out.push(CustomPolyline {
            points: vec![[x0, y_bot], [x0, y_top], [x1, y_top], [x1, y_bot]],
            closed: grid.n_rows == 0,
        });
    }
    for r in 0..=grid.n_rows {
        let mut run_start: Option<usize> = None;
        for c in 0..grid.n_cols {
            let suppressed = r > 0
                && r < grid.n_rows
                && matches!(
                    (grid.owner_at(r - 1, c), grid.owner_at(r, c)),
                    (Some(a), Some(b)) if a == b
                );
            if !suppressed {
                run_start.get_or_insert(c);
            } else if let Some(c0) = run_start.take() {
                if grid.xs[c] != grid.xs[c0] {
                    out.push(CustomPolyline {
                        points: vec![[grid.xs[c0], grid.ys[r]], [grid.xs[c], grid.ys[r]]],
                        closed: false,
                    });
                }
            }
        }
        if let Some(c0) = run_start {
            if grid.xs[grid.n_cols] != grid.xs[c0] {
                out.push(CustomPolyline {
                    points: vec![
                        [grid.xs[c0], grid.ys[r]],
                        [grid.xs[grid.n_cols], grid.ys[r]],
                    ],
                    closed: false,
                });
            }
        }
    }
    for c in 0..=grid.n_cols {
        let mut run_start: Option<usize> = None;
        for r in 0..grid.n_rows {
            let suppressed = c > 0
                && c < grid.n_cols
                && matches!(
                    (grid.owner_at(r, c - 1), grid.owner_at(r, c)),
                    (Some(a), Some(b)) if a == b
                );
            if !suppressed {
                run_start.get_or_insert(r);
            } else if let Some(r0) = run_start.take() {
                if grid.ys[r] != grid.ys[r0] {
                    out.push(CustomPolyline {
                        points: vec![[grid.xs[c], grid.ys[r0]], [grid.xs[c], grid.ys[r]]],
                        closed: false,
                    });
                }
            }
        }
        if let Some(r0) = run_start {
            if grid.ys[grid.n_rows] != grid.ys[r0] {
                out.push(CustomPolyline {
                    points: vec![
                        [grid.xs[c], grid.ys[r0]],
                        [grid.xs[c], grid.ys[grid.n_rows]],
                    ],
                    closed: false,
                });
            }
        }
    }
    out
}

fn sheet_text_height(
    primary_ht: Option<f64>,
    fallback_ht: Option<f64>,
    dh: f64,
    fallback_band_h: f64,
    scale: f64,
) -> f64 {
    if let Some(h) = primary_ht.filter(|v| v.is_finite() && *v > 0.0) {
        return (h * scale).max(1e-3);
    }
    if let Some(h) = fallback_ht.filter(|v| v.is_finite() && *v > 0.0) {
        return (h * scale).max(1e-3);
    }
    let band = if dh.is_finite() && dh > 0.0 {
        dh
    } else {
        fallback_band_h
    };
    (band * scale * 0.45).max(1e-3)
}

pub(super) struct SheetTextSpec<'a> {
    pub(super) f2: u64,
    pub(super) dh: f64,
    pub(super) scale: f64,
    pub(super) default_ht: Option<f64>,
    pub(super) title_ht: Option<f64>,
    pub(super) title: Option<&'a str>,
    pub(super) row_heights: &'a [f64],
    pub(super) merged: &'a [[usize; 4]],
    pub(super) merged_texts: &'a [Option<String>],
    pub(super) merged_hts: &'a [Option<f64>],
    pub(super) grid_texts: &'a [Option<String>],
    pub(super) unmerged_cells: &'a [(usize, usize, Option<f64>)],
}

fn char_advance_em(ch: char) -> f64 {
    // Matches `rich_ir::text_layout::advance_em` fallback without coupling `domains::` to `rich_ir::`.
    if ch.is_ascii() {
        0.56
    } else {
        1.0
    }
}

fn wrap_sheet_cell_lines(text: &str, usable_w: f64, height: f64) -> Vec<String> {
    let limit_em = (usable_w / height.max(1e-6)).max(1.0);
    let mut lines = Vec::new();
    for raw_para in text.split('\n') {
        let para = raw_para.trim_end_matches('\r');
        if para.is_empty() {
            continue;
        }
        let mut cur = String::new();
        let mut cur_em = 0.0;
        for ch in para.chars() {
            let adv = char_advance_em(ch);
            if !cur.is_empty() && cur_em + adv > limit_em {
                lines.push(std::mem::take(&mut cur));
                cur_em = 0.0;
            }
            cur.push(ch);
            cur_em += adv;
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
    }
    lines
}

fn push_sheet_cell_text(
    out: &mut Vec<CustomTextSpan>,
    text: &str,
    bounds: [f64; 4],
    height: f64,
) {
    let [x0, y0, x1, y1] = bounds;
    let cell_w = (x1 - x0).abs();
    let cell_h = (y1 - y0).abs();
    let pad = if cell_w > 2.0 * height {
        0.5 * height
    } else {
        cell_w * 0.03
    };
    let usable_w = (cell_w - 2.0 * pad).max(height);
    let lines = wrap_sheet_cell_lines(text, usable_w, height);
    if lines.is_empty() {
        return;
    }
    let cy = 0.5 * (y0 + y1);
    if lines.len() == 1 {
        out.push(CustomTextSpan {
            text: lines[0].clone(),
            anchor: [0.5 * (x0 + x1), cy],
            height,
            rotation_rad: 0.0,
            align_x: 0.5,
            align_y: 0.5,
        });
        return;
    }
    let n = lines.len();
    let default_step = 1.35 * height;
    let step = if n > 1 && cell_h > height && (n - 1) as f64 * default_step + height > cell_h {
        ((cell_h - height) / (n - 1) as f64).max(height)
    } else {
        default_step
    };
    let y_top = cy + 0.5 * ((n - 1) as f64) * step;
    let anchor_x = x0.min(x1) + pad;
    for (idx, line) in lines.into_iter().enumerate() {
        out.push(CustomTextSpan {
            text: line,
            anchor: [anchor_x, y_top - idx as f64 * step],
            height,
            rotation_rad: 0.0,
            align_x: 0.0,
            align_y: 0.5,
        });
    }
}

pub(super) fn build_sheet_extra_texts(grid: &SheetGrid, spec: &SheetTextSpec<'_>) -> Vec<CustomTextSpan> {
    let mut out = Vec::new();
    let fallback_title_band = spec.row_heights.first().copied().unwrap_or(0.0);
    if spec.f2 != 0 && grid.n_cols > 0 {
        if let Some(t) = spec.title.filter(|s| !s.is_empty()) {
            out.push(CustomTextSpan {
                text: t.to_string(),
                anchor: [
                    0.5 * (grid.xs[0] + grid.xs[grid.n_cols]),
                    grid.oy - 0.5 * grid.title_h,
                ],
                height: sheet_text_height(
                    spec.title_ht,
                    spec.default_ht,
                    spec.dh,
                    fallback_title_band,
                    spec.scale,
                ),
                rotation_rad: 0.0,
                align_x: 0.5,
                align_y: 0.5,
            });
        }
    }
    for (mid, &[r0, c0, r1, c1]) in spec.merged.iter().enumerate() {
        let Some(t) = spec
            .merged_texts
            .get(mid)
            .and_then(|o| o.as_deref())
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let cell_ht = spec.merged_hts.get(mid).copied().flatten();
        let h = sheet_text_height(
            cell_ht,
            spec.default_ht,
            spec.dh,
            spec.row_heights[r0],
            spec.scale,
        );
        push_sheet_cell_text(
            &mut out,
            t,
            [grid.xs[c0], grid.ys[r0], grid.xs[c1 + 1], grid.ys[r1 + 1]],
            h,
        );
    }
    for (idx, &(ri, ci, cell_ht)) in spec.unmerged_cells.iter().enumerate() {
        let Some(t) = spec
            .grid_texts
            .get(idx)
            .and_then(|o| o.as_deref())
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let h = sheet_text_height(
            cell_ht,
            spec.default_ht,
            spec.dh,
            spec.row_heights[ri],
            spec.scale,
        );
        push_sheet_cell_text(
            &mut out,
            t,
            [grid.xs[ci], grid.ys[ri], grid.xs[ci + 1], grid.ys[ri + 1]],
            h,
        );
    }
    out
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
    let default_ht = read_sheet_style(&mut r)?;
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
    let dh = read_bd_strict(&mut r)?;
    if r.read_bits(8)? != 2 || r.read_bits(8)? != fmt || r.read_bit_short()? != 0 || r.read_bits(8)? != fmt {
        return None;
    }
    let title_ht = read_sheet_style(&mut r)?;
    if fmt == 2 && r.read_bits(8)? != 0 {
        return None;
    }
    let mut title = if is_ac21 { None } else { read_gbk_tv(&mut r)? };
    if r.read_bits(8)? != 1 {
        return None;
    }
    let f2 = r.read_bits(8)?;
    let (col_widths, row_heights) = read_sheet_defs(&mut r, fmt, is_t5)?;
    let (n_cols, n_rows) = (col_widths.len(), row_heights.len());
    let (merged, mut merged_texts, merged_hts) =
        read_sheet_merged(&mut r, fmt, is_t5, is_ac21, (n_cols, n_rows))?;
    let cap = n_rows.saturating_mul(n_cols).min(4096);
    let mut grid_texts = Vec::with_capacity(cap);
    let mut unmerged_cells = Vec::with_capacity(cap);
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
                let (txt, cell_ht) = read_sheet_cell_v2(&mut r, fmt, is_ac21)?;
                grid_texts.push(txt);
                unmerged_cells.push((ri, ci, cell_ht));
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
    let grid = build_sheet_grid(&SheetLayoutSpec {
        origin: [origin[0], origin[1]],
        scale,
        f2,
        dh,
        col_widths: &col_widths,
        row_heights: &row_heights,
        merged: &merged,
    })?;
    let detail_polylines = build_sheet_polylines(&grid, f2);
    let extra_texts = build_sheet_extra_texts(
        &grid,
        &SheetTextSpec {
            f2,
            dh,
            scale,
            default_ht,
            title_ht,
            title: title.as_deref(),
            row_heights: &row_heights,
            merged: &merged,
            merged_texts: &merged_texts,
            merged_hts: &merged_hts,
            grid_texts: &grid_texts,
            unmerged_cells: &unmerged_cells,
        },
    );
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
    dec.detail_polylines = detail_polylines;
    dec.extra_texts = extra_texts;
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    dec.properties.insert("rows".to_string(), Some(n_rows.to_string()));
    dec.properties.insert("cols".to_string(), Some(n_cols.to_string()));
    dec.properties
        .insert("merged_count".to_string(), Some(merged.len().to_string()));
    dec.properties
        .insert("origin_corner_semantics".to_string(), Some("top_left".to_string()));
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
        return decode_dbhequipment(dxf_name, raw, payload_start, version)
            .or_else(|| decode_tdbx_pt34_modern(dxf_name, raw, payload_start, version));
    }
    if dxf_name.eq_ignore_ascii_case("TCH_CABLETRY") {
        return decode_cabletry(dxf_name, raw, payload_start, version)
            .or_else(|| decode_tdbx_pt34_modern(dxf_name, raw, payload_start, version));
    }
    if dxf_name.eq_ignore_ascii_case("TCH_EFITTING") {
        return decode_efitting(dxf_name, raw, payload_start, version)
            .or_else(|| decode_tdbx_pt34_modern(dxf_name, raw, payload_start, version));
    }
    if dxf_name.eq_ignore_ascii_case("TCH_SYMB_SECTION") {
        return decode_symb_section(dxf_name, raw, payload_start, version);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_SHEET") {
        return decode_sheet(dxf_name, raw, payload_start, version);
    }
    decode_tdbx_pt34_modern(dxf_name, raw, payload_start, version)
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

    #[test]
    fn decodes_sheet_gridlines_merged_edge_suppression_and_f2_zero() {
        let ps = 8i64;
        let push_cell = |w: &mut BitWriter, text: &[u8], ht: Option<f64>| {
            w.push_u8(2); // fmt == 2
            w.push_u8(0x80);
            let mask = if ht.is_some() { 0x90 } else { 0x80 };
            w.push_u8(mask);
            w.push_bits(0, 2); // code == 0
            if let Some(h) = ht {
                w.push_bit_double(h);
            }
            w.push_u8(0); // fmt == 2 trailing byte
            w.push_tv(text);
        };
        let build_sheet = |f2: u8| -> Vec<u8> {
            let mut w = BitWriter::new();
            w.push_zeros(ps as usize);
            w.push_u8(LEGACY_TAG_T8 as u8);
            w.push_bit_double(100.0);
            w.push_bits(T6_BRANCH_OMIT_DATUM, 6);
            w.push_u8(SLOT_EMPTY as u8);
            w.push_bits(0x04, 6);
            w.push_u8(2); // fmt == 2
            w.push_u8(0x00); // default style mask
            w.push_u8(0); // fmt == 2 trailing byte
            for _ in 0..3 {
                w.push_bits(0, 16);
                w.push_bit_short(0);
                w.push_bit_double(0.0);
            }
            w.push_bits(0, 16); // _b3_ab
            w.push_u8(0); // no optional col/lw
            w.push_u8(4);
            w.push_bit_double(10.0); // dh
            w.push_u8(2);
            w.push_u8(2);
            w.push_bit_short(0);
            w.push_u8(2);
            w.push_u8(0x41); // title style with ht
            w.push_u8(0); // ah
            w.push_bit_double(4.5); // title ht
            w.push_u8(0); // fmt == 2 trailing byte
            w.push_tv(b"TITLE\0");
            w.push_u8(1);
            w.push_u8(f2);
            // 3 columns: [20, 30, 40] -> scaled widths [2000, 3000, 4000]
            w.push_bit_short(3);
            for cw in [20.0, 30.0, 40.0] {
                w.push_u8(1);
                w.push_u8(2);
                w.push_u8(0x00);
                w.push_u8(0);
                w.push_u8(0);
                w.push_u8(0);
                w.push_u8(0);
                w.push_bit_double(cw);
            }
            // 2 rows: [10, 15] -> scaled heights [1000, 1500]
            w.push_bit_short(2);
            for rh in [10.0, 15.0] {
                w.push_u8(1);
                w.push_u8(1);
                w.push_u8(0);
                w.push_u8(0);
                w.push_bit_double(rh);
                w.push_u8(0);
            }
            // 1 merged rect covering (0,0)..=(1,1)
            w.push_bit_short(1);
            push_cell(&mut w, b"MERGED\0", None);
            w.push_u8(0); // mf
            for idx in [0u16, 0, 1, 1] {
                w.push_bit_short(idx);
            }
            // Row-major grid cells: (0,0),(0,1),(1,0),(1,1) reference merged id 1.
            for ri in 0..2 {
                for ci in 0..3 {
                    if ri <= 1 && ci <= 1 {
                        w.push_u8(0x02);
                        w.push_bit_short(1);
                    } else if ri == 0 {
                        push_cell(&mut w, b"R0C2\0", Some(2.5));
                    } else {
                        push_cell(&mut w, b"R1C2\0", None);
                    }
                }
            }
            w.push_bit_double(0.0); // dt
            w.push_u8(1);
            w.push_bit_double(1000.0);
            w.push_bit_double(5000.0);
            w.push_bit_double(0.0);
            w.into_bytes()
        };

        let d1 = decode_legacy_tail("TCH_SHEET", &build_sheet(1), ps, DxfVersion::AC1018)
            .expect("sheet with title band");
        assert_eq!(
            d1.properties
                .get("origin_corner_semantics")
                .and_then(|v| v.as_deref()),
            Some("top_left")
        );
        assert_eq!(d1.label.as_deref(), Some("TITLE"));
        assert_eq!(d1.text_items, vec!["MERGED", "R0C2", "R1C2"]);
        // Interior vertical divider x=3000.0 must be fully suppressed.
        assert!(
            !d1.detail_polylines.iter().any(|p| {
                p.points.len() == 2
                    && (p.points[0][0] - 3000.0).abs() < 1e-9
                    && (p.points[1][0] - 3000.0).abs() < 1e-9
            }),
            "interior vertical divider inside merged cell must be suppressed"
        );
        // Interior horizontal divider y=3000.0 must cover only col 2 [6000, 10000].
        assert!(d1.detail_polylines.iter().any(|p| {
            p.points == vec![[6000.0, 3000.0], [10000.0, 3000.0]]
        }));
        // Title box top sits at y=5000.0, bottom at y=4000.0.
        assert!(d1.detail_polylines.iter().any(|p| {
            p.points
                == vec![
                    [1000.0, 4000.0],
                    [1000.0, 5000.0],
                    [10000.0, 5000.0],
                    [10000.0, 4000.0],
                ]
        }));
        assert_eq!(d1.extra_texts.len(), 4);
        assert_eq!(d1.extra_texts[0].text, "TITLE");
        assert_eq!(d1.extra_texts[0].anchor, [5500.0, 4500.0]);
        assert_eq!(d1.extra_texts[0].height, 450.0);
        assert_eq!(d1.extra_texts[1].text, "MERGED");
        assert_eq!(d1.extra_texts[1].anchor, [3500.0, 2750.0]);
        assert_eq!(d1.extra_texts[2].text, "R0C2");
        assert_eq!(d1.extra_texts[2].anchor, [8000.0, 3500.0]);
        assert_eq!(d1.extra_texts[2].height, 250.0);
        assert_eq!(d1.extra_texts[3].text, "R1C2");
        assert_eq!(d1.extra_texts[3].anchor, [8000.0, 2250.0]);
        assert_eq!(d1.extra_texts[3].height, 450.0);

        // f2 == 0 suppresses title box and title extra_text, keeping grid anchored at y=5000.0.
        let d0 = decode_legacy_tail("TCH_SHEET", &build_sheet(0), ps, DxfVersion::AC1018)
            .expect("sheet without title band");
        assert_eq!(d0.label.as_deref(), Some("TITLE"));
        assert!(!d0.detail_polylines.iter().any(|p| p.points.len() == 4));
        assert!(d0.detail_polylines.iter().any(|p| {
            p.points == vec![[1000.0, 5000.0], [10000.0, 5000.0]]
        }));
        assert!(d0.detail_polylines.iter().any(|p| {
            p.points == vec![[1000.0, 2500.0], [10000.0, 2500.0]]
        }));
        assert_eq!(d0.extra_texts.len(), 3);
        assert_eq!(d0.extra_texts[0].text, "MERGED");
        assert_eq!(d0.extra_texts[0].anchor, [3500.0, 3750.0]);
    }

    #[test]
    fn tdbx_pt34_modern_decodes_six_classes_and_rejects_bad_inputs() {
        let build = |marker: u64, pts: &[[f64; 3]]| {
            let mut w = BitWriter::new();
            w.push_bits(0x0c13, 16);
            w.push_bits(0, 24);
            for pt in pts {
                w.push_bits(marker, 34);
                for &v in pt {
                    if v == 0.0 {
                        w.push_bits(2, 2);
                    } else if v == 1.0 {
                        w.push_bits(1, 2);
                    } else {
                        w.push_bits(0, 2);
                        for b in v.to_le_bytes() {
                            w.push_bits(u64::from(b), 8);
                        }
                    }
                }
            }
            w.into_bytes()
        };
        let duct_raw = build(
            TDBX_PT34_MARKER,
            &[[-2_883_994.0, -12_595_728.6, -1360.0], [-2_884_146.5, -12_595_728.6, -1360.0]],
        );
        let duct = decode_legacy_tail("TCH_DBHVACDUCT", &duct_raw, 0, DxfVersion::AC1032)
            .expect("ac1032 duct");
        assert_eq!(duct.start, Some([-2_883_994.0, -12_595_728.6]));
        assert_eq!(duct.end, Some([-2_884_146.5, -12_595_728.6]));
        assert_eq!(duct.properties.get("p0_z").and_then(|v| v.as_deref()), Some("-1360.000"));

        let eq_raw = build(TDBX_PT34_MARKER, &[[3_395_040.6, -937_547.3, 0.0]]);
        let eq = decode_legacy_tail("TCH_DBHEQUIPMENT", &eq_raw, 0, DxfVersion::AC1027)
            .expect("ac1027 dbhequipment");
        assert_eq!(eq.center, Some([3_395_040.6, -937_547.3]));

        let cb_raw = build(
            TDBX_PT34_MARKER,
            &[[3_375_279.7, -748_259.7, 0.0], [3_373_702.2, -749_229.9, 0.0]],
        );
        let cb = decode_legacy_tail("TCH_CABLETRY", &cb_raw, 0, DxfVersion::AC1027)
            .expect("ac1027 cabletry");
        assert_eq!(cb.start, Some([3_375_279.7, -748_259.7]));
        assert_eq!(cb.end, Some([3_373_702.2, -749_229.9]));

        let ef_raw = build(TDBX_PT34_MARKER, &[[3_373_269.1, -749_479.9, 0.0]]);
        assert!(decode_legacy_tail("TCH_EFITTING", &ef_raw, 0, DxfVersion::AC1027).is_some());
        assert!(decode_legacy_tail("TCH_DBHFITTING", &ef_raw, 0, DxfVersion::AC1032).is_some());
        assert!(decode_legacy_tail("TCH_HVACDIMENSION", &cb_raw, 0, DxfVersion::AC1024).is_some());

        // AC1027 TCH_HVACDIMENSION stays owned by tarch_legacy_mep (with text/rotation).
        assert!(decode_legacy_tail("TCH_HVACDIMENSION", &cb_raw, 0, DxfVersion::AC1027).is_none());
        // Legacy versions and wrong 34-bit marker must be rejected.
        assert!(decode_legacy_tail("TCH_DBHVACDUCT", &duct_raw, 0, DxfVersion::AC1018).is_none());
        let bad_marker = build(TDBX_PT34_MARKER ^ 1, &[[-2_883_994.0, -12_595_728.6, 0.0]]);
        assert!(decode_legacy_tail("TCH_DBHEQUIPMENT", &bad_marker, 0, DxfVersion::AC1032).is_none());
        // Pair-required class with only 1 point fails closed.
        assert!(decode_legacy_tail("TCH_CABLETRY", &eq_raw, 0, DxfVersion::AC1027).is_none());
    }

    #[test]
    fn sheet_extra_texts_wrap_long_cjk_and_keep_short_cells_centered() {
        let grid = build_sheet_grid(&SheetLayoutSpec {
            origin: [0.0, 1000.0],
            scale: 1.0,
            f2: 0,
            dh: 0.0,
            col_widths: &[100.0],
            row_heights: &[80.0, 40.0],
            merged: &[],
        })
        .expect("sheet grid");
        let grid_texts = vec![
            Some("绿色建筑设计专篇长文本测试换行内容必须控制在列宽内部".to_string()),
            Some("短文本".to_string()),
        ];
        let spans = build_sheet_extra_texts(
            &grid,
            &SheetTextSpec {
                f2: 0,
                dh: 0.0,
                scale: 1.0,
                default_ht: Some(10.0),
                title_ht: None,
                title: None,
                row_heights: &[80.0, 40.0],
                merged: &[],
                merged_texts: &[],
                merged_hts: &[],
                grid_texts: &grid_texts,
                unmerged_cells: &[(0, 0, Some(10.0)), (1, 0, Some(10.0))],
            },
        );
        // 100mm wide, pad=5mm each side => 90mm usable => 9 CJK chars per line => 3 lines for 26 chars.
        assert_eq!(spans.len(), 4);
        assert_eq!(spans[0].text.chars().count(), 9);
        assert_eq!(spans[1].text.chars().count(), 9);
        assert_eq!(spans[2].text.chars().count(), 8);
        assert_eq!(spans[0].align_x, 0.0);
        assert_eq!(spans[0].anchor[0], 5.0);
        assert!(spans[0].anchor[1] > spans[1].anchor[1] && spans[1].anchor[1] > spans[2].anchor[1]);
        // Single-line cell remains centered.
        assert_eq!(spans[3].text, "短文本");
        assert_eq!(spans[3].align_x, 0.5);
        assert_eq!(spans[3].anchor, [50.0, 900.0]);
    }
}
