//! Deterministic AC1018 legacy Tianzheng (`TArch 5` / `TArch 8`) decoders for
//! unencrypted `TCH_WALL` and `TCH_OPENING` payloads.
//!
//! Layout cross-checked against `DomCR/ACadSharp#1131` (Meatballovsky, 2026-10-25)
//! and validated strictly anchored from `common_payload_start(raw, handle_bits, AC1018)`
//! (`O(N)`, zero bit scans, zero XOR-key guesses):
//! - `tag == 0x02` (`TArch 5` unencrypted):
//!   - `TCH_WALL` at `payload_start + 82`: 6 strict `BitDouble`s `(start xyz, end xyz)`,
//!     `BitDouble bulge`, `BitShort flags`, 3 strict `BitDouble`s `(left, right, height)`.
//!     Wall centerline lies at `baseline + left_normal * (left - right) / 2` (validated:
//!     326/328 openings lie within `< 100 mm` of `+N` centerline, 144 within `< 1 mm`,
//!     vs median `200 mm` for `-N`). Curved walls (`|bulge| > 1e-12`) fail closed.
//!   - `TCH_OPENING` at `payload_start + 82`: 7 strict `BitDouble`s
//!     `(x, y, z=sill, width, half_wall_thick, height, rotation_rad)`.
//! - `tag == 0x05` (`TArch 8`):
//!   - `TCH_OPENING` with empty property slot (`byte at payload_start + 96 == 0x08`):
//!     7 strict `BitDouble`s at `payload_start + 110`.
//!   - `TCH_WALL` (`tag == 0x05`) and `TCH_OPENING` (`tag == 0x05, slot == 0x04`)
//!     intentionally return `None` until their encoding / property headers are mapped.

use crate::domains::tarch_binary::TchBitReader;
use crate::domains::tarch_tch::{common_payload_start, tch_wall_outline, TchWall};
use crate::protocol::{TarchDecodedEntity, TarchEntityKind};
use acadrust::types::DxfVersion;
use std::collections::BTreeMap;

const LEGACY_TAG_T5: u64 = 0x02;
const LEGACY_TAG_T8: u64 = 0x05;
const T8_OPENING_EMPTY_PROP_TAG: u64 = 0x08;
const T5_GEOM_OFFSET: i64 = 82;
const T8_OPENING_PROP_TAG_OFFSET: i64 = 96;
const T8_OPENING_EMPTY_GEOM_OFFSET: i64 = 110;
const MAX_ABS_COORD: f64 = 1.0e8;
const MAX_WALL_DIM: f64 = 5.0e4;
const MAX_OPENING_DIM: f64 = 2.0e4;
const MIN_WALL_LEN: f64 = 1.0e-3;
const MAX_ABS_ROT_RAD: f64 = std::f64::consts::TAU + 0.05;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TchLegacyOpening {
    pub position: [f64; 3],
    pub width: f64,
    pub half_thickness: f64,
    pub height: f64,
    pub rotation_rad: f64,
}

fn read_n_bit_doubles<const N: usize>(raw: &[u8], start_bit: i64) -> Option<([f64; N], i64)> {
    let mut r = TchBitReader::new(raw, start_bit);
    let mut out = [0.0f64; N];
    for slot in &mut out {
        let (v, _) = r.read_bit_double_strict()?;
        if !v.is_finite() {
            return None;
        }
        *slot = v;
    }
    Some((out, r.position))
}

fn empty_legacy_decoded(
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
        dimension_run_unavailable_reason: None,
    }
}

/// Decode an unencrypted `TArch 5` (`tag == 0x02`) straight `TCH_WALL`.
pub fn read_t5_wall(raw: &[u8], payload_start: i64) -> Option<TchWall> {
    if payload_start < 0 || TchBitReader::new(raw, payload_start).read_bits(8)? != LEGACY_TAG_T5 {
        return None;
    }
    let ([sx, sy, sz, ex, ey, ez], after_pts) =
        read_n_bit_doubles::<6>(raw, payload_start.checked_add(T5_GEOM_OFFSET)?)?;
    if [sx, sy, sz, ex, ey, ez].iter().any(|v| v.abs() > MAX_ABS_COORD) {
        return None;
    }
    let len = (ex - sx).hypot(ey - sy);
    if !len.is_finite() || len < MIN_WALL_LEN {
        return None;
    }
    let mut r = TchBitReader::new(raw, after_pts);
    let (bulge, _) = r.read_bit_double_strict()?;
    if !bulge.is_finite() || bulge.abs() > 1e-12 {
        return None;
    }
    let _flags = r.read_bit_short()?;
    let ([left, right, height], _) = read_n_bit_doubles::<3>(raw, r.position)?;
    let thickness = left + right;
    if !(thickness.is_finite()
        && thickness > 0.0
        && thickness <= MAX_WALL_DIM
        && left.abs() <= MAX_WALL_DIM
        && right.abs() <= MAX_WALL_DIM
        && height.is_finite()
        && height >= 0.0
        && height <= MAX_WALL_DIM)
    {
        return None;
    }
    Some(TchWall {
        start: [sx, sy, sz],
        end: [ex, ey, ez],
        left,
        right,
        height,
    })
}

fn validate_opening_values(vals: [f64; 7]) -> Option<TchLegacyOpening> {
    let [x, y, z, width, half_thickness, height, rotation_rad] = vals;
    if x.abs() > MAX_ABS_COORD
        || y.abs() > MAX_ABS_COORD
        || z.abs() > MAX_OPENING_DIM
        || !(width > 0.0 && width <= MAX_OPENING_DIM)
        || !(half_thickness > 0.0 && half_thickness <= MAX_OPENING_DIM)
        || !(height > 0.0 && height <= MAX_OPENING_DIM)
        || rotation_rad.abs() > MAX_ABS_ROT_RAD
    {
        return None;
    }
    Some(TchLegacyOpening {
        position: [x, y, z],
        width,
        half_thickness,
        height,
        rotation_rad,
    })
}

/// Decode an unencrypted `TArch 5` (`tag == 0x02`) `TCH_OPENING`.
pub fn read_t5_opening(raw: &[u8], payload_start: i64) -> Option<TchLegacyOpening> {
    if payload_start < 0 || TchBitReader::new(raw, payload_start).read_bits(8)? != LEGACY_TAG_T5 {
        return None;
    }
    let (vals, _) = read_n_bit_doubles::<7>(raw, payload_start.checked_add(T5_GEOM_OFFSET)?)?;
    validate_opening_values(vals)
}

/// Decode a `TArch 8` (`tag == 0x05`) `TCH_OPENING` with an empty property slot (`0x08`).
pub fn read_t8_opening_empty_props(raw: &[u8], payload_start: i64) -> Option<TchLegacyOpening> {
    if payload_start < 0 || TchBitReader::new(raw, payload_start).read_bits(8)? != LEGACY_TAG_T8 {
        return None;
    }
    let prop_tag =
        TchBitReader::new(raw, payload_start.checked_add(T8_OPENING_PROP_TAG_OFFSET)?)
            .read_bits(8)?;
    if prop_tag != T8_OPENING_EMPTY_PROP_TAG {
        return None;
    }
    let (vals, _) =
        read_n_bit_doubles::<7>(raw, payload_start.checked_add(T8_OPENING_EMPTY_GEOM_OFFSET)?)?;
    validate_opening_values(vals)
}

fn wall_to_decoded(dxf_name: &str, wall: TchWall) -> Option<TarchDecodedEntity> {
    let outline = tch_wall_outline(&wall);
    if outline.len() != 4 {
        return None;
    }
    let (dx, dy) = (wall.end[0] - wall.start[0], wall.end[1] - wall.start[1]);
    let len = dx.hypot(dy);
    if !len.is_finite() || len < MIN_WALL_LEN {
        return None;
    }
    let (nx, ny) = (-dy / len, dx / len);
    let offset = 0.5 * (wall.left - wall.right);
    let start = [wall.start[0] + offset * nx, wall.start[1] + offset * ny];
    let end = [wall.end[0] + offset * nx, wall.end[1] + offset * ny];
    let mut dec = empty_legacy_decoded(dxf_name, TarchEntityKind::Wall, "tch_ac1018_t5_wall");
    dec.start = Some(start);
    dec.end = Some(end);
    dec.center = Some([0.5 * (start[0] + end[0]), 0.5 * (start[1] + end[1])]);
    dec.thickness = Some(wall.left + wall.right);
    dec.height = (wall.height > 0.0).then_some(wall.height);
    dec.points = outline;
    dec.properties
        .insert("left_offset".to_string(), Some(format!("{:.3}", wall.left)));
    dec.properties
        .insert("right_offset".to_string(), Some(format!("{:.3}", wall.right)));
    Some(dec)
}

fn opening_to_decoded(
    dxf_name: &str,
    op: TchLegacyOpening,
    source: &'static str,
) -> TarchDecodedEntity {
    let mut dec = empty_legacy_decoded(dxf_name, TarchEntityKind::Opening, source);
    dec.center = Some([op.position[0], op.position[1]]);
    dec.width = Some(op.width);
    dec.height = Some(op.height);
    dec.thickness = Some(2.0 * op.half_thickness);
    dec.rotation_deg = Some(op.rotation_rad.to_degrees());
    dec.properties
        .insert("sill_height".to_string(), Some(format!("{:.3}", op.position[2])));
    dec
}

/// Entry point gated strictly to AC1018 legacy `TCH_WALL` / `TCH_OPENING` records.
pub fn decode_legacy_entity(
    dxf_name: &str,
    raw: &[u8],
    handle_bits: i64,
    version: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if version != DxfVersion::AC1018 {
        return None;
    }
    let is_wall = dxf_name.eq_ignore_ascii_case("TCH_WALL");
    let is_opening = dxf_name.eq_ignore_ascii_case("TCH_OPENING");
    if !is_wall && !is_opening {
        return None;
    }
    let payload_start = common_payload_start(raw, handle_bits, version)?;
    if is_wall {
        let wall = read_t5_wall(raw, payload_start)?;
        wall_to_decoded(dxf_name, wall)
    } else if let Some(op) = read_t5_opening(raw, payload_start) {
        Some(opening_to_decoded(dxf_name, op, "tch_ac1018_t5_opening"))
    } else {
        let op = read_t8_opening_empty_props(raw, payload_start)?;
        Some(opening_to_decoded(dxf_name, op, "tch_ac1018_t8_opening"))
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

    fn build_t5_wall(bulge: f64, left: f64, right: f64, height: f64) -> (Vec<u8>, i64) {
        let mut w = BitWriter::new();
        let ps = 8i64;
        w.push_zeros(ps as usize);
        w.push_u8(LEGACY_TAG_T5 as u8);
        w.push_zeros((ps + T5_GEOM_OFFSET - w.bits.len() as i64) as usize);
        for v in [1000.0, 2000.0, 0.0, 5000.0, 2000.0, 0.0] {
            w.push_bit_double(v);
        }
        w.push_bit_double(bulge);
        w.push_bit_short(35);
        for v in [left, right, height] {
            w.push_bit_double(v);
        }
        (w.into_bytes(), ps)
    }

    fn build_opening(tag: u8, prop_tag: Option<u8>, vals: [f64; 7]) -> (Vec<u8>, i64) {
        let mut w = BitWriter::new();
        let ps = 8i64;
        w.push_zeros(ps as usize);
        w.push_u8(tag);
        let geom_off = if let Some(pt) = prop_tag {
            w.push_zeros((ps + T8_OPENING_PROP_TAG_OFFSET - w.bits.len() as i64) as usize);
            w.push_u8(pt);
            T8_OPENING_EMPTY_GEOM_OFFSET
        } else {
            T5_GEOM_OFFSET
        };
        w.push_zeros((ps + geom_off - w.bits.len() as i64) as usize);
        for v in vals {
            w.push_bit_double(v);
        }
        (w.into_bytes(), ps)
    }

    #[test]
    fn decodes_t5_wall_asymmetric_centerline_and_openings() {
        let (raw, ps) = build_t5_wall(0.0, -100.0, 300.0, 5000.0);
        let wall = read_t5_wall(&raw, ps).expect("t5 wall");
        let dec = wall_to_decoded("TCH_WALL", wall).expect("wall decoded");
        assert_eq!(dec.thickness, Some(200.0));
        assert_eq!(dec.height, Some(5000.0));
        // Left normal of +X is +Y; offset = 0.5 * (-100 - 300) = -200 => centerline y = 1800.
        assert_eq!(dec.start, Some([1000.0, 1800.0]));
        assert_eq!(dec.end, Some([5000.0, 1800.0]));
        assert_eq!(dec.points.len(), 4);

        let vals = [2500.0, 1800.0, 800.0, 1500.0, 100.0, 2100.0, std::f64::consts::FRAC_PI_2];
        let (raw_t5, ps_t5) = build_opening(LEGACY_TAG_T5 as u8, None, vals);
        let op5 = read_t5_opening(&raw_t5, ps_t5).expect("t5 opening");
        assert!((op5.width - 1500.0).abs() < 1e-9);
        assert!((op5.position[2] - 800.0).abs() < 1e-9);

        let (raw_t8, ps_t8) =
            build_opening(LEGACY_TAG_T8 as u8, Some(T8_OPENING_EMPTY_PROP_TAG as u8), vals);
        let op8 = read_t8_opening_empty_props(&raw_t8, ps_t8).expect("t8 opening");
        let dec8 = opening_to_decoded("TCH_OPENING", op8, "tch_ac1018_t8_opening");
        assert_eq!(dec8.thickness, Some(200.0));
        assert_eq!(dec8.rotation_deg, Some(90.0));
    }

    #[test]
    fn rejects_curved_wall_encrypted_t8_wall_nonempty_prop_slot_and_bad_inputs() {
        let (curved, ps) = build_t5_wall(0.25, 100.0, 100.0, 3000.0);
        assert!(read_t5_wall(&curved, ps).is_none());

        let (neg_thick, ps) = build_t5_wall(0.0, -200.0, 100.0, 3000.0);
        assert!(read_t5_wall(&neg_thick, ps).is_none());

        let (mut enc_wall, ps) = build_t5_wall(0.0, 100.0, 100.0, 3000.0);
        enc_wall[1] = LEGACY_TAG_T8 as u8;
        assert!(read_t5_wall(&enc_wall, ps).is_none());

        let vals = [2500.0, 1800.0, 0.0, 1500.0, 100.0, 2100.0, 0.0];
        let (prop_slot_04, ps_04) = build_opening(LEGACY_TAG_T8 as u8, Some(0x04), vals);
        assert!(read_t8_opening_empty_props(&prop_slot_04, ps_04).is_none());

        let (nan_op, ps_n) =
            build_opening(LEGACY_TAG_T5 as u8, None, [f64::NAN, 0.0, 0.0, 1000.0, 100.0, 2000.0, 0.0]);
        assert!(read_t5_opening(&nan_op, ps_n).is_none());
        assert!(read_t5_opening(&[], 0).is_none());
        assert!(decode_legacy_entity("TCH_WALL", &curved, 0, DxfVersion::AC1021).is_none());
    }
}
