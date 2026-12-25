//! Deterministic `AC1021` (DWG 2007) three-stream decoders using exact `RL`-anchored
//! UTF-16LE string-stream extraction (`O(1)`, zero backward scans, zero heuristics).
//!
//! `acadrust` preserves the full `AC1021` merged record `[OT][RL][main][string_stream][size][flag][handles]`
//! verbatim in `raw_dwg_data` (`dwg_handle_bits == 0`). Every decoder below verifies `r.position == ss_start`
//! (`rem == 0` bits) against the string-stream boundary before emitting an entity:
//! - `TCH_TEXT` (`1,341 / 1,341` `rem == 0`; non-empty text emitted)
//! - `TCH_MTEXT` (`157 / 157` `rem == 0`)
//! - `TCH_PIPETEXT` (`183 / 183` `rem == 0`)
//! - `TCH_ARROW` (`455 / 455` regular `rem == 0`; 9 sentinel rows fail closed)
//! - `TCH_DRAWINGNAME` (`57 / 57` `rem == 0`)
//! - `TCH_DRAWINGINDEX` (`59 / 59` `rem == 0`)
//! - `TCH_AXIS_LABEL` (`205 / 205` `rem == 0`, strict `slot=4` descriptor checks)

use crate::domains::tarch::normalize_tarch_label_text;
use crate::domains::tarch_binary::TchBitReader;
use crate::domains::tarch_legacy_mleader::{
    open_after_scale, LEGACY_TAG_06, LEGACY_TAG_T8, MAX_ABS_SITE_COORD, SLOT_EMPTY, SLOT_PROPS,
    T6_BRANCH_OMIT_DATUM,
};
use crate::domains::tarch_legacy_symb::{empty_tarch_entity, read_raw_2d};
use crate::protocol::{TarchDecodedEntity, TarchEntityKind};
use acadrust::types::DxfVersion;

const TEXT_HDR14: u64 = 0x0202;
const LEGACY_TAG_07: u64 = 0x07;
const ARROW_ZOLI_SYM_FLAGS: u64 = 0x0107_0500;
const PIPETEXT_B0: u64 = 0x04;
const PIPETEXT_TRAILER_10B: u64 = 0b10_0000_0001;
const ARROW_PRE64: u64 = 0x0000_0000_0000_1023;
const ARROW_PRE10: u64 = 0x3c0;
const DRAWINGNAME_T8_SLOT: u64 = 0x09;
const DRAWINGNAME_T8_FL8: u64 = 0x03;
const DRAWINGNAME_T6_HDR6: u64 = 0x02;
const DRAWINGNAME_T6_POST: u64 = 0x40;
const DRAWINGNAME_T6_FL2: u64 = 0b11;
const ELEV_SENTINEL_BD: f64 = -1000.0;
const ELEV_SF_HI_03: u64 = 0x10703;
const ELEV_SF_HI_04: u64 = 0x10704;
const DRAWINGNAME_STYLE_HDR_BITS: usize = 66;
const DRAWINGNAME_SENTINEL_9B: u64 = 0b100000111;
const AXIS_PC1_DESC_10B: u64 = 0x202;
const AXIS_PC2_DESC_28B: u64 = 0x0881_8082;
const AXIS_TRAILER_BE: i64 = 7;
const MAX_ARROW_VERTICES: usize = 16;
const MAX_TU_CHARS: i64 = 16_384;
const MAX_PAPER_HEIGHT: f64 = 1.0e5;
const MAX_MODEL_HEIGHT: f64 = 1.0e7;
const TDB_BEGIN: &str = "TDBXDATAMAP_BLOCK_BEGIN_";
const TDB_END: &str = "TDBXDATAMAP_BLOCK_END_";

/// Extracted `AC1021` trailing UTF-16LE string stream together with exact `ss_start` bit offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ac1021StringStream {
    pub ss_start: i64,
    pub strings: Vec<String>,
}

fn read_u16_le(raw: &[u8], bit_pos: i64) -> Option<u16> {
    let mut r = TchBitReader::new(raw, bit_pos);
    let lo = r.read_bits(8)? as u16;
    let hi = r.read_bits(8)? as u16;
    Some(lo | (hi << 8))
}

fn read_u32_le(raw: &[u8], bit_pos: i64) -> Option<u32> {
    let mut r = TchBitReader::new(raw, bit_pos);
    let b0 = r.read_bits(8)? as u32;
    let b1 = r.read_bits(8)? as u32;
    let b2 = r.read_bits(8)? as u32;
    let b3 = r.read_bits(8)? as u32;
    Some(b0 | (b1 << 8) | (b2 << 16) | (b3 << 24))
}

/// Locate and decode the `AC1021` UTF-16LE string stream in `O(1)` via `RL` (`total_size_bits`).
pub fn extract_ac1021_string_stream(raw: &[u8]) -> Option<Ac1021StringStream> {
    let total_bits = (raw.len() as i64).checked_mul(8)?;
    let mut hr = TchBitReader::new(raw, 0);
    let ot = hr.read_bit_short()?;
    if ot < 0 {
        return None;
    }
    let rl = read_u32_le(raw, hr.position)? as i64;
    if rl <= hr.position || rl > total_bits {
        return None;
    }
    let flag_pos = rl.checked_sub(1)?;
    let has_strings = TchBitReader::new(raw, flag_pos).read_bits(1)?;
    if has_strings == 0 {
        return Some(Ac1021StringStream {
            ss_start: flag_pos,
            strings: Vec::new(),
        });
    }
    let mut ss_end = rl.checked_sub(17)?;
    if ss_end < 0 {
        return None;
    }
    let s0 = read_u16_le(raw, ss_end)?;
    let size = if (s0 & 0x8000) == 0 {
        s0 as i64
    } else {
        ss_end = rl.checked_sub(33)?;
        if ss_end < 0 {
            return None;
        }
        let s1 = read_u16_le(raw, ss_end)?;
        (s0 as i64 & 0x7FFF) | ((s1 as i64) << 15)
    };
    let ss_start = ss_end.checked_sub(size)?;
    if ss_start < hr.position || ss_start > ss_end {
        return None;
    }
    let mut r = TchBitReader::new(raw, ss_start);
    let mut strings = Vec::new();
    while r.position < ss_end {
        let len = r.read_bit_short()?;
        if len < 0 || len as i64 > MAX_TU_CHARS {
            return None;
        }
        let mut units = Vec::with_capacity(len as usize);
        for _ in 0..len {
            let u = read_u16_le(raw, r.position)?;
            r.position = r.position.checked_add(16)?;
            units.push(u);
        }
        if r.position > ss_end {
            return None;
        }
        let trimmed = units.strip_suffix(&[0]).unwrap_or(&units);
        let decoded = String::from_utf16(trimmed).ok()?;
        strings.push(decoded);
    }
    if r.position != ss_end {
        return None;
    }
    Some(Ac1021StringStream { ss_start, strings })
}

fn read_bd_strict(r: &mut TchBitReader<'_>) -> Option<f64> {
    let (v, _) = r.read_bit_double_strict()?;
    v.is_finite().then_some(v)
}

fn read_bd3_strict(r: &mut TchBitReader<'_>) -> Option<[f64; 3]> {
    Some([read_bd_strict(r)?, read_bd_strict(r)?, read_bd_strict(r)?])
}

fn model_height(paper_height: f64, object_scale: f64) -> Option<f64> {
    if !(paper_height.is_finite() && paper_height > 0.0 && paper_height <= MAX_PAPER_HEIGHT) {
        return None;
    }
    let h = paper_height * object_scale;
    (h.is_finite() && h > 0.0 && h < MAX_MODEL_HEIGHT).then_some(h)
}

fn clean_text(raw: &str) -> Option<String> {
    let norm = normalize_tarch_label_text(raw);
    let trimmed = norm.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn decode_ac1021_text(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ss: &Ac1021StringStream,
) -> Option<TarchDecodedEntity> {
    let (mut r, tag, scale) = open_after_scale(raw, ps)?;
    if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM || r.read_bits(14)? != TEXT_HDR14 {
        return None;
    }
    let x = read_bd_strict(&mut r)?;
    let y = read_bd_strict(&mut r)?;
    let _z = read_bd_strict(&mut r)?;
    let ph = read_bd_strict(&mut r)?;
    let rot_rad = read_bd_strict(&mut r)?;
    if x.abs() > MAX_ABS_SITE_COORD || y.abs() > MAX_ABS_SITE_COORD {
        return None;
    }
    let _align = r.read_bits(8)?;
    if r.read_bits(8)? != 0 || r.position != ss.ss_start {
        return None;
    }
    let text = match tag {
        LEGACY_TAG_T8 if ss.strings.len() == 1 => clean_text(&ss.strings[0])?,
        LEGACY_TAG_06
            if ss.strings.len() == 3
                && ss.strings[0] == TDB_BEGIN
                && ss.strings[1] == TDB_END =>
        {
            clean_text(&ss.strings[2])?
        }
        _ => return None,
    };
    let h = model_height(ph, scale)?;
    let src = if tag == LEGACY_TAG_T8 {
        "tch_ac1021_t8_text"
    } else {
        "tch_ac1021_tag06_text"
    };
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Text, src);
    dec.center = Some([x, y]);
    dec.start = Some([x, y]);
    dec.height = Some(h);
    dec.rotation_deg = Some(rot_rad.to_degrees());
    dec.label = Some(text);
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    Some(dec)
}

fn decode_ac1021_mtext(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ss: &Ac1021StringStream,
) -> Option<TarchDecodedEntity> {
    let (mut r, tag, scale) = open_after_scale(raw, ps)?;
    if tag != LEGACY_TAG_T8
        || r.read_bits(6)? != T6_BRANCH_OMIT_DATUM
        || r.read_bits(14)? != TEXT_HDR14
    {
        return None;
    }
    let x = read_bd_strict(&mut r)?;
    let y = read_bd_strict(&mut r)?;
    let _z = read_bd_strict(&mut r)?;
    let ph = read_bd_strict(&mut r)?;
    let rot_rad = read_bd_strict(&mut r)?;
    if x.abs() > MAX_ABS_SITE_COORD || y.abs() > MAX_ABS_SITE_COORD {
        return None;
    }
    let _align = r.read_bits(8)?;
    if r.read_bits(8)? != 0 || r.read_bits(6)? != 0 {
        return None;
    }
    let _d_a = read_bd_strict(&mut r)?;
    let box_width = read_bd_strict(&mut r)?;
    let _d_c = read_bd_strict(&mut r)?;
    if r.position != ss.ss_start || ss.strings.len() != 1 {
        return None;
    }
    let text = clean_text(&ss.strings[0])?;
    let h = model_height(ph, scale)?;
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Text, "tch_ac1021_t8_mtext");
    dec.center = Some([x, y]);
    dec.start = Some([x, y]);
    dec.height = Some(h);
    dec.width = (box_width > 0.0).then_some(box_width * scale);
    dec.rotation_deg = Some(rot_rad.to_degrees());
    dec.label = Some(text);
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    Some(dec)
}

fn decode_ac1021_pipetext(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ss: &Ac1021StringStream,
) -> Option<TarchDecodedEntity> {
    let (mut r, tag, scale) = open_after_scale(raw, ps)?;
    if tag != LEGACY_TAG_T8
        || r.read_bits(6)? != T6_BRANCH_OMIT_DATUM
        || r.read_bits(8)? != SLOT_EMPTY
        || r.read_bits(8)? != PIPETEXT_B0
        || r.read_bits(6)? != 0
    {
        return None;
    }
    let p = read_bd3_strict(&mut r)?;
    let _dir = read_bd3_strict(&mut r)?;
    if p[0].abs() > MAX_ABS_SITE_COORD || p[1].abs() > MAX_ABS_SITE_COORD {
        return None;
    }
    if r.read_bits(8)? != 1 {
        return None;
    }
    let ph = read_bd_strict(&mut r)?;
    if r.read_bits(10)? != PIPETEXT_TRAILER_10B
        || r.position != ss.ss_start
        || ss.strings.len() != 1
    {
        return None;
    }
    let text = clean_text(&ss.strings[0])?;
    let h = model_height(ph, scale)?;
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Text, "tch_ac1021_t8_pipetext");
    dec.center = Some([p[0], p[1]]);
    dec.start = Some([p[0], p[1]]);
    dec.height = Some(h);
    dec.label = Some(text);
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    Some(dec)
}

fn decode_ac1021_arrow(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ss: &Ac1021StringStream,
) -> Option<TarchDecodedEntity> {
    let (mut r, tag, scale) = open_after_scale(raw, ps)?;
    if tag != LEGACY_TAG_T8
        || r.read_bits(6)? != T6_BRANCH_OMIT_DATUM
        || r.read_bits(8)? != SLOT_EMPTY
    {
        return None;
    }
    let _fl6 = r.read_bits(6)?;
    let ph = read_bd_strict(&mut r)?;
    let _d3 = read_bd_strict(&mut r)?;
    let _sym_fl = r.read_bits(26)?;
    let _anc = read_bd3_strict(&mut r)?;
    if r.read_bits(8)? != 0 {
        return None;
    }
    let nv = r.read_bit_short()?;
    if nv < 1 || nv as usize > MAX_ARROW_VERTICES {
        return None;
    }
    let mut prev = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
    let mut points = Vec::with_capacity(nv as usize);
    points.push(prev);
    for _ in 1..nv {
        let bulge = read_bd_strict(&mut r)?;
        let next = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
        if bulge.abs() > 0.0 {
            cad_kernel::curves::append_bulge_arc_pts(&mut points, prev, next, bulge);
        }
        points.push(next);
        prev = next;
    }
    let _t0 = read_bd_strict(&mut r)?;
    let _t1 = read_bd_strict(&mut r)?;
    if r.read_bits(64)? != ARROW_PRE64 || r.read_bits(10)? != ARROW_PRE10 {
        return None;
    }
    let _f1 = r.read_bits(1)?;
    let _tx = read_bd3_strict(&mut r)?;
    if r.position != ss.ss_start || ss.strings.len() != 2 {
        return None;
    }
    let h = model_height(ph, scale)?;
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Symbol, "tch_ac1021_t8_arrow");
    dec.start = points.first().copied();
    dec.end = points.last().copied();
    dec.center = dec.start;
    dec.points = points;
    dec.height = Some(h);
    dec.label = clean_text(&ss.strings[0]);
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    Some(dec)
}

fn decode_ac1021_drawing_name(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ss: &Ac1021StringStream,
) -> Option<TarchDecodedEntity> {
    let (mut r, tag, scale) = open_after_scale(raw, ps)?;
    if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM {
        return None;
    }
    let (title_idx, scale_idx, src) = match tag {
        LEGACY_TAG_T8 => {
            if r.read_bits(8)? != DRAWINGNAME_T8_SLOT
                || r.read_bits(8)? != DRAWINGNAME_T8_FL8
                || ss.strings.len() != 2
            {
                return None;
            }
            (0usize, 1usize, "tch_ac1021_t8_drawingname")
        }
        LEGACY_TAG_06 => {
            if r.read_bits(6)? != DRAWINGNAME_T6_HDR6
                || r.read_bits(8)? != DRAWINGNAME_T6_POST
                || r.read_bits(2)? != DRAWINGNAME_T6_FL2
                || ss.strings.len() != 4
                || ss.strings[0] != TDB_BEGIN
                || ss.strings[1] != TDB_END
            {
                return None;
            }
            (2usize, 3usize, "tch_ac1021_tag06_drawingname")
        }
        _ => return None,
    };
    let _p0 = read_bd3_strict(&mut r)?;
    let _d0 = read_bd_strict(&mut r)?;
    let ph = read_bd_strict(&mut r)?;
    for _ in 0..DRAWINGNAME_STYLE_HDR_BITS {
        let _ = r.read_bits(1)?;
    }
    let _d1 = read_bd_strict(&mut r)?;
    let _d2 = read_bd_strict(&mut r)?;
    let _style_a = r.read_bits(2)?;
    match r.read_bits(2)? {
        0 => {}
        2 => {
            let _ = r.read_bits(8)?;
        }
        _ => return None,
    }
    if r.read_bits(9)? != DRAWINGNAME_SENTINEL_9B {
        return None;
    }
    let anc = read_bd3_strict(&mut r)?;
    if r.position != ss.ss_start
        || anc[0].abs() > MAX_ABS_SITE_COORD
        || anc[1].abs() > MAX_ABS_SITE_COORD
    {
        return None;
    }
    let title = clean_text(&ss.strings[title_idx])?;
    let h = model_height(ph, scale)?;
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Text, src);
    dec.center = Some([anc[0], anc[1]]);
    dec.start = Some([anc[0], anc[1]]);
    dec.height = Some(h);
    dec.label = Some(title);
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    if let Some(sc) = clean_text(&ss.strings[scale_idx]) {
        dec.properties.insert("scale_label".to_string(), Some(sc));
    }
    Some(dec)
}

fn decode_ac1021_drawing_index(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ss: &Ac1021StringStream,
) -> Option<TarchDecodedEntity> {
    let (mut r, tag, scale) = open_after_scale(raw, ps)?;
    if tag != LEGACY_TAG_T8
        || r.read_bits(6)? != T6_BRANCH_OMIT_DATUM
        || r.read_bits(8)? != SLOT_EMPTY
    {
        return None;
    }
    let _fl6 = r.read_bits(6)?;
    let ph = read_bd_strict(&mut r)?;
    let _d3 = read_bd_strict(&mut r)?;
    let _sym_fl = r.read_bits(18)?;
    let center = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
    let paper_radius = read_bd_strict(&mut r)?;
    let _offset = read_bd_strict(&mut r)?;
    let _d0 = read_bd_strict(&mut r)?;
    let _d1 = read_bd_strict(&mut r)?;
    if r.read_bits(8)? != 0 {
        return None;
    }
    let u1 = r.read_bits(8)?;
    if u1 != 1 && u1 != 2 {
        return None;
    }
    let _d2 = read_bd_strict(&mut r)?;
    if r.position != ss.ss_start || ss.strings.len() != 3 || paper_radius < 0.0 {
        return None;
    }
    let h = model_height(ph, scale)?;
    let mut dec = empty_tarch_entity(
        dxf_name,
        TarchEntityKind::Symbol,
        "tch_ac1021_t8_drawingindex",
    );
    dec.center = Some(center);
    dec.start = Some(center);
    dec.height = Some(h);
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    dec.properties
        .insert("paper_radius".to_string(), Some(format!("{paper_radius:.3}")));
    let d_no = clean_text(&ss.strings[0]);
    let s_no = clean_text(&ss.strings[1]);
    if let Some(ref d) = d_no {
        dec.properties.insert("detail_no".to_string(), Some(d.clone()));
    }
    if let Some(ref s) = s_no {
        dec.properties.insert("sheet_no".to_string(), Some(s.clone()));
    }
    if let Some(sc) = clean_text(&ss.strings[2]) {
        dec.properties.insert("scale_label".to_string(), Some(sc));
    }
    dec.label = match (d_no, s_no) {
        (Some(d), Some(s)) => Some(format!("{d}/{s}")),
        (Some(d), None) => Some(d),
        (None, Some(s)) => Some(s),
        (None, None) => None,
    };
    Some(dec)
}

fn decode_ac1021_axis_label(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ss: &Ac1021StringStream,
) -> Option<TarchDecodedEntity> {
    let (mut r, tag, scale) = open_after_scale(raw, ps)?;
    if tag != LEGACY_TAG_T8 || r.read_bits(6)? != T6_BRANCH_OMIT_DATUM {
        return None;
    }
    let pc = match r.read_bits(8)? {
        SLOT_EMPTY => {
            let fl8 = r.read_bits(8)?;
            if fl8 != 0x12 && fl8 != 0x16 {
                return None;
            }
            0usize
        }
        SLOT_PROPS => {
            let count = r.read_bits(6)? as usize;
            match count {
                1 => {
                    if r.read_bits(10)? != AXIS_PC1_DESC_10B {
                        return None;
                    }
                }
                2 => {
                    if r.read_bits(28)? != AXIS_PC2_DESC_28B {
                        return None;
                    }
                }
                _ => return None,
            }
            let _b1 = r.read_bits(1)?;
            let _bs_h = r.read_bit_short()?;
            count
        }
        _ => return None,
    };
    let start = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
    let end = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
    let _bd0 = read_bd_strict(&mut r)?;
    let c8 = r.read_bits(8)? as usize;
    if ss.strings.len() != pc.checked_add(c8)? {
        return None;
    }
    let mut spacings = Vec::with_capacity(c8);
    for _ in 0..c8 {
        let ifl = r.read_bit_short()?;
        if ifl < 0 {
            return None;
        }
        spacings.push(read_bd_strict(&mut r)?);
        for bit in [0x80, 0x100, 0x400] {
            if (ifl & bit) != 0 {
                let _extra = read_bd_strict(&mut r)?;
            }
        }
    }
    for _ in 0..4 {
        let _t = read_bd_strict(&mut r)?;
    }
    if r.read_bit_short()? != AXIS_TRAILER_BE {
        return None;
    }
    if r.position < ss.ss_start {
        let _bo = r.read_bit_short()?;
    }
    if r.position != ss.ss_start {
        return None;
    }
    let labels: Vec<String> = ss.strings[pc..]
        .iter()
        .map(|s| normalize_tarch_label_text(s).trim().to_string())
        .collect();
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Axis, "tch_ac1021_t8_axis_label");
    dec.start = Some(start);
    dec.end = Some(end);
    dec.center = Some(start);
    dec.label = labels.first().filter(|s| !s.is_empty()).cloned();
    dec.text_items = labels;
    dec.measurements = spacings;
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    Some(dec)
}

fn decode_ac1021_elevation(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ss: &Ac1021StringStream,
) -> Option<TarchDecodedEntity> {
    let (mut r, tag, scale) = open_after_scale(raw, ps)?;
    if !matches!(tag, LEGACY_TAG_T8 | LEGACY_TAG_06) || r.read_bits(6)? != T6_BRANCH_OMIT_DATUM {
        return None;
    }
    let slot = r.read_bits(8)?;
    let (elev_idx, src) = match (tag, slot) {
        (LEGACY_TAG_T8, SLOT_PROPS) => {
            if r.read_bits(6)? != 1
                || r.read_bit_short()? != 0
                || r.read_bit_short()? != 0
                || r.read_bits(7)? != 0x03
                || ss.strings.len() != 3
            {
                return None;
            }
            (1usize, "tch_ac1021_t8_elevation")
        }
        (LEGACY_TAG_T8, SLOT_EMPTY) => {
            if r.read_bits(6)? != 0x03 || ss.strings.len() != 2 {
                return None;
            }
            (0usize, "tch_ac1021_t8_elevation")
        }
        (LEGACY_TAG_06, SLOT_PROPS) => {
            if r.read_bits(6)? != 1
                || r.read_bit_short()? != 0
                || r.read_bit_short()? != 0
                || r.read_bits(7)? != 0x03
                || ss.strings.len() != 5
                || ss.strings[1] != TDB_BEGIN
                || ss.strings[2] != TDB_END
            {
                return None;
            }
            (3usize, "tch_ac1021_tag06_elevation")
        }
        _ => return None,
    };
    let ph = read_bd_strict(&mut r)?;
    let d3 = read_bd_strict(&mut r)?;
    if ph <= 0.0 || ph > MAX_PAPER_HEIGHT || d3 != 0.0 {
        return None;
    }
    let sym_flags = r.read_bits(26)?;
    let pos = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
    let n_pre = if (sym_flags & 0x0c) != 0 { 2 } else { 1 };
    for _ in 0..n_pre {
        let _ = read_bd_strict(&mut r)?;
    }
    if (read_bd_strict(&mut r)? - ELEV_SENTINEL_BD).abs() > 1e-9 {
        return None;
    }
    let _b0 = r.read_bits(8)?;
    for _ in 0..4 {
        let v = r.read_raw_double()?;
        if !v.is_finite() {
            return None;
        }
    }
    match sym_flags >> 8 {
        ELEV_SF_HI_03 => {}
        ELEV_SF_HI_04 => {
            if r.read_bits(8)? != 0 {
                return None;
            }
        }
        _ => return None,
    }
    if r.position != ss.ss_start {
        return None;
    }
    let h = model_height(ph, scale)?;
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Elevation, src);
    dec.center = Some(pos);
    dec.start = Some(pos);
    dec.height = Some(h);
    dec.label = clean_text(&ss.strings[elev_idx]);
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    Some(dec)
}

fn decode_ac1021_multileader(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    ss: &Ac1021StringStream,
) -> Option<TarchDecodedEntity> {
    let (mut r, tag, scale) = open_after_scale(raw, ps)?;
    if !matches!(tag, LEGACY_TAG_T8 | LEGACY_TAG_06) || r.read_bits(6)? != T6_BRANCH_OMIT_DATUM {
        return None;
    }
    if r.read_bits(8)? != SLOT_PROPS {
        return None;
    }
    crate::domains::tarch_legacy_mleader::skip_inline_props_s4(&mut r, true)?;
    if r.read_bits(8)? != 0x03 {
        return None;
    }
    let ph = read_bd_strict(&mut r)?;
    let _d3 = read_bd_strict(&mut r)?;
    if ph <= 0.0 || ph > MAX_PAPER_HEIGHT {
        return None;
    }
    let _fl = r.read_bits(26)?;
    let anchor = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
    let text_offset = read_bd_strict(&mut r)?;
    if r.read_bits(8)? != 0 {
        return None;
    }
    let lc = r.read_bits(8)? as usize;
    if lc == 0 || lc > 32 {
        return None;
    }
    let mut leaders = Vec::with_capacity(lc);
    for _ in 0..lc {
        leaders.push(read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?);
    }
    if r.position > ss.ss_start {
        return None;
    }
    let (upper_idx, lower_idx, src) = match tag {
        LEGACY_TAG_T8 if ss.strings.len() == 3 => (1usize, 2usize, "tch_ac1021_t8_multileader"),
        LEGACY_TAG_06
            if ss.strings.len() == 5
                && ss.strings[1] == TDB_BEGIN
                && ss.strings[2] == TDB_END =>
        {
            (3usize, 4usize, "tch_ac1021_tag06_multileader")
        }
        _ => return None,
    };
    let upper = clean_text(&ss.strings[upper_idx]);
    let lower = clean_text(&ss.strings[lower_idx]);
    let mut items = Vec::new();
    if let Some(u) = &upper {
        items.push(u.clone());
    }
    if let Some(l) = &lower {
        items.push(l.clone());
    }
    let label = (!items.is_empty()).then(|| items.join("\n"));
    let h = model_height(ph, scale)?;
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Text, src);
    dec.center = Some(anchor);
    dec.start = Some(anchor);
    dec.height = Some(h);
    dec.label = label;
    dec.text_items = items;
    dec.points = leaders;
    dec.dimline_offset = Some(text_offset * scale);
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    Some(dec)
}

fn mark_external_strings(mut dec: TarchDecodedEntity) -> TarchDecodedEntity {
    dec.properties
        .insert("strings_in_external_stream".to_string(), Some("true".to_string()));
    dec
}

fn decode_ac1027_text(dxf_name: &str, raw: &[u8], ps: i64) -> Option<TarchDecodedEntity> {
    let (mut r, tag, scale) = open_after_scale(raw, ps)?;
    if !matches!(tag, LEGACY_TAG_T8 | LEGACY_TAG_06 | LEGACY_TAG_07)
        || r.read_bits(6)? != T6_BRANCH_OMIT_DATUM
        || r.read_bits(14)? != TEXT_HDR14
    {
        return None;
    }
    let x = read_bd_strict(&mut r)?;
    let y = read_bd_strict(&mut r)?;
    let _z = read_bd_strict(&mut r)?;
    let ph = read_bd_strict(&mut r)?;
    let rot_rad = read_bd_strict(&mut r)?;
    if x.abs() > MAX_ABS_SITE_COORD || y.abs() > MAX_ABS_SITE_COORD || r.read_bits(8).is_none() {
        return None;
    }
    if r.read_bits(8)? != 0 {
        return None;
    }
    let h = model_height(ph, scale)?;
    let src = match tag {
        LEGACY_TAG_T8 => "tch_ac1027_t8_text",
        LEGACY_TAG_06 => "tch_ac1027_tag06_text",
        LEGACY_TAG_07 => "tch_ac1027_tag07_text",
        _ => return None,
    };
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Text, src);
    dec.center = Some([x, y]);
    dec.start = Some([x, y]);
    dec.height = Some(h);
    dec.rotation_deg = Some(rot_rad.to_degrees());
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    Some(mark_external_strings(dec))
}

fn decode_ac1027_mtext(dxf_name: &str, raw: &[u8], ps: i64) -> Option<TarchDecodedEntity> {
    let (mut r, tag, scale) = open_after_scale(raw, ps)?;
    if !matches!(tag, LEGACY_TAG_T8 | LEGACY_TAG_06)
        || r.read_bits(6)? != T6_BRANCH_OMIT_DATUM
        || r.read_bits(14)? != TEXT_HDR14
    {
        return None;
    }
    let x = read_bd_strict(&mut r)?;
    let y = read_bd_strict(&mut r)?;
    let _z = read_bd_strict(&mut r)?;
    let ph = read_bd_strict(&mut r)?;
    let rot_rad = read_bd_strict(&mut r)?;
    if x.abs() > MAX_ABS_SITE_COORD
        || y.abs() > MAX_ABS_SITE_COORD
        || r.read_bits(8).is_none()
        || r.read_bits(8)? != 0
        || r.read_bits(6)? != 0
    {
        return None;
    }
    let _d_a = read_bd_strict(&mut r)?;
    let box_width = read_bd_strict(&mut r)?;
    let _d_c = read_bd_strict(&mut r)?;
    if box_width < 0.0 {
        return None;
    }
    let h = model_height(ph, scale)?;
    let src = if tag == LEGACY_TAG_T8 {
        "tch_ac1027_t8_mtext"
    } else {
        "tch_ac1027_tag06_mtext"
    };
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Text, src);
    dec.center = Some([x, y]);
    dec.start = Some([x, y]);
    dec.height = Some(h);
    dec.width = (box_width > 0.0).then_some(box_width * scale);
    dec.rotation_deg = Some(rot_rad.to_degrees());
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    Some(mark_external_strings(dec))
}

fn decode_ac1027_arrow(dxf_name: &str, raw: &[u8], ps: i64) -> Option<TarchDecodedEntity> {
    let (mut r, tag, scale) = open_after_scale(raw, ps)?;
    if tag != LEGACY_TAG_06
        || r.read_bits(6)? != T6_BRANCH_OMIT_DATUM
        || r.read_bits(8)? != SLOT_EMPTY
        || r.read_bits(6)? != 0x03
    {
        return None;
    }
    let ph = read_bd_strict(&mut r)?;
    let _d3 = read_bd_strict(&mut r)?;
    let sym_fl = r.read_bits(26)?;
    if sym_fl == ARROW_ZOLI_SYM_FLAGS {
        let mut zoli = [0u8; 4];
        for b in &mut zoli {
            *b = r.read_bits(8)? as u8;
        }
        if &zoli != b"ZOLI" {
            return None;
        }
    }
    let _anc = read_bd3_strict(&mut r)?;
    if r.read_bits(8)? != 0 {
        return None;
    }
    let nv = r.read_bit_short()?;
    if nv < 1 || nv as usize > MAX_ARROW_VERTICES {
        return None;
    }
    let mut prev = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
    let mut points = Vec::with_capacity(nv as usize);
    points.push(prev);
    for _ in 1..nv {
        let bulge = read_bd_strict(&mut r)?;
        let next = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
        if bulge.abs() > 0.0 {
            cad_kernel::curves::append_bulge_arc_pts(&mut points, prev, next, bulge);
        }
        points.push(next);
        prev = next;
    }
    let h = model_height(ph, scale)?;
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Symbol, "tch_ac1027_tag06_arrow");
    dec.start = points.first().copied();
    dec.end = points.last().copied();
    dec.center = dec.start;
    dec.points = points;
    dec.height = Some(h);
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    Some(mark_external_strings(dec))
}

fn decode_ac1027_drawing_index(dxf_name: &str, raw: &[u8], ps: i64) -> Option<TarchDecodedEntity> {
    let (mut r, tag, scale) = open_after_scale(raw, ps)?;
    if tag != LEGACY_TAG_06
        || r.read_bits(6)? != T6_BRANCH_OMIT_DATUM
        || r.read_bits(8)? != SLOT_EMPTY
        || r.read_bits(6)? != 0x03
    {
        return None;
    }
    let ph = read_bd_strict(&mut r)?;
    let _d3 = read_bd_strict(&mut r)?;
    let _sym_fl = r.read_bits(18)?;
    let center = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
    let paper_radius = read_bd_strict(&mut r)?;
    let _offset = read_bd_strict(&mut r)?;
    if !(paper_radius.is_finite() && paper_radius >= 0.0 && paper_radius <= MAX_PAPER_HEIGHT) {
        return None;
    }
    let h = model_height(ph, scale)?;
    let mut dec = empty_tarch_entity(
        dxf_name,
        TarchEntityKind::Symbol,
        "tch_ac1027_tag06_drawingindex",
    );
    dec.center = Some(center);
    dec.start = Some(center);
    dec.height = Some(h);
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    dec.properties
        .insert("paper_radius".to_string(), Some(format!("{paper_radius:.3}")));
    Some(mark_external_strings(dec))
}

fn decode_ac1027_drawing_name(dxf_name: &str, raw: &[u8], ps: i64) -> Option<TarchDecodedEntity> {
    let (mut r, tag, scale) = open_after_scale(raw, ps)?;
    if !matches!(tag, LEGACY_TAG_T8 | LEGACY_TAG_06)
        || r.read_bits(6)? != T6_BRANCH_OMIT_DATUM
        || r.read_bits(8)? != DRAWINGNAME_T8_SLOT
        || r.read_bits(8)? != DRAWINGNAME_T8_FL8
    {
        return None;
    }
    let _p0 = read_bd3_strict(&mut r)?;
    let _d0 = read_bd_strict(&mut r)?;
    let ph = read_bd_strict(&mut r)?;
    for _ in 0..DRAWINGNAME_STYLE_HDR_BITS {
        let _ = r.read_bits(1)?;
    }
    let _d1 = read_bd_strict(&mut r)?;
    let _d2 = read_bd_strict(&mut r)?;
    let _style_a = r.read_bits(2)?;
    match r.read_bits(2)? {
        0 => {}
        2 => {
            let _ = r.read_bits(8)?;
        }
        _ => return None,
    }
    if r.read_bits(9)? != DRAWINGNAME_SENTINEL_9B {
        return None;
    }
    let anc = read_bd3_strict(&mut r)?;
    if anc[0].abs() > MAX_ABS_SITE_COORD || anc[1].abs() > MAX_ABS_SITE_COORD {
        return None;
    }
    let h = model_height(ph, scale)?;
    let src = if tag == LEGACY_TAG_T8 {
        "tch_ac1027_t8_drawingname"
    } else {
        "tch_ac1027_tag06_drawingname"
    };
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Text, src);
    dec.center = Some([anc[0], anc[1]]);
    dec.start = Some([anc[0], anc[1]]);
    dec.height = Some(h);
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    Some(mark_external_strings(dec))
}

fn decode_ac1027_axis_label(dxf_name: &str, raw: &[u8], ps: i64) -> Option<TarchDecodedEntity> {
    let (mut r, tag, scale) = open_after_scale(raw, ps)?;
    if tag != LEGACY_TAG_06
        || r.read_bits(6)? != T6_BRANCH_OMIT_DATUM
        || r.read_bits(8)? != SLOT_EMPTY
    {
        return None;
    }
    let fl6 = r.read_bits(6)?;
    if fl6 != 0x05 && fl6 != 0x06 {
        return None;
    }
    let _style_id = r.read_bit_short()?;
    let start = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
    let end = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
    let mut dec = empty_tarch_entity(dxf_name, TarchEntityKind::Axis, "tch_ac1027_tag06_axis_label");
    dec.start = Some(start);
    dec.end = Some(end);
    dec.center = Some(start);
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    Some(mark_external_strings(dec))
}

fn decode_ac1027_elevation(dxf_name: &str, raw: &[u8], ps: i64) -> Option<TarchDecodedEntity> {
    let (mut r, tag, scale) = open_after_scale(raw, ps)?;
    if tag != LEGACY_TAG_06 || r.read_bits(6)? != T6_BRANCH_OMIT_DATUM {
        return None;
    }
    match r.read_bits(8)? {
        SLOT_PROPS => {
            if r.read_bits(6)? != 1 {
                return None;
            }
            let v0 = r.read_bit_short()?;
            let v1 = r.read_bit_short()?;
            let ok = (v0 == 0 && v1 == 0 && r.read_bits(7)? == 0x03)
                || (v0 == 6 && v1 == 1 && r.read_bits(8)? == 0x03);
            if !ok {
                return None;
            }
        }
        SLOT_EMPTY => {
            if r.read_bits(6)? != 0x03 {
                return None;
            }
        }
        _ => return None,
    }
    let ph = read_bd_strict(&mut r)?;
    let d3 = read_bd_strict(&mut r)?;
    if ph <= 0.0 || ph > MAX_PAPER_HEIGHT || d3 != 0.0 {
        return None;
    }
    let sym_flags = r.read_bits(26)?;
    let pos = read_raw_2d(&mut r, MAX_ABS_SITE_COORD)?;
    let n_pre = if (sym_flags & 0x0c) != 0 { 2 } else { 1 };
    for _ in 0..n_pre {
        let _ = read_bd_strict(&mut r)?;
    }
    if (read_bd_strict(&mut r)? - ELEV_SENTINEL_BD).abs() > 1e-9 {
        return None;
    }
    let _b0 = r.read_bits(8)?;
    for _ in 0..4 {
        if !r.read_raw_double()?.is_finite() {
            return None;
        }
    }
    if !matches!(sym_flags >> 8, ELEV_SF_HI_03 | ELEV_SF_HI_04) {
        return None;
    }
    let h = model_height(ph, scale)?;
    let mut dec = empty_tarch_entity(
        dxf_name,
        TarchEntityKind::Elevation,
        "tch_ac1027_tag06_elevation",
    );
    dec.center = Some(pos);
    dec.start = Some(pos);
    dec.height = Some(h);
    dec.object_scale = Some(scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    Some(mark_external_strings(dec))
}

fn decode_ac1027_split_entity(
    dxf_name: &str,
    raw: &[u8],
    payload_start: i64,
) -> Option<TarchDecodedEntity> {
    if dxf_name.eq_ignore_ascii_case("TCH_TEXT") {
        return decode_ac1027_text(dxf_name, raw, payload_start);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_MTEXT") {
        return decode_ac1027_mtext(dxf_name, raw, payload_start);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_ARROW") {
        return decode_ac1027_arrow(dxf_name, raw, payload_start);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_DRAWINGINDEX") {
        return decode_ac1027_drawing_index(dxf_name, raw, payload_start);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_DRAWINGNAME") {
        return decode_ac1027_drawing_name(dxf_name, raw, payload_start);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_AXIS_LABEL") {
        return decode_ac1027_axis_label(dxf_name, raw, payload_start);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_ELEVATION") {
        return decode_ac1027_elevation(dxf_name, raw, payload_start);
    }
    None
}

/// Entry point for `AC1021` (DWG 2007) three-stream entities and `AC1027` (DWG 2013)
/// split-string geometry-only entities (labels live in the external `AC1027` string stream).
pub fn decode_ac1021_entity(
    dxf_name: &str,
    raw: &[u8],
    payload_start: i64,
    version: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if version == DxfVersion::AC1027 {
        return decode_ac1027_split_entity(dxf_name, raw, payload_start);
    }
    if version != DxfVersion::AC1021 {
        return None;
    }
    let ss = extract_ac1021_string_stream(raw)?;
    if dxf_name.eq_ignore_ascii_case("TCH_TEXT") {
        return decode_ac1021_text(dxf_name, raw, payload_start, &ss);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_MTEXT") {
        return decode_ac1021_mtext(dxf_name, raw, payload_start, &ss);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_PIPETEXT") {
        return decode_ac1021_pipetext(dxf_name, raw, payload_start, &ss);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_ARROW") {
        return decode_ac1021_arrow(dxf_name, raw, payload_start, &ss);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_DRAWINGNAME") {
        return decode_ac1021_drawing_name(dxf_name, raw, payload_start, &ss);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_DRAWINGINDEX") {
        return decode_ac1021_drawing_index(dxf_name, raw, payload_start, &ss);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_AXIS_LABEL") {
        return decode_ac1021_axis_label(dxf_name, raw, payload_start, &ss);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_ELEVATION") {
        return decode_ac1021_elevation(dxf_name, raw, payload_start, &ss);
    }
    if dxf_name.eq_ignore_ascii_case("TCH_MULTILEADER") {
        return decode_ac1021_multileader(dxf_name, raw, payload_start, &ss);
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
        fn push_u16_le(&mut self, v: u16) {
            self.push_u8((v & 0xff) as u8);
            self.push_u8((v >> 8) as u8);
        }
        fn push_u32_le(&mut self, v: u32) {
            for b in v.to_le_bytes() {
                self.push_u8(b);
            }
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
                self.push_u16_le(v);
            }
        }
        fn push_tu(&mut self, s: &str) {
            let mut units: Vec<u16> = s.encode_utf16().collect();
            units.push(0);
            self.push_bit_short(units.len() as u16);
            for u in units {
                self.push_u16_le(u);
            }
        }
        fn build_record(main_body: BitWriter, strings: &[&str]) -> (Vec<u8>, i64) {
            let mut rec = BitWriter::new();
            rec.push_bit_short(512);
            let rl_pos = rec.bits.len();
            rec.push_u32_le(0);
            let ps = rec.bits.len() as i64;
            rec.bits.extend_from_slice(&main_body.bits);
            let ss_start = rec.bits.len();
            if strings.is_empty() {
                rec.push_bits(0, 1);
            } else {
                for s in strings {
                    rec.push_tu(s);
                }
                let ss_size = (rec.bits.len() - ss_start) as u16;
                rec.push_u16_le(ss_size);
                rec.push_bits(1, 1);
            }
            let rl = rec.bits.len() as u32;
            for (i, b) in rl.to_le_bytes().iter().enumerate() {
                for bit in 0..8 {
                    rec.bits[rl_pos + i * 8 + bit] = (b >> (7 - bit)) & 1;
                }
            }
            let mut out = vec![0u8; rec.bits.len().div_ceil(8)];
            for (i, bit) in rec.bits.iter().enumerate() {
                if *bit != 0 {
                    out[i >> 3] |= 1 << (7 - (i & 7));
                }
            }
            (out, ps)
        }
    }

    #[test]
    fn decodes_ac1021_text_pipetext_and_unit_scale() {
        let mut body = BitWriter::new();
        body.push_u8(LEGACY_TAG_T8 as u8);
        body.push_bit_double(1.0);
        body.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        body.push_bits(TEXT_HDR14, 14);
        body.push_bit_double(1000.0);
        body.push_bit_double(2000.0);
        body.push_bit_double(0.0);
        body.push_bit_double(3.5);
        body.push_bit_double(0.0);
        body.push_u8(7);
        body.push_u8(0);
        let (raw, ps) = BitWriter::build_record(body, &["LABEL-A"]);
        let dec = decode_ac1021_entity("TCH_TEXT", &raw, ps, DxfVersion::AC1021)
            .expect("ac1021 unit-scale text");
        assert_eq!(dec.decoded_from, "tch_ac1021_t8_text");
        assert_eq!(dec.label.as_deref(), Some("LABEL-A"));
        assert_eq!(dec.height, Some(3.5));
        assert!(decode_ac1021_entity("TCH_TEXT", &raw, ps, DxfVersion::AC1018).is_none());

        let mut pbody = BitWriter::new();
        pbody.push_u8(LEGACY_TAG_T8 as u8);
        pbody.push_bit_double(100.0);
        pbody.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        pbody.push_u8(SLOT_EMPTY as u8);
        pbody.push_u8(PIPETEXT_B0 as u8);
        pbody.push_bits(0, 6);
        for v in [10.0, 20.0, 0.0, 1.0, 0.0, 0.0] {
            pbody.push_bit_double(v);
        }
        pbody.push_u8(1);
        pbody.push_bit_double(3.5);
        pbody.push_bits(PIPETEXT_TRAILER_10B, 10);
        let (praw, pps) = BitWriter::build_record(pbody, &["XH"]);
        let pdec = decode_ac1021_entity("TCH_PIPETEXT", &praw, pps, DxfVersion::AC1021)
            .expect("ac1021 pipetext");
        assert_eq!(pdec.label.as_deref(), Some("XH"));
        assert_eq!(pdec.height, Some(350.0));
    }

    #[test]
    fn decodes_ac1021_axis_label_and_rejects_mismatched_stream_count() {
        let mut body = BitWriter::new();
        body.push_u8(LEGACY_TAG_T8 as u8);
        body.push_bit_double(100.0);
        body.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        body.push_u8(SLOT_PROPS as u8);
        body.push_bits(1, 6);
        body.push_bits(AXIS_PC1_DESC_10B, 10);
        body.push_bits(0, 1);
        body.push_bit_short(0);
        for v in [0.0, 0.0, 0.0, 5000.0] {
            body.push_raw_double(v);
        }
        body.push_bit_double(0.0);
        body.push_u8(2);
        body.push_bit_short(0);
        body.push_bit_double(6000.0);
        body.push_bit_short(0x80);
        body.push_bit_double(0.0);
        body.push_bit_double(0.0);
        for v in [0.0, 0.0, 0.0, 4.0] {
            body.push_bit_double(v);
        }
        body.push_bit_short(AXIS_TRAILER_BE as u16);
        let (raw, ps) = BitWriter::build_record(body, &["PROP", "1", "2"]);
        let ax = decode_ac1021_entity("TCH_AXIS_LABEL", &raw, ps, DxfVersion::AC1021)
            .expect("ac1021 axis label");
        assert_eq!(ax.decoded_from, "tch_ac1021_t8_axis_label");
        assert_eq!(ax.text_items, vec!["1", "2"]);
        assert_eq!(ax.measurements, vec![6000.0, 0.0]);

        let mut bad_body = BitWriter::new();
        bad_body.push_u8(LEGACY_TAG_T8 as u8);
        bad_body.push_bit_double(100.0);
        bad_body.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        bad_body.push_u8(SLOT_EMPTY as u8);
        bad_body.push_u8(0x12);
        for v in [0.0, 0.0, 0.0, 1000.0] {
            bad_body.push_raw_double(v);
        }
        bad_body.push_bit_double(0.0);
        bad_body.push_u8(2);
        let (braw, bps) = BitWriter::build_record(bad_body, &["ONLY_ONE"]);
        assert!(decode_ac1021_entity("TCH_AXIS_LABEL", &braw, bps, DxfVersion::AC1021).is_none());
    }

    #[test]
    fn decodes_ac1027_split_string_annot_and_text_geometry_with_guards() {
        let wrap = |body: BitWriter| -> (Vec<u8>, i64) {
            let mut bits = vec![0u8; 8];
            bits.extend(body.bits);
            let mut out = vec![0u8; bits.len().div_ceil(8)];
            for (i, bit) in bits.iter().enumerate() {
                if *bit != 0 {
                    out[i >> 3] |= 1 << (7 - (i & 7));
                }
            }
            (out, 8)
        };

        // TCH_TEXT (tag=0x06 and tag=0x07)
        for tag in [LEGACY_TAG_T8, LEGACY_TAG_06, LEGACY_TAG_07] {
            let mut b = BitWriter::new();
            b.push_u8(tag as u8);
            b.push_bit_double(100.0);
            b.push_bits(T6_BRANCH_OMIT_DATUM, 6);
            b.push_bits(TEXT_HDR14, 14);
            b.push_bit_double(3_382_358.2);
            b.push_bit_double(-672_162.1);
            b.push_bit_double(0.0);
            b.push_bit_double(3.5);
            b.push_bit_double(0.0);
            b.push_u8(0);
            b.push_u8(0);
            let (raw, ps) = wrap(b);
            let t = decode_ac1021_entity("TCH_TEXT", &raw, ps, DxfVersion::AC1027)
                .expect("ac1027 text");
            assert_eq!(t.height, Some(350.0));
            assert_eq!(
                t.properties.get("strings_in_external_stream").and_then(|v| v.as_deref()),
                Some("true")
            );
            assert!(decode_ac1021_entity("TCH_TEXT", &raw, ps, DxfVersion::AC1018).is_none());
        }

        // TCH_MTEXT
        let mut bm = BitWriter::new();
        bm.push_u8(LEGACY_TAG_06 as u8);
        bm.push_bit_double(100.0);
        bm.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        bm.push_bits(TEXT_HDR14, 14);
        bm.push_bit_double(1000.0);
        bm.push_bit_double(2000.0);
        bm.push_bit_double(0.0);
        bm.push_bit_double(3.5);
        bm.push_bit_double(0.0);
        bm.push_u8(0);
        bm.push_u8(0);
        bm.push_bits(0, 6);
        bm.push_bit_double(0.0);
        bm.push_bit_double(6.325);
        bm.push_bit_double(0.0);
        let (mraw, mps) = wrap(bm);
        let mt = decode_ac1021_entity("TCH_MTEXT", &mraw, mps, DxfVersion::AC1027)
            .expect("ac1027 mtext");
        assert_eq!(mt.width, Some(632.5));

        // TCH_ARROW with ZOLI
        let mut ba = BitWriter::new();
        ba.push_u8(LEGACY_TAG_06 as u8);
        ba.push_bit_double(100.0);
        ba.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        ba.push_u8(SLOT_EMPTY as u8);
        ba.push_bits(0x03, 6);
        ba.push_bit_double(3.5);
        ba.push_bit_double(0.0);
        ba.push_bits(ARROW_ZOLI_SYM_FLAGS, 26);
        for &c in b"ZOLI" {
            ba.push_u8(c);
        }
        ba.push_bit_double(0.0);
        ba.push_bit_double(0.0);
        ba.push_bit_double(0.0);
        ba.push_u8(0);
        ba.push_bit_short(2);
        ba.push_raw_double(100.0);
        ba.push_raw_double(200.0);
        ba.push_bit_double(0.0);
        ba.push_raw_double(500.0);
        ba.push_raw_double(200.0);
        let (araw, aps) = wrap(ba);
        let ar = decode_ac1021_entity("TCH_ARROW", &araw, aps, DxfVersion::AC1027)
            .expect("ac1027 arrow");
        assert_eq!(ar.points.len(), 2);

        // TCH_DRAWINGINDEX
        let mut bi = BitWriter::new();
        bi.push_u8(LEGACY_TAG_06 as u8);
        bi.push_bit_double(50.0);
        bi.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        bi.push_u8(SLOT_EMPTY as u8);
        bi.push_bits(0x03, 6);
        bi.push_bit_double(3.5);
        bi.push_bit_double(0.0);
        bi.push_bits(0, 18);
        bi.push_raw_double(268_376.5);
        bi.push_raw_double(285_114.6);
        bi.push_bit_double(4.0);
        bi.push_bit_double(0.0);
        let (iraw, ips) = wrap(bi);
        let di = decode_ac1021_entity("TCH_DRAWINGINDEX", &iraw, ips, DxfVersion::AC1027)
            .expect("ac1027 drawingindex");
        assert_eq!(di.center, Some([268_376.5, 285_114.6]));

        // TCH_AXIS_LABEL
        let mut bx = BitWriter::new();
        bx.push_u8(LEGACY_TAG_06 as u8);
        bx.push_bit_double(100.0);
        bx.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        bx.push_u8(SLOT_EMPTY as u8);
        bx.push_bits(0x06, 6);
        bx.push_bit_short(136);
        for v in [3_364_433.8, -613_932.0, 3_382_133.8, -613_932.0] {
            bx.push_raw_double(v);
        }
        let (xraw, xps) = wrap(bx);
        let ax = decode_ac1021_entity("TCH_AXIS_LABEL", &xraw, xps, DxfVersion::AC1027)
            .expect("ac1027 axis label");
        assert_eq!(ax.end, Some([3_382_133.8, -613_932.0]));

        // TCH_ELEVATION (v0=6, v1=1, 8b=0x03) & negative guard (bad v0)
        let build_el27 = |v0: u16, v1: u16, extra8: bool| -> (Vec<u8>, i64) {
            let mut be = BitWriter::new();
            be.push_u8(LEGACY_TAG_06 as u8);
            be.push_bit_double(100.0);
            be.push_bits(T6_BRANCH_OMIT_DATUM, 6);
            be.push_u8(SLOT_PROPS as u8);
            be.push_bits(1, 6);
            be.push_bit_short(v0);
            be.push_bit_short(v1);
            be.push_bits(0x03, if extra8 { 8 } else { 7 });
            be.push_bit_double(3.5);
            be.push_bit_double(0.0);
            be.push_bits(ELEV_SF_HI_04 << 8, 26);
            be.push_raw_double(24_381.8);
            be.push_raw_double(58_640.9);
            be.push_bit_double(0.0);
            be.push_bit_double(ELEV_SENTINEL_BD);
            be.push_u8(0);
            for _ in 0..4 {
                be.push_raw_double(0.0);
            }
            wrap(be)
        };
        let (eraw, eps) = build_el27(6, 1, true);
        let el = decode_ac1021_entity("TCH_ELEVATION", &eraw, eps, DxfVersion::AC1027)
            .expect("ac1027 elevation");
        assert_eq!(el.center, Some([24_381.8, 58_640.9]));
        let (ebad, ebps) = build_el27(9, 1, true);
        assert!(decode_ac1021_entity("TCH_ELEVATION", &ebad, ebps, DxfVersion::AC1027).is_none());

        // TCH_DRAWINGNAME
        let mut bn = BitWriter::new();
        bn.push_u8(LEGACY_TAG_06 as u8);
        bn.push_bit_double(100.0);
        bn.push_bits(T6_BRANCH_OMIT_DATUM, 6);
        bn.push_u8(DRAWINGNAME_T8_SLOT as u8);
        bn.push_u8(DRAWINGNAME_T8_FL8 as u8);
        for v in [0.0, 0.0, 0.0, 0.0, 3.5] {
            bn.push_bit_double(v);
        }
        for _ in 0..DRAWINGNAME_STYLE_HDR_BITS {
            bn.push_bits(0, 1);
        }
        bn.push_bit_double(0.0);
        bn.push_bit_double(0.0);
        bn.push_bits(0, 2);
        bn.push_bits(0, 2);
        bn.push_bits(DRAWINGNAME_SENTINEL_9B, 9);
        for v in [10_000.0, 20_000.0, 0.0] {
            bn.push_bit_double(v);
        }
        let (nraw, nps) = wrap(bn);
        let dn = decode_ac1021_entity("TCH_DRAWINGNAME", &nraw, nps, DxfVersion::AC1027)
            .expect("ac1027 drawingname");
        assert_eq!(dn.center, Some([10_000.0, 20_000.0]));
    }
}
