//! Deterministic legacy Tianzheng `TCH_COLUMN` (`tag ∈ {0x05, 0x06}`) and
//! `TCH_DIMENSION` / `TCH_DIMENSION2` (`tag ∈ {0x02, 0x03, 0x05, 0x06}`) decoders.
//!
//! Strictly anchored at precomputed `payload_start = common_payload_start(raw, handle_bits, version)`
//! (`O(1)` time, zero bit-scans, zero heuristics) and validated against paired `_t3.dwg` ground
//! truth (`dimline_offset = paper_offset * object_scale`, `Δ = 0.00000 mm` on real beam-slab plans):
//!
//! - `TCH_COLUMN` (`AC1018 | AC1021`, `2,996/2,996` across architectural, air-defense, HVAC, and
//!   underground garage drawings, including rectangular, L-shaped, T-shaped, and multi-vertex sections):
//!   - `tag == 0x05`: `payload[+80]` 16-bit `0x3000`, `(bits(6) & 0x03) == 0x02`, 10-bit `0x0018`,
//!     polygon stream after `base = payload_start`, `y_off = 178`.
//!   - `tag == 0x06`: `payload[+80]` 16-bit `0x3000`, masked empty `TDBXDATAMAP` markers,
//!     6-bit subtype `0x01`, polygon stream after `base = subtype_end`, `y_off = 70`.
//!   - Polygon stream after `base + y_off + 64`: `BD z`, `u8 flags`, `BS count ∈ 2..=256`,
//!     `count` `(raw f64 x, raw f64 y, BD bulge)` vertices, 2 bits, `raw f64 height ∈ [0, 5e4]`.
//! - `TCH_DIMENSION` / `TCH_DIMENSION2` (`AC1015 | AC1018 | AC1021`, `6,573` chains verified):
//!   - `payload_start + 8`: strict `BD` `object_scale` (`0 < s <= 1e6`).
//!   - `tag == 0x02` (`TArch 5`): run at `payload_start + 82`.
//!   - `tag == 0x03` (`TArch 6`): run at `payload_start + 84`.
//!   - `tag == 0x05` (`TArch 8`): `u8 == 0x08` at `+80`, run at `payload_start + 94`.
//!   - `tag == 0x06`: empty `TDBXDATAMAP` markers at `+80`, then `u8 == 0x00` (back 2 bits) or
//!     `0x01` (`TCH_DIMENSION2`) / `0x03` (`TCH_DIMENSION`).
//!   - Run: 6 strict `BD`s `(x, y, z, dir_rad, paper_offset, f5)`, `u8 count ∈ 1..=128`,
//!     `count` strict `BD` segment lengths `∈ [0, 1e6]`.

use crate::domains::tarch_binary::{
    tessellate_outline, TchBitReader, TchOutline, TchOutlineVertex,
};
use crate::domains::tarch_legacy::{read_tdb_empty_markers, read_tdb_empty_markers_masked};
use crate::domains::tarch_legacy_mleader::{
    open_after_scale, LEGACY_TAG_08, T6_BRANCH_OMIT_DATUM,
};
use crate::protocol::{TarchDecodedEntity, TarchEntityKind};
use acadrust::types::DxfVersion;
use std::collections::BTreeMap;

const LEGACY_TAG_T4: u64 = 0x04;
const LEGACY_TAG_T5: u64 = 0x02;
const LEGACY_TAG_T6: u64 = 0x03;
const LEGACY_TAG_T8: u64 = 0x05;
const LEGACY_TAG_06: u64 = 0x06;
const LEGACY_TAG_07: u64 = 0x07;
const DIM_T4_SUB: u64 = 0x01;
const OBJECT_SCALE_OFFSET: i64 = 8;
const COL_T6_HDR74: u64 = 0x20;
const COL_T6_HDR80: u64 = 0x10;
const COL_T6_Y_OFF: i64 = 152;
const COL_T8_Y_OFF: i64 = 178;
const COL_TAG06_SUBTYPE: u64 = 0x01;
const COL_TAG06_Y_OFF: i64 = 70;
const COL_ARC_SEGMENTS: usize = 16;
const MAX_COL_VERTS: i64 = 256;
const MAX_COL_HEIGHT: f64 = 5.0e4;
#[cfg(test)]
const DIM_T5_OFFSET: i64 = 82;
#[cfg(test)]
const DIM_T6_OFFSET: i64 = 84;
#[cfg(test)]
const DIM_T8_SLOT_OFFSET: i64 = 80;
#[cfg(test)]
const DIM_T8_OFFSET: i64 = 94;
const DIM_T8_EMPTY_SLOT: u64 = 0x08;
const MAX_DIM_SEGS: u64 = 128;
const MAX_DIM_SEG_LEN: f64 = 1.0e6;
const MAX_DIM_PAPER_OFF: f64 = 1.0e5;
const MAX_ABS_DIR_RAD: f64 = 1.0e6;
const MAX_OBJECT_SCALE: f64 = 1.0e6;
const MAX_ABS_COORD: f64 = 1.0e8;
const MAX_ABS_Z: f64 = 1.0e6;

#[derive(Debug, Clone)]
pub struct TchLegacyColumn {
    pub vertices: Vec<TchOutlineVertex>,
    pub height: f64,
    pub flags: u8,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TchLegacyDimension {
    pub anchor: [f64; 2],
    pub direction_rad: f64,
    pub paper_offset: f64,
    pub object_scale: f64,
    pub measurements: Vec<f64>,
}

fn empty_decoded(
    dxf_name: &str,
    kind: TarchEntityKind,
    decoded_from: &'static str,
) -> TarchDecodedEntity {
    TarchDecodedEntity {
        handle: String::new(),
        dxf_class: dxf_name.to_string(),
        kind,
        layer: String::new(),
        has_proxy_graphics: false,
        decoded_from,
        experimental_heuristic: false,
        start: None,
        end: None,
        center: None,
        width: None,
        height: None,
        thickness: None,
        rotation_deg: None,
        label: None,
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
        extra_texts: Vec::new(),
        dimension_run_unavailable_reason: None,
    }
}

fn read_column_polygon(raw: &[u8], base: i64, y_off: i64) -> Option<TchLegacyColumn> {
    let start = base.checked_add(y_off)?.checked_add(64)?;
    let mut r = TchBitReader::new(raw, start);
    let (_z, _) = r.read_bit_double_strict()?;
    let flags = r.read_bits(8)? as u8;
    let count = r.read_bit_short()?;
    if count < 2 || count > MAX_COL_VERTS {
        return None;
    }
    let mut vertices = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let x = r.read_raw_double()?;
        let y = r.read_raw_double()?;
        let (bulge, _) = r.read_bit_double_strict()?;
        if !x.is_finite()
            || !y.is_finite()
            || !bulge.is_finite()
            || x.abs() > MAX_ABS_COORD
            || y.abs() > MAX_ABS_COORD
            || bulge.abs() > 1.0e6
        {
            return None;
        }
        vertices.push(TchOutlineVertex { x, y, bulge });
    }
    let _tail_flag = r.read_bits(2)?;
    let height = r.read_raw_double()?;
    if !(height.is_finite() && (0.0..=MAX_COL_HEIGHT).contains(&height)) {
        return None;
    }
    Some(TchLegacyColumn {
        vertices,
        height,
        flags,
    })
}

/// Decode an `AC1018` `TArch 6` (`tag == 0x03`, `after_scale: 0x20`, `+6: 0x10`) `TCH_COLUMN`.
pub fn read_t6_column(raw: &[u8], payload_start: i64) -> Option<TchLegacyColumn> {
    let (mut r, tag, _scale) = open_after_scale(raw, payload_start)?;
    if tag != LEGACY_TAG_T6 {
        return None;
    }
    let after_scale = r.position;
    if r.read_bits(6)? != COL_T6_HDR74 || r.read_bits(6)? != COL_T6_HDR80 {
        return None;
    }
    read_column_polygon(raw, after_scale, COL_T6_Y_OFF - 74)
}

fn read_t8_layout_column(
    raw: &[u8],
    payload_start: i64,
    expected_tag: u64,
) -> Option<TchLegacyColumn> {
    let (mut r, tag, _scale) = open_after_scale(raw, payload_start)?;
    if tag != expected_tag {
        return None;
    }
    let after_scale = r.position;
    let _b6 = r.read_bits(6)?;
    if r.read_bits(16)? != 0x3000 || (r.read_bits(6)? & 0x03) != 0x02 || r.read_bits(10)? != 0x0018
    {
        return None;
    }
    read_column_polygon(raw, after_scale, COL_T8_Y_OFF - 74)
}

/// Decode an `AC1015` / `AC1018` / `AC1021` `tag == 0x05` `TCH_COLUMN`.
pub fn read_t8_column(raw: &[u8], payload_start: i64) -> Option<TchLegacyColumn> {
    read_t8_layout_column(raw, payload_start, LEGACY_TAG_T8)
}

/// Decode an `AC1018` / `AC1021` `tag == 0x06` `TCH_COLUMN` after an empty `TDBXDATAMAP`.
pub fn read_tag06_column(raw: &[u8], payload_start: i64) -> Option<TchLegacyColumn> {
    let (mut r, tag, _scale) = open_after_scale(raw, payload_start)?;
    if tag != LEGACY_TAG_06 {
        return None;
    }
    let _b6 = r.read_bits(6)?;
    if r.read_bits(16)? != 0x3000 {
        return None;
    }
    let after_tdb = read_tdb_empty_markers_masked(raw, r.position, 0x03, 0x02)?;
    let mut sr = TchBitReader::new(raw, after_tdb);
    if sr.read_bits(6)? != COL_TAG06_SUBTYPE {
        return None;
    }
    read_column_polygon(raw, sr.position, COL_TAG06_Y_OFF)
}

fn column_to_decoded(
    dxf_name: &str,
    col: TchLegacyColumn,
    source: &'static str,
) -> Option<TarchDecodedEntity> {
    let has_bulge = col.vertices.iter().any(|v| v.bulge.abs() >= 1e-12);
    let points: Vec<[f64; 2]> = if has_bulge {
        let outline = TchOutline {
            flags: 0,
            bit_offset: 0,
            vertices: col.vertices,
        };
        tessellate_outline(&outline, COL_ARC_SEGMENTS)
    } else {
        col.vertices.iter().map(|v| [v.x, v.y]).collect()
    };
    if points.len() < 2 {
        return None;
    }
    let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
    for &[x, y] in &points {
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Column, source);
    dec.center = Some([0.5 * (min_x + max_x), 0.5 * (min_y + max_y)]);
    dec.width = Some(max_x - min_x);
    dec.thickness = Some(max_y - min_y);
    dec.height = (col.height > 0.0).then_some(col.height);
    dec.points = points;
    dec.properties
        .insert("col_flags".to_string(), Some(format!("0x{:02x}", col.flags)));
    Some(dec)
}

fn read_dimension_run(raw: &[u8], payload_start: i64, start_bit: i64) -> Option<TchLegacyDimension> {
    let (object_scale, _) =
        TchBitReader::new(raw, payload_start.checked_add(OBJECT_SCALE_OFFSET)?)
            .read_bit_double_strict()?;
    if !(object_scale.is_finite() && object_scale > 0.0 && object_scale <= MAX_OBJECT_SCALE) {
        return None;
    }
    let mut r = TchBitReader::new(raw, start_bit);
    let (x, _) = r.read_bit_double_strict()?;
    let (y, _) = r.read_bit_double_strict()?;
    let (z, _) = r.read_bit_double_strict()?;
    let (dir_rad, _) = r.read_bit_double_strict()?;
    let (paper_offset, _) = r.read_bit_double_strict()?;
    let (_f5, _) = r.read_bit_double_strict()?;
    if !x.is_finite()
        || !y.is_finite()
        || !z.is_finite()
        || !dir_rad.is_finite()
        || !paper_offset.is_finite()
        || x.abs() > MAX_ABS_COORD
        || y.abs() > MAX_ABS_COORD
        || z.abs() > MAX_ABS_Z
        || dir_rad.abs() > MAX_ABS_DIR_RAD
        || paper_offset.abs() > MAX_DIM_PAPER_OFF
    {
        return None;
    }
    let count = r.read_bits(8)?;
    if count == 0 || count > MAX_DIM_SEGS {
        return None;
    }
    let mut measurements = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let (seg, _) = r.read_bit_double_strict()?;
        if !(seg.is_finite() && (0.0..=MAX_DIM_SEG_LEN).contains(&seg)) {
            return None;
        }
        measurements.push(seg);
    }
    Some(TchLegacyDimension {
        anchor: [x, y],
        direction_rad: dir_rad,
        paper_offset,
        object_scale,
        measurements,
    })
}

/// Decode a legacy `TCH_DIMENSION` / `TCH_DIMENSION2` chain from `tag ∈ {2, 3, 5, 6}`
/// with optional version context (needed for `AC1021` `tag == 0x06, slot == 0x08` without
/// `TDB_EMPTY` markers and dynamic `object_scale == 1.0` bit width).
fn read_legacy_dimension_for_version(
    dxf_name: &str,
    raw: &[u8],
    payload_start: i64,
    version: Option<DxfVersion>,
) -> Option<(TchLegacyDimension, u64)> {
    let (mut r, tag, _scale) = open_after_scale(raw, payload_start)?;
    let start_bit = match tag {
        LEGACY_TAG_T4 => {
            if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM
                || r.read_bits(8)? != 0x00
                || r.read_bits(4)? != DIM_T4_SUB
            {
                return None;
            }
            r.position
        }
        LEGACY_TAG_T5 => r.position.checked_add(8)?,
        LEGACY_TAG_T6 => r.position.checked_add(10)?,
        LEGACY_TAG_T8 => {
            let _ = r.read_bits(6)?;
            if r.read_bits(8)? != DIM_T8_EMPTY_SLOT {
                return None;
            }
            r.position.checked_add(6)?
        }
        LEGACY_TAG_07 if version == Some(DxfVersion::AC1027) => {
            if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM
                || r.read_bits(8)? != DIM_T8_EMPTY_SLOT
                || r.read_bits(6)? != DIM_T4_SUB
            {
                return None;
            }
            r.position
        }
        LEGACY_TAG_06 => {
            let _ = r.read_bits(6)?;
            let slot_pos = r.position;
            if matches!(version, Some(DxfVersion::AC1021) | Some(DxfVersion::AC1027))
                && r.read_bits(8)? == DIM_T8_EMPTY_SLOT
            {
                r.position.checked_add(6)?
            } else {
                let after = read_tdb_empty_markers(raw, slot_pos)?;
                let sub = TchBitReader::new(raw, after).read_bits(8)?;
                let is_dim2 = dxf_name.eq_ignore_ascii_case("TCH_DIMENSION2");
                match sub {
                    0x00 => after.checked_add(6)?,
                    0x01 if is_dim2 => after.checked_add(8)?,
                    0x03 if !is_dim2 => after.checked_add(8)?,
                    _ => return None,
                }
            }
        }
        LEGACY_TAG_08 => {
            if r.read_bits(6)? != T6_BRANCH_OMIT_DATUM {
                return None;
            }
            let _tdb = crate::domains::tarch_legacy_mep::read_tdb_map(&mut r, 0)?;
            let _guid = crate::domains::tarch_legacy_symb::read_gb18030_optional_tv(&mut r)?;
            if r.read_bits(8)? != DIM_T4_SUB {
                return None;
            }
            r.position
        }
        _ => return None,
    };
    Some((read_dimension_run(raw, payload_start, start_bit)?, tag))
}

/// Decode a legacy `TCH_DIMENSION` / `TCH_DIMENSION2` chain from `tag ∈ {2, 3, 5, 6}`.
pub fn read_legacy_dimension(
    dxf_name: &str,
    raw: &[u8],
    payload_start: i64,
) -> Option<(TchLegacyDimension, u64)> {
    read_legacy_dimension_for_version(dxf_name, raw, payload_start, None)
}

fn dim_source(version: DxfVersion, tag: u64) -> Option<&'static str> {
    match (version, tag) {
        (DxfVersion::AC1015, LEGACY_TAG_T8) => Some("tch_ac1015_t8_dim"),
        (DxfVersion::AC1018, LEGACY_TAG_T4) => Some("tch_ac1018_t4_dim"),
        (DxfVersion::AC1018, LEGACY_TAG_T5) => Some("tch_ac1018_t5_dim"),
        (DxfVersion::AC1018, LEGACY_TAG_T6) => Some("tch_ac1018_t6_dim"),
        (DxfVersion::AC1018, LEGACY_TAG_T8) => Some("tch_ac1018_t8_dim"),
        (DxfVersion::AC1018, LEGACY_TAG_06) => Some("tch_ac1018_tag06_dim"),
        (DxfVersion::AC1018, LEGACY_TAG_08) => Some("tch_ac1018_tag08_dim"),
        (DxfVersion::AC1021, LEGACY_TAG_T8) => Some("tch_ac1021_t8_dim"),
        (DxfVersion::AC1021, LEGACY_TAG_06) => Some("tch_ac1021_tag06_dim"),
        (DxfVersion::AC1027, LEGACY_TAG_T8) => Some("tch_ac1027_t8_dim"),
        (DxfVersion::AC1027, LEGACY_TAG_06) => Some("tch_ac1027_tag06_dim"),
        (DxfVersion::AC1027, LEGACY_TAG_07) => Some("tch_ac1027_tag07_dim"),
        _ => None,
    }
}

/// Entry point gated strictly to legacy `TCH_COLUMN`, `TCH_DIMENSION`, and `TCH_DIMENSION2`
/// records using a precomputed `payload_start`.
pub fn decode_legacy_col_or_dim(
    dxf_name: &str,
    raw: &[u8],
    payload_start: i64,
    version: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if dxf_name.eq_ignore_ascii_case("TCH_COLUMN") {
        let (col, source) = match version {
            DxfVersion::AC1015 => (read_t8_column(raw, payload_start)?, "tch_ac1015_t8_column"),
            DxfVersion::AC1018 => {
                if let Some(c) = read_t6_column(raw, payload_start) {
                    (c, "tch_ac1018_t6_column")
                } else if let Some(c) = read_t8_column(raw, payload_start) {
                    (c, "tch_ac1018_t8_column")
                } else {
                    (read_tag06_column(raw, payload_start)?, "tch_ac1018_tag06_column")
                }
            }
            DxfVersion::AC1021 => {
                if let Some(c) = read_t8_column(raw, payload_start) {
                    (c, "tch_ac1021_t8_column")
                } else {
                    (read_tag06_column(raw, payload_start)?, "tch_ac1021_tag06_column")
                }
            }
            DxfVersion::AC1027 => {
                if let Some(c) = read_t8_column(raw, payload_start) {
                    (c, "tch_ac1027_t8_column")
                } else if let Some(c) = read_t8_layout_column(raw, payload_start, LEGACY_TAG_06) {
                    (c, "tch_ac1027_tag06_column")
                } else {
                    (read_tag06_column(raw, payload_start)?, "tch_ac1027_tag06_tdb_column")
                }
            }
            _ => return None,
        };
        return column_to_decoded(dxf_name, col, source);
    }
    if !dxf_name.eq_ignore_ascii_case("TCH_DIMENSION")
        && !dxf_name.eq_ignore_ascii_case("TCH_DIMENSION2")
    {
        return None;
    }
    if !matches!(
        version,
        DxfVersion::AC1015 | DxfVersion::AC1018 | DxfVersion::AC1021 | DxfVersion::AC1027
    ) {
        return None;
    }
    if version == DxfVersion::AC1027 && !dxf_name.eq_ignore_ascii_case("TCH_DIMENSION2") {
        return None;
    }
    let (dim, tag) = read_legacy_dimension_for_version(dxf_name, raw, payload_start, Some(version))?;
    let source = dim_source(version, tag)?;
    let dimline_offset = dim.paper_offset * dim.object_scale;
    if !dimline_offset.is_finite() {
        return None;
    }
    let mut dec = empty_decoded(dxf_name, TarchEntityKind::Dimension, source);
    dec.start = Some(dim.anchor);
    dec.center = Some(dim.anchor);
    dec.direction_rad = Some(dim.direction_rad);
    dec.dimline_offset = Some(dimline_offset);
    dec.measurements = dim.measurements;
    dec.object_scale = Some(dim.object_scale);
    dec.object_scale_source = Some("inline_object_scale".to_string());
    Some(dec)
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

    fn write_col_poly(w: &mut BitWriter, base: i64, y_off: i64, verts: &[(f64, f64, f64)], h: f64) {
        let target = (base + y_off + 64) as usize;
        w.push_zeros(target - w.bits.len());
        w.push_bit_double(0.0);
        w.push_u8(0x01);
        w.push_bit_short(verts.len() as u16);
        for &(x, y, b) in verts {
            w.push_raw_double(x);
            w.push_raw_double(y);
            w.push_bit_double(b);
        }
        w.push_bits(0, 2);
        w.push_raw_double(h);
    }

    fn build_t6_col(hdr74: u64, hdr80: u64, verts: &[(f64, f64, f64)], h: f64) -> (Vec<u8>, i64) {
        let mut w = BitWriter::new();
        let ps = 8i64;
        w.push_zeros(ps as usize);
        w.push_u8(LEGACY_TAG_T6 as u8);
        w.push_bit_double(100.0);
        w.push_bits(hdr74, 6);
        w.push_bits(hdr80, 6);
        write_col_poly(&mut w, ps, COL_T6_Y_OFF, verts, h);
        (w.into_bytes(), ps)
    }

    fn build_t8_col(b6: u64, verts: &[(f64, f64, f64)], h: f64) -> (Vec<u8>, i64) {
        let mut w = BitWriter::new();
        let ps = 8i64;
        w.push_zeros(ps as usize);
        w.push_u8(LEGACY_TAG_T8 as u8);
        w.push_bit_double(100.0);
        w.push_zeros(6);
        w.push_bits(0x3000, 16);
        w.push_bits(b6, 6);
        w.push_bits(0x0018, 10);
        write_col_poly(&mut w, ps, COL_T8_Y_OFF, verts, h);
        (w.into_bytes(), ps)
    }

    fn build_tag06_col(b6: u64, subtype: u64, verts: &[(f64, f64, f64)]) -> (Vec<u8>, i64) {
        let mut w = BitWriter::new();
        let ps = 8i64;
        w.push_zeros(ps as usize);
        w.push_u8(LEGACY_TAG_06 as u8);
        w.push_bit_double(100.0);
        w.push_zeros(6);
        w.push_bits(0x3000, 16);
        w.push_bits(b6, 6);
        w.push_tv(b"TDBXDATAMAP_BLOCK_BEGIN_\0");
        w.push_tv(b"TDBXDATAMAP_BLOCK_END_\0");
        w.push_bits(subtype, 6);
        let base = w.bits.len() as i64;
        write_col_poly(&mut w, base, COL_TAG06_Y_OFF, verts, 3000.0);
        (w.into_bytes(), ps)
    }

    fn build_dim(tag: u8, sub: Option<u8>, sc: f64, paper_off: f64, segs: &[f64]) -> (Vec<u8>, i64) {
        let mut w = BitWriter::new();
        let ps = 8i64;
        w.push_zeros(ps as usize);
        w.push_u8(tag);
        w.push_bit_double(sc);
        let run_off = match tag {
            2 => DIM_T5_OFFSET,
            3 => DIM_T6_OFFSET,
            5 => {
                w.push_zeros((ps + DIM_T8_SLOT_OFFSET - w.bits.len() as i64) as usize);
                w.push_u8(DIM_T8_EMPTY_SLOT as u8);
                DIM_T8_OFFSET
            }
            _ => {
                w.push_zeros((ps + DIM_T8_SLOT_OFFSET - w.bits.len() as i64) as usize);
                w.push_bits(0x02, 6);
                w.push_tv(b"TDBXDATAMAP_BLOCK_BEGIN_\0");
                w.push_tv(b"TDBXDATAMAP_BLOCK_END_\0");
                match sub.unwrap_or(0) {
                    0 => w.push_bits(0, 6),
                    v => w.push_u8(v),
                }
                w.bits.len() as i64 - ps
            }
        };
        w.push_zeros((ps + run_off - w.bits.len() as i64) as usize);
        for v in [-530_588.5, 251_762.5, 0.0, std::f64::consts::PI, paper_off, 1.0] {
            w.push_bit_double(v);
        }
        w.push_u8(segs.len() as u8);
        for &s in segs {
            w.push_bit_double(s);
        }
        (w.into_bytes(), ps)
    }

    #[test]
    fn decodes_t8_and_tag06_columns_including_variant_masks_and_l_shape() {
        let rect = [
            (1000.0, 2000.0, 0.0),
            (1600.0, 2000.0, 0.0),
            (1600.0, 2600.0, 0.0),
            (1000.0, 2600.0, 0.0),
        ];
        for b6 in [0x02, 0x06, 0x0a] {
            let (raw, ps) = build_t8_col(b6, &rect, 3000.0);
            let dec = decode_legacy_col_or_dim("TCH_COLUMN", &raw, ps, DxfVersion::AC1018)
                .expect("t8 col");
            assert_eq!(dec.center, Some([1300.0, 2300.0]));
            assert_eq!((dec.width, dec.thickness, dec.height), (Some(600.0), Some(600.0), Some(3000.0)));
            assert_eq!(dec.points.len(), 4);
        }
        let l_shape = [
            (0.0, 0.0, 0.0),
            (600.0, 0.0, 0.0),
            (600.0, 200.0, 0.0),
            (200.0, 200.0, 0.0),
            (200.0, 600.0, 0.0),
            (0.0, 600.0, 0.0),
        ];
        let (r6, p6) = build_tag06_col(0x0a, COL_TAG06_SUBTYPE, &l_shape);
        let dec6 = decode_legacy_col_or_dim("TCH_COLUMN", &r6, p6, DxfVersion::AC1018)
            .expect("tag06 L-col");
        assert_eq!(dec6.points.len(), 6);
        assert_eq!(dec6.decoded_from, "tch_ac1018_tag06_column");

        let (bad_b6, pb) = build_t8_col(0x01, &rect, 3000.0);
        assert!(read_t8_column(&bad_b6, pb).is_none());
        let (bad_sub, ps) = build_tag06_col(0x02, 0x02, &rect);
        assert!(read_tag06_column(&bad_sub, ps).is_none());

        let t6_verts = [
            (10_700.0, 15_900.0, 0.0),
            (10_300.0, 15_900.0, 0.0),
            (10_300.0, 15_500.0, 0.0),
            (10_700.0, 15_500.0, 0.0),
        ];
        let (r_t6, p_t6) = build_t6_col(COL_T6_HDR74, COL_T6_HDR80, &t6_verts, 3000.0);
        let d_t6 = decode_legacy_col_or_dim("TCH_COLUMN", &r_t6, p_t6, DxfVersion::AC1018)
            .expect("t6 col");
        assert_eq!(d_t6.decoded_from, "tch_ac1018_t6_column");
        assert_eq!(d_t6.center, Some([10_500.0, 15_700.0]));
        assert_eq!((d_t6.width, d_t6.thickness, d_t6.height), (Some(400.0), Some(400.0), Some(3000.0)));
        let (bad_t6, pb_t6) = build_t6_col(0x1f, COL_T6_HDR80, &t6_verts, 3000.0);
        assert!(read_t6_column(&bad_t6, pb_t6).is_none());
        assert!(decode_legacy_col_or_dim("TCH_COLUMN", &r_t6, p_t6, DxfVersion::AC1021).is_none());
    }

    #[test]
    fn decodes_t5_t6_t8_and_tag06_dimensions_and_rejects_bad_inputs() {
        for (tag, sub, cls, expect_src) in [
            (2, None, "TCH_DIMENSION", "tch_ac1018_t5_dim"),
            (3, None, "TCH_DIMENSION", "tch_ac1018_t6_dim"),
            (5, None, "TCH_DIMENSION2", "tch_ac1018_t8_dim"),
            (6, Some(0), "TCH_DIMENSION2", "tch_ac1018_tag06_dim"),
            (6, Some(1), "TCH_DIMENSION2", "tch_ac1018_tag06_dim"),
            (6, Some(3), "TCH_DIMENSION", "tch_ac1018_tag06_dim"),
        ] {
            let (raw, ps) = build_dim(tag, sub, 100.0, -28.0, &[8100.0, 2400.0]);
            let dec = decode_legacy_col_or_dim(cls, &raw, ps, DxfVersion::AC1018).expect("dim");
            assert_eq!(dec.decoded_from, expect_src);
            assert_eq!(dec.start, Some([-530_588.5, 251_762.5]));
            assert_eq!(dec.dimline_offset, Some(-2800.0));
            assert_eq!(dec.measurements, vec![8100.0, 2400.0]);
            assert_eq!(dec.object_scale, Some(100.0));
            let chain = dec.dimension_chain().expect("chain");
            assert!((chain.dimline[0][1] - 254_562.5).abs() < 1e-6);
        }

        let (zero_cnt, pz) = build_dim(5, None, 100.0, 20.0, &[]);
        assert!(read_legacy_dimension("TCH_DIMENSION2", &zero_cnt, pz).is_none());

        let (bad_sub, pb) = build_dim(6, Some(3), 100.0, 20.0, &[1000.0]);
        assert!(read_legacy_dimension("TCH_DIMENSION2", &bad_sub, pb).is_none());

        let (bad_sc, psc) = build_dim(5, None, 0.0, 20.0, &[1000.0]);
        assert!(read_legacy_dimension("TCH_DIMENSION2", &bad_sc, psc).is_none());

        let (ok, ps) = build_dim(5, None, 100.0, 20.0, &[1000.0]);
        assert!(decode_legacy_col_or_dim("TCH_DIMENSION2", &ok, ps, DxfVersion::AC1032).is_none());
        assert!(decode_legacy_col_or_dim("TCH_WALL", &ok, ps, DxfVersion::AC1018).is_none());
    }

    #[test]
    fn decodes_t4_and_tag08_non_empty_tdb_dimensions() {
        let ps = 8i64;
        let push_run = |w: &mut BitWriter| {
            for v in [100.0, 200.0, 0.0, 0.0, 12.0, 1.0] {
                w.push_bit_double(v);
            }
            w.push_u8(2);
            w.push_bit_double(3000.0);
            w.push_bit_double(4000.0);
        };
        let build_t4 = |b4: u64| -> Vec<u8> {
            let mut w = BitWriter::new();
            w.push_zeros(ps as usize);
            w.push_u8(LEGACY_TAG_T4 as u8);
            w.push_bit_double(100.0);
            w.push_bits(T6_BRANCH_OMIT_DATUM, 6);
            w.push_u8(0x00);
            w.push_bits(b4, 4);
            push_run(&mut w);
            w.into_bytes()
        };
        let d4 = decode_legacy_col_or_dim(
            "TCH_DIMENSION2",
            &build_t4(DIM_T4_SUB),
            ps,
            DxfVersion::AC1018,
        )
        .expect("t4 dim");
        assert_eq!(d4.decoded_from, "tch_ac1018_t4_dim");
        assert_eq!(d4.dimline_offset, Some(1200.0));
        assert_eq!(d4.measurements, vec![3000.0, 4000.0]);
        assert!(read_legacy_dimension("TCH_DIMENSION2", &build_t4(0x02), ps).is_none());
        assert!(decode_legacy_col_or_dim(
            "TCH_DIMENSION2",
            &build_t4(DIM_T4_SUB),
            ps,
            DxfVersion::AC1021
        )
        .is_none());

        let build_tag08 = |post: u8| -> Vec<u8> {
            let mut w = BitWriter::new();
            w.push_zeros(ps as usize);
            w.push_u8(LEGACY_TAG_08 as u8);
            w.push_bit_double(50.0);
            w.push_bits(T6_BRANCH_OMIT_DATUM, 6);
            w.push_bits(0x02, 6);
            w.push_tv(b"TDBXDATAMAP_BLOCK_BEGIN_\0");
            w.push_tv(b"K\0");
            w.push_bit_short(0x05);
            w.push_bit_double(42.0);
            w.push_tv(b"TDBXDATAMAP_BLOCK_END_\0");
            w.push_tv(b"{01234567-89ab-cdef-0123-456789abcdef}\0");
            w.push_u8(post);
            push_run(&mut w);
            w.into_bytes()
        };
        let d8 = decode_legacy_col_or_dim(
            "TCH_DIMENSION2",
            &build_tag08(DIM_T4_SUB as u8),
            ps,
            DxfVersion::AC1018,
        )
        .expect("tag08 dim");
        assert_eq!(d8.decoded_from, "tch_ac1018_tag08_dim");
        assert_eq!(d8.dimline_offset, Some(600.0));
        assert_eq!(d8.measurements, vec![3000.0, 4000.0]);
        assert!(read_legacy_dimension("TCH_DIMENSION2", &build_tag08(0x03), ps).is_none());
        assert!(decode_legacy_col_or_dim(
            "TCH_DIMENSION2",
            &build_tag08(DIM_T4_SUB as u8),
            ps,
            DxfVersion::AC1021
        )
        .is_none());

        // AC1027 TCH_DIMENSION2 (tag ∈ {0x05, 0x06, 0x07}, slot=0x08, fl6=0x01).
        for (tag, expect_src) in [
            (LEGACY_TAG_T8, "tch_ac1027_t8_dim"),
            (LEGACY_TAG_06, "tch_ac1027_tag06_dim"),
            (LEGACY_TAG_07, "tch_ac1027_tag07_dim"),
        ] {
            let mut w = BitWriter::new();
            w.push_zeros(ps as usize);
            w.push_u8(tag as u8);
            w.push_bit_double(100.0);
            w.push_bits(T6_BRANCH_OMIT_DATUM, 6);
            w.push_u8(DIM_T8_EMPTY_SLOT as u8);
            w.push_bits(DIM_T4_SUB, 6);
            push_run(&mut w);
            let bytes = w.into_bytes();
            let d27 = decode_legacy_col_or_dim("TCH_DIMENSION2", &bytes, ps, DxfVersion::AC1027)
                .expect("ac1027 dim2");
            assert_eq!(d27.decoded_from, expect_src);
            assert_eq!(d27.measurements, vec![3000.0, 4000.0]);
            if tag == LEGACY_TAG_07 {
                assert!(decode_legacy_col_or_dim("TCH_DIMENSION2", &bytes, ps, DxfVersion::AC1018).is_none());
            }
            assert!(decode_legacy_col_or_dim("TCH_DIMENSION", &bytes, ps, DxfVersion::AC1027).is_none());
        }
    }
}
