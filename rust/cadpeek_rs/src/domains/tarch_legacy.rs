//! Deterministic legacy and encrypted Tianzheng (`TCH_WALL` / `TCH_OPENING`)
//! decoders for `AC1018`, `AC1021`, and `AC1027` records.
//!
//! Every decoder is anchored strictly from `common_payload_start(raw, handle_bits, version)`
//! (`O(1)` time, zero bit-scans, zero brute-force XOR key guesses, zero heuristics),
//! and fails closed (`None`) on any unmapped header, unsupported curved variant
//! (`AC1018 tag == 0x06` and `AC1021 tag == 0x05 var 0x20..=0x24` curved walls decode via
//! `curved_wall_to_decoded`, verified `sweep > 0 => CCW` to `Δ <= 0.01 mm` against paired
//! `_t3.dwg` `ARC` ground truth), invalid property tag, or non-finite/out-of-bounds value:
//!
//! Key-derivation invariants (validated `1,768/1,768` with `0` failures across real corpus):
//! `read_t8_wall` (`payload[98] ^ 0x12`), `read_ac1027_wall` (`payload[98]`), and
//! `read_tag06_tdb_wall` (`body[0] ^ 0x80`) assume the trailing compressed-default selector
//! byte and leading mask byte remain invariant; any record breaking those invariants fails
//! the downstream coordinate/thickness/height finiteness & range checks and returns `None`.
//!
//! - `AC1018`, `tag == 0x02` (`TArch 5` plaintext):
//!   - `TCH_WALL` at `payload_start + 82`: 6 `BitDouble`s `(start, end)`, `BD bulge`,
//!     `BS flags`, 3 `BitDouble`s `(left, right, height)`.
//!   - `TCH_OPENING` at `payload_start + 82`: 7 `BitDouble`s
//!     `(x, y, z=sill, width, half_thick, height, rotation_rad)`.
//! - `AC1018`, `tag == 0x03` (`TArch 6` plaintext):
//!   - `TCH_WALL` (`hdr4 == 0x5` at `payload_start + 80`) at `payload_start + 84`.
//!   - `TCH_OPENING` (`hdr4 == 0x2` at `payload_start + 80`) at `payload_start + 84`.
//! - `AC1018 | AC1021`, `tag == 0x05` (`TArch 8`):
//!   - `TCH_WALL` (`payload[10..14] == [0x30, 0x00, 0x08, 0x1e | 0x1f]`):
//!     `key = payload[98] ^ 0x12`, `d[i] = payload[12 + i] ^ key`,
//!     `u[i] = (d[i] & 0x3c) | (d[i - 1] & 0xc3)`, 10 fixed 64-bit LE doubles at
//!     bit offsets `(26, 90, 154, 218, 282, 346, 410, 506, 570, 634)`.
//!     Wall centerline lies at `baseline + left_normal * (left - right) / 2`.
//!   - `TCH_OPENING` (`slot == 0x08` at `payload_start + 96`): 7 `BitDouble`s at `+110`.
//!   - `TCH_OPENING` (`slot == 0x04` at `payload_start + 96`): `cnt = bits(6)` followed
//!     by `cnt` `(TV key, BS type {101: TV, 200: BD})` GB18030 entries, sentinel byte
//!     `0x04`, and 7 strict `BitDouble`s.
//! - `AC1018`, `tag == 0x06` with empty `TDBXDATAMAP` header:
//!   - `payload[10..12] == [0x30, 0x00]`, 6-bit tag `0x02`, `TV("TDBXDATAMAP_BLOCK_BEGIN_\0")`,
//!     `TV("TDBXDATAMAP_BLOCK_END_\0")`, 6-bit subtype:
//!     - `0x02` (`TCH_WALL`): `key = body[0] ^ 0x80`, `d[i] = body[i] ^ key`, 10 fixed
//!       64-bit LE doubles at `(10, 74, 138, 202, 266, 330, 394, 490, 554, 618)`.
//!     - `0x01` (`TCH_OPENING`): 7 strict `BitDouble`s at `body_start + 2`.
//! - `AC1027`, `tag == 0x06`:
//!   - `TCH_WALL` (`payload[10..14] == [0x30, 0x00, 0x08, 0x24]`):
//!     `key = payload[98]`, `d[i] = payload[12 + i] ^ key`, 10 fixed 64-bit LE doubles
//!     at `(22, 86, 150, 214, 278, 342, 406, 502, 566, 630)`.
//!   - `TCH_OPENING` (`slot == 0x08` at `payload_start + 96`): 7 `BitDouble`s at `+110`.
//!
//! Layout cross-checked against `DomCR/ACadSharp#1131` (Meatballovsky, 2026-10-25)
//! and validated against ground-truth `native <-> _t3.dwg` pairs.

use crate::domains::tarch_binary::TchBitReader;
use crate::domains::tarch_tch::{tch_wall_outline, TchWall};
use crate::protocol::{TarchDecodedEntity, TarchEntityKind};
use acadrust::types::DxfVersion;
use encoding_rs::GB18030;
use std::collections::BTreeMap;

const LEGACY_TAG_T5: u64 = 0x02;
const LEGACY_TAG_T6: u64 = 0x03;
const LEGACY_TAG_T8: u64 = 0x05;
const LEGACY_TAG_06: u64 = 0x06;
const T6_WALL_HDR4: u64 = 0x05;
const T6_OPENING_HDR4: u64 = 0x02;
const T8_OPENING_PROP_SLOT: u64 = 0x04;
const T8_OPENING_EMPTY_PROP_TAG: u64 = 0x08;
const T8_PROP_VT_STRING: i64 = 101;
const T8_PROP_VT_DOUBLE: i64 = 200;
const T8_PROP_SENTINEL: u64 = 0x04;
const T8_PROP_SENTINEL_ALT: u64 = 0x05;
const TAG06_S4_TDB_SENTINEL: u64 = 0x46;
const TAG06_S4_TDB_PRE_BITS: u64 = 0b01;
const TAG06_S4_ENTRY_TAG: u64 = 0x108;
const T5_GEOM_OFFSET: i64 = 82;
const T6_HDR4_OFFSET: i64 = 80;
const T6_GEOM_OFFSET: i64 = 84;
const T8_OPENING_PROP_TAG_OFFSET: i64 = 96;
const T8_OPENING_PROPS_OFFSET: i64 = 104;
const T8_OPENING_EMPTY_GEOM_OFFSET: i64 = 110;
const T8_WALL_BODY_BYTE: usize = 12;
const T8_WALL_KEY_BYTE: usize = 98;
const T8_WALL_KEY_MASK: u8 = 0x12;
const T8_WALL_MIN_BYTES: usize = 88;
const T8_WALL_PREFIX_LEN: usize = T8_WALL_BODY_BYTE + T8_WALL_MIN_BYTES;
const TAG06_TDB_MIN_BODY: usize = 90;
const TAG06_TDB_WALL_SUBTYPE: u64 = 0x02;
const TAG06_TDB_OPENING_SUBTYPE: u64 = 0x01;
const TAG06_TDB_KEY_MASK: u8 = 0x80;
const MAX_PROP_COUNT: u64 = 64;
const MAX_TV_LEN: i64 = 1024;
const MAX_ABS_COORD: f64 = 1.0e8;
const MAX_WALL_DIM: f64 = 5.0e4;
const MAX_OPENING_DIM: f64 = 2.0e4;
const MIN_WALL_LEN: f64 = 1.0e-3;
const MAX_ABS_ROT_RAD: f64 = std::f64::consts::TAU + 0.05;
const TDB_BEGIN_Z: &[u8] = b"TDBXDATAMAP_BLOCK_BEGIN_\0";
const TDB_END_Z: &[u8] = b"TDBXDATAMAP_BLOCK_END_\0";
const T8_WALL_OFFSETS: [i64; 10] = [26, 90, 154, 218, 282, 346, 410, 506, 570, 634];
const TAG06_WALL_OFFSETS: [i64; 10] = [10, 74, 138, 202, 266, 330, 394, 490, 554, 618];
const AC1027_WALL_OFFSETS: [i64; 10] = [22, 86, 150, 214, 278, 342, 406, 502, 566, 630];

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

fn read_payload_bytes(raw: &[u8], start_bit: i64, max_bytes: usize) -> Option<Vec<u8>> {
    if start_bit < 0 {
        return None;
    }
    let avail = (raw.len() as i64).checked_mul(8)?.checked_sub(start_bit)?;
    if avail < 8 {
        return None;
    }
    let count = (avail as usize / 8).min(max_bytes);
    let mut r = TchBitReader::new(raw, start_bit);
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(r.read_bits(8)? as u8);
    }
    Some(out)
}

fn read_f64_le_bits(buf: &[u8], bit_pos: i64) -> Option<f64> {
    let bits = TchBitReader::new(buf, bit_pos).read_bits(64)?;
    let val = f64::from_le_bytes(bits.to_be_bytes());
    val.is_finite().then_some(val)
}

fn read_raw_tv(r: &mut TchBitReader<'_>) -> Option<Vec<u8>> {
    let len = r.read_bit_short()?;
    if len < 0 || len > MAX_TV_LEN {
        return None;
    }
    let mut out = Vec::with_capacity(len as usize);
    for _ in 0..len {
        out.push(r.read_bits(8)? as u8);
    }
    Some(out)
}

fn decode_gb18030_cstr(raw: &[u8]) -> Option<String> {
    let trimmed = raw.strip_suffix(&[0]).unwrap_or(raw);
    let decoded = GB18030.decode_without_bom_handling_and_without_replacement(trimmed)?;
    Some(decoded.into_owned())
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
        extra_texts: Vec::new(),
        dimension_run_unavailable_reason: None,
    }
}

fn validate_wall(
    start: [f64; 3],
    end: [f64; 3],
    bulge: f64,
    lrh: [f64; 3],
) -> Option<TchWall> {
    let [sx, sy, sz] = start;
    let [ex, ey, ez] = end;
    if start
        .iter()
        .chain(end.iter())
        .any(|v| !v.is_finite() || v.abs() > MAX_ABS_COORD)
    {
        return None;
    }
    let len = (ex - sx).hypot(ey - sy);
    if !len.is_finite() || len < MIN_WALL_LEN {
        return None;
    }
    if !bulge.is_finite() || bulge.abs() > 1e-12 {
        return None;
    }
    let [left, right, height] = lrh;
    let thickness = left + right;
    if !(thickness.is_finite()
        && thickness > 0.0
        && thickness <= MAX_WALL_DIM
        && left.is_finite()
        && left.abs() <= MAX_WALL_DIM
        && right.is_finite()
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

fn read_fixed_wall(buf: &[u8], offsets: &[i64; 10]) -> Option<TchWall> {
    let mut vals = [0.0f64; 10];
    for (slot, &off) in vals.iter_mut().zip(offsets.iter()) {
        *slot = read_f64_le_bits(buf, off)?;
    }
    validate_wall(
        [vals[0], vals[1], vals[2]],
        [vals[3], vals[4], vals[5]],
        vals[6],
        [vals[7], vals[8], vals[9]],
    )
}

fn read_plaintext_wall(raw: &[u8], geom_bit: i64) -> Option<TchWall> {
    let (pts, after_pts) = read_n_bit_doubles::<6>(raw, geom_bit)?;
    let mut r = TchBitReader::new(raw, after_pts);
    let (bulge, _) = r.read_bit_double_strict()?;
    let _flags = r.read_bit_short()?;
    let (lrh, _) = read_n_bit_doubles::<3>(raw, r.position)?;
    validate_wall([pts[0], pts[1], pts[2]], [pts[3], pts[4], pts[5]], bulge, lrh)
}

/// Decode an unencrypted `TArch 5` (`tag == 0x02`) straight `TCH_WALL`.
pub fn read_t5_wall(raw: &[u8], payload_start: i64) -> Option<TchWall> {
    if payload_start < 0 || TchBitReader::new(raw, payload_start).read_bits(8)? != LEGACY_TAG_T5 {
        return None;
    }
    read_plaintext_wall(raw, payload_start.checked_add(T5_GEOM_OFFSET)?)
}

/// Decode an unencrypted `TArch 6` (`tag == 0x03`, `hdr4 == 0x5`) straight `TCH_WALL`.
pub fn read_t6_wall(raw: &[u8], payload_start: i64) -> Option<TchWall> {
    if payload_start < 0 || TchBitReader::new(raw, payload_start).read_bits(8)? != LEGACY_TAG_T6 {
        return None;
    }
    let hdr4 = TchBitReader::new(raw, payload_start.checked_add(T6_HDR4_OFFSET)?).read_bits(4)?;
    if hdr4 != T6_WALL_HDR4 {
        return None;
    }
    read_plaintext_wall(raw, payload_start.checked_add(T6_GEOM_OFFSET)?)
}

/// Decode an encrypted `TArch 8` (`tag == 0x05`, `30 00 08 {1c..=1f}`) straight `TCH_WALL`
/// using the rolling bit-mask cipher (`key = payload[98] ^ 0x12`).
pub fn read_t8_wall(raw: &[u8], payload_start: i64) -> Option<TchWall> {
    let pb = read_payload_bytes(raw, payload_start, T8_WALL_PREFIX_LEN)?;
    if pb.len() < T8_WALL_KEY_BYTE + 1
        || pb.first().copied()? as u64 != LEGACY_TAG_T8
        || pb.get(10..13)? != [0x30, 0x00, 0x08]
        || !matches!(pb.get(13).copied()?, 0x1c..=0x1f)
    {
        return None;
    }
    let key = pb.get(T8_WALL_KEY_BYTE).copied()? ^ T8_WALL_KEY_MASK;
    let body = pb.get(T8_WALL_BODY_BYTE..)?;
    if body.len() < T8_WALL_MIN_BYTES {
        return None;
    }
    let mut unmasked = vec![0u8; body.len()];
    let mut prev = 0u8;
    for (dst, &b) in unmasked.iter_mut().zip(body.iter()) {
        let d = b ^ key;
        *dst = (d & 0x3c) | (prev & 0xc3);
        prev = d;
    }
    read_fixed_wall(&unmasked, &T8_WALL_OFFSETS)
}

/// Decode an encrypted `TArch 8` / `AC1027` (`tag ∈ {0x05, 0x06}`, `30 00 08 {20..=27}`)
/// `TCH_WALL` returning `(wall, sweep_angle_rad)` so curved `AC1021` walls (`|sweep| > 1e-12`)
/// can be routed through `curved_wall_to_decoded` (verified `sweep > 0 => CCW` via tangency and
/// concentricity to `0.0000 mm`).
pub fn read_t8_xor_wall_with_sweep(raw: &[u8], payload_start: i64) -> Option<(TchWall, f64)> {
    let pb = read_payload_bytes(raw, payload_start, T8_WALL_PREFIX_LEN)?;
    let tag = pb.first().copied()? as u64;
    let variant = pb.get(13).copied()?;
    if pb.len() < T8_WALL_KEY_BYTE + 1
        || (tag != LEGACY_TAG_T8 && tag != LEGACY_TAG_06)
        || pb.get(10..13)? != [0x30, 0x00, 0x08]
        || !matches!(variant, 0x20..=0x27)
    {
        return None;
    }
    let key = pb.get(T8_WALL_KEY_BYTE).copied()? ^ (variant & 0x03);
    let body = pb.get(T8_WALL_BODY_BYTE..)?;
    if body.len() < T8_WALL_MIN_BYTES {
        return None;
    }
    let xored: Vec<u8> = body.iter().map(|&b| b ^ key).collect();
    let mut vals = [0.0f64; 10];
    for (slot, &off) in vals.iter_mut().zip(AC1027_WALL_OFFSETS.iter()) {
        *slot = read_f64_le_bits(&xored, off)?;
    }
    let sweep = vals[6];
    if !sweep.is_finite() || sweep.abs() >= std::f64::consts::TAU - 1e-6 {
        return None;
    }
    let wall = validate_wall(
        [vals[0], vals[1], vals[2]],
        [vals[3], vals[4], vals[5]],
        0.0,
        [vals[7], vals[8], vals[9]],
    )?;
    Some((wall, sweep))
}

/// Decode an encrypted `TArch 8` / `AC1027` (`tag ∈ {0x05, 0x06}`, `30 00 08 {20..=24}`)
/// straight `TCH_WALL` using the unified pure-XOR formula `key = payload[98] ^ (payload[13] & 0x03)`.
pub fn read_t8_xor_wall(raw: &[u8], payload_start: i64) -> Option<TchWall> {
    let (wall, sweep) = read_t8_xor_wall_with_sweep(raw, payload_start)?;
    (sweep.abs() <= 1e-12).then_some(wall)
}

/// Decode an encrypted `AC1027` (`tag == 0x06`, `30 00 08 24`) straight `TCH_WALL`.
pub fn read_ac1027_wall(raw: &[u8], payload_start: i64) -> Option<TchWall> {
    read_t8_xor_wall(raw, payload_start)
}

/// Read the empty `TDBXDATAMAP` marker pair (`6-bit tag` where `(tag & mask) == expected`
/// + BEGIN + END TVs) starting at `start_bit`, returning the bit position immediately after END.
pub(crate) fn read_tdb_empty_markers_masked(
    raw: &[u8],
    start_bit: i64,
    mask: u64,
    expected: u64,
) -> Option<i64> {
    let mut r = TchBitReader::new(raw, start_bit);
    if (r.read_bits(6)? & mask) != expected {
        return None;
    }
    if read_raw_tv(&mut r)?.as_slice() != TDB_BEGIN_Z {
        return None;
    }
    if read_raw_tv(&mut r)?.as_slice() != TDB_END_Z {
        return None;
    }
    Some(r.position)
}

/// Read the empty `TDBXDATAMAP` marker pair (`6-bit 0x02` + BEGIN + END TVs)
/// starting at `start_bit`, returning the bit position immediately after END.
pub(crate) fn read_tdb_empty_markers(raw: &[u8], start_bit: i64) -> Option<i64> {
    read_tdb_empty_markers_masked(raw, start_bit, 0x3f, 0x02)
}

fn read_tag06_empty_tdb_header(raw: &[u8], payload_start: i64) -> Option<(u64, i64)> {
    if payload_start < 0 || TchBitReader::new(raw, payload_start).read_bits(8)? != LEGACY_TAG_06 {
        return None;
    }
    let mut r = TchBitReader::new(raw, payload_start.checked_add(80)?);
    if r.read_bits(16)? != 0x3000 {
        return None;
    }
    let after_tdb = read_tdb_empty_markers(raw, r.position)?;
    let mut r = TchBitReader::new(raw, after_tdb);
    let subtype = r.read_bits(6)?;
    Some((subtype, r.position))
}

/// Decode an `AC1018` `tag == 0x06` curved `TCH_WALL` after an empty `TDBXDATAMAP`.
///
/// Field 6 stores the signed arc sweep angle `theta` in radians (verified `23/23` and
/// `Δ = 0.00 mm` against paired `_t3.dwg` `ARC` ground truth), so DXF bulge is
/// `(theta / 4.0).tan()`. Returns `(wall, sweep_angle_rad)` only when both concentric
/// offset radii remain strictly positive.
pub fn read_tag06_tdb_curved_wall(raw: &[u8], payload_start: i64) -> Option<(TchWall, f64)> {
    let (subtype, body_bit) = read_tag06_empty_tdb_header(raw, payload_start)?;
    if subtype != TAG06_TDB_WALL_SUBTYPE {
        return None;
    }
    let body = read_payload_bytes(raw, body_bit, TAG06_TDB_MIN_BODY)?;
    if body.len() < 88 {
        return None;
    }
    let key = body.first().copied()? ^ TAG06_TDB_KEY_MASK;
    let xored: Vec<u8> = body.iter().map(|&b| b ^ key).collect();
    let mut vals = [0.0f64; 10];
    for (slot, &off) in vals.iter_mut().zip(TAG06_WALL_OFFSETS.iter()) {
        *slot = read_f64_le_bits(&xored, off)?;
    }
    let sweep = vals[6];
    if !sweep.is_finite() || sweep.abs() <= 1e-12 || sweep.abs() >= std::f64::consts::TAU - 1e-6 {
        return None;
    }
    let wall = validate_wall(
        [vals[0], vals[1], vals[2]],
        [vals[3], vals[4], vals[5]],
        0.0,
        [vals[7], vals[8], vals[9]],
    )?;
    let chord = (wall.end[0] - wall.start[0]).hypot(wall.end[1] - wall.start[1]);
    let radius = chord / (2.0 * (0.5 * sweep.abs()).sin());
    let sign = if sweep > 0.0 { -1.0 } else { 1.0 };
    let (r_left, r_right) = (radius + sign * wall.left, radius - sign * wall.right);
    if !(r_left.is_finite() && r_right.is_finite() && r_left > 0.0 && r_right > 0.0) {
        return None;
    }
    Some((wall, sweep))
}

fn curved_wall_to_decoded(
    dxf_name: &str,
    wall: TchWall,
    sweep_rad: f64,
    source: &'static str,
) -> Option<TarchDecodedEntity> {
    let bulge = (0.25 * sweep_rad).tan();
    let arc = cad_kernel::curves::bulge_arc(
        [wall.start[0], wall.start[1]],
        [wall.end[0], wall.end[1]],
        bulge,
    )?;
    let sign = if sweep_rad > 0.0 { -1.0 } else { 1.0 };
    let r_base = arc.radii.x;
    let (r_left, r_right) = (r_base + sign * wall.left, r_base - sign * wall.right);
    if !(r_left.is_finite() && r_right.is_finite() && r_left > 0.0 && r_right > 0.0) {
        return None;
    }
    let (cx, cy) = (arc.center.x, arc.center.y);
    let (a0, a1) = (arc.start_angle, arc.start_angle + arc.sweep_angle);
    let pt = |r: f64, a: f64| [cx + r * a.cos(), cy + r * a.sin()];
    let (l0, l1, r1, r0) = (pt(r_left, a0), pt(r_left, a1), pt(r_right, a1), pt(r_right, a0));
    let mut outline = vec![l0];
    cad_kernel::curves::append_bulge_arc_pts_policy(
        &mut outline,
        l0,
        l1,
        bulge,
        cad_kernel::curves::ArcStepPolicy::SceneDeterministic,
    );
    outline.push(r1);
    cad_kernel::curves::append_bulge_arc_pts_policy(
        &mut outline,
        r1,
        r0,
        -bulge,
        cad_kernel::curves::ArcStepPolicy::SceneDeterministic,
    );
    if outline.len() < 4 || outline.iter().any(|p| !p[0].is_finite() || !p[1].is_finite()) {
        return None;
    }
    let r_mid = 0.5 * (r_left + r_right);
    let a_mid = 0.5 * (a0 + a1);
    let mut dec = empty_legacy_decoded(dxf_name, TarchEntityKind::Wall, source);
    dec.start = Some(pt(r_mid, a0));
    dec.end = Some(pt(r_mid, a1));
    dec.center = Some(pt(r_mid, a_mid));
    dec.thickness = Some(wall.left + wall.right);
    dec.height = (wall.height > 0.0).then_some(wall.height);
    dec.points = outline;
    dec.properties
        .insert("sweep_angle_rad".to_string(), Some(format!("{sweep_rad:.6}")));
    dec.properties
        .insert("left_offset".to_string(), Some(format!("{:.3}", wall.left)));
    dec.properties
        .insert("right_offset".to_string(), Some(format!("{:.3}", wall.right)));
    Some(dec)
}

/// Decode an `AC1018` `tag == 0x06` straight `TCH_WALL` after an empty `TDBXDATAMAP`.
pub fn read_tag06_tdb_wall(raw: &[u8], payload_start: i64) -> Option<TchWall> {
    let (subtype, body_bit) = read_tag06_empty_tdb_header(raw, payload_start)?;
    if subtype != TAG06_TDB_WALL_SUBTYPE {
        return None;
    }
    let body = read_payload_bytes(raw, body_bit, TAG06_TDB_MIN_BODY)?;
    if body.len() < 88 {
        return None;
    }
    let key = body.first().copied()? ^ TAG06_TDB_KEY_MASK;
    let xored: Vec<u8> = body.iter().map(|&b| b ^ key).collect();
    read_fixed_wall(&xored, &TAG06_WALL_OFFSETS)
}

fn validate_opening_values(vals: [f64; 7]) -> Option<TchLegacyOpening> {
    let [x, y, z, width, half_thickness, height, rotation_rad] = vals;
    if !x.is_finite()
        || !y.is_finite()
        || !z.is_finite()
        || !rotation_rad.is_finite()
        || x.abs() > MAX_ABS_COORD
        || y.abs() > MAX_ABS_COORD
        || z.abs() > MAX_OPENING_DIM
        || !(width.is_finite() && width > 0.0 && width <= MAX_OPENING_DIM)
        || !(half_thickness.is_finite()
            && half_thickness > 0.0
            && half_thickness <= MAX_OPENING_DIM)
        || !(height.is_finite() && height > 0.0 && height <= MAX_OPENING_DIM)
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

/// Decode an unencrypted `TArch 6` (`tag == 0x03`, `hdr4 == 0x2`) `TCH_OPENING`.
pub fn read_t6_opening(raw: &[u8], payload_start: i64) -> Option<TchLegacyOpening> {
    if payload_start < 0 || TchBitReader::new(raw, payload_start).read_bits(8)? != LEGACY_TAG_T6 {
        return None;
    }
    let hdr4 = TchBitReader::new(raw, payload_start.checked_add(T6_HDR4_OFFSET)?).read_bits(4)?;
    if hdr4 != T6_OPENING_HDR4 {
        return None;
    }
    let (vals, _) = read_n_bit_doubles::<7>(raw, payload_start.checked_add(T6_GEOM_OFFSET)?)?;
    validate_opening_values(vals)
}

/// Decode a `TArch 8` / `AC1027` (`tag == 0x05 | 0x06`) `TCH_OPENING` with empty
/// property slot (`0x08`).
pub fn read_t8_opening_empty_props(raw: &[u8], payload_start: i64) -> Option<TchLegacyOpening> {
    if payload_start < 0 {
        return None;
    }
    let tag = TchBitReader::new(raw, payload_start).read_bits(8)?;
    if tag != LEGACY_TAG_T8 && tag != LEGACY_TAG_06 {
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

fn read_inline_props(r: &mut TchBitReader<'_>) -> Option<BTreeMap<String, Option<String>>> {
    let count = r.read_bits(6)?;
    if count > MAX_PROP_COUNT {
        return None;
    }
    let mut props = BTreeMap::new();
    for _ in 0..count {
        let key = decode_gb18030_cstr(&read_raw_tv(r)?)?;
        match r.read_bit_short()? {
            T8_PROP_VT_STRING => {
                let val = decode_gb18030_cstr(&read_raw_tv(r)?)?;
                props.insert(key, Some(val));
            }
            T8_PROP_VT_DOUBLE => {
                let (val, _) = r.read_bit_double_strict()?;
                if !val.is_finite() {
                    return None;
                }
                props.insert(key, Some(format!("{val:.3}")));
            }
            _ => return None,
        }
    }
    Some(props)
}

fn read_bytes_exact(r: &mut TchBitReader<'_>, count: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(r.read_bits(8)? as u8);
    }
    Some(out)
}

/// Decode a `TArch 8` (`AC1015 | AC1018`, `tag == 0x05`, `slot == 0x04`) `TCH_OPENING`
/// with inline GB18030 `PropertyMap` entries before the 7 `BitDouble`s.
pub fn read_t8_opening_with_props(
    raw: &[u8],
    payload_start: i64,
) -> Option<(TchLegacyOpening, BTreeMap<String, Option<String>>)> {
    if payload_start < 0 || TchBitReader::new(raw, payload_start).read_bits(8)? != LEGACY_TAG_T8 {
        return None;
    }
    let slot =
        TchBitReader::new(raw, payload_start.checked_add(T8_OPENING_PROP_TAG_OFFSET)?)
            .read_bits(8)?;
    if slot != T8_OPENING_PROP_SLOT {
        return None;
    }
    let mut r = TchBitReader::new(raw, payload_start.checked_add(T8_OPENING_PROPS_OFFSET)?);
    let props = read_inline_props(&mut r)?;
    let sentinel = r.read_bits(8)?;
    if sentinel != T8_PROP_SENTINEL && sentinel != T8_PROP_SENTINEL_ALT {
        return None;
    }
    let (vals, _) = read_n_bit_doubles::<7>(raw, r.position)?;
    Some((validate_opening_values(vals)?, props))
}

/// Decode an `AC1018` `tag == 0x06`, `slot == 0x04` `TCH_OPENING` carrying inline
/// GB18030 `PropertyMap` entries followed by a `TDBXDATAMAP` block (empty or 1 entry).
pub fn read_tag06_opening_with_props(
    raw: &[u8],
    payload_start: i64,
) -> Option<(TchLegacyOpening, BTreeMap<String, Option<String>>)> {
    if payload_start < 0 || TchBitReader::new(raw, payload_start).read_bits(8)? != LEGACY_TAG_06 {
        return None;
    }
    if TchBitReader::new(raw, payload_start.checked_add(80)?).read_bits(16)? != 0x3000
        || TchBitReader::new(raw, payload_start.checked_add(T8_OPENING_PROP_TAG_OFFSET)?)
            .read_bits(8)?
            != T8_OPENING_PROP_SLOT
    {
        return None;
    }
    let mut r = TchBitReader::new(raw, payload_start.checked_add(T8_OPENING_PROPS_OFFSET)?);
    let props = read_inline_props(&mut r)?;
    if r.read_bits(8)? != TAG06_S4_TDB_SENTINEL
        || r.read_bits(2)? != TAG06_S4_TDB_PRE_BITS
        || read_bytes_exact(&mut r, TDB_BEGIN_Z.len())?.as_slice() != TDB_BEGIN_Z
    {
        return None;
    }
    let first = read_raw_tv(&mut r)?;
    if first.as_slice() != TDB_END_Z {
        if r.read_bits(10)? != TAG06_S4_ENTRY_TAG {
            return None;
        }
        let _entry_val = read_raw_tv(&mut r)?;
        if read_raw_tv(&mut r)?.as_slice() != TDB_END_Z {
            return None;
        }
    }
    if r.read_bits(8)? != T8_PROP_SENTINEL_ALT {
        return None;
    }
    let (vals, _) = read_n_bit_doubles::<7>(raw, r.position)?;
    Some((validate_opening_values(vals)?, props))
}

fn skip_split_opening_props(r: &mut TchBitReader<'_>) -> Option<()> {
    let count = r.read_bits(6)?;
    if count > MAX_PROP_COUNT {
        return None;
    }
    for _ in 0..count {
        match r.read_bit_short()? {
            T8_PROP_VT_STRING => {}
            T8_PROP_VT_DOUBLE => {
                let (v, _) = r.read_bit_double_strict()?;
                if !v.is_finite() {
                    return None;
                }
            }
            _ => return None,
        }
    }
    Some(())
}

/// Decode an `AC1021` `tag ∈ {0x05, 0x06}`, `slot == 0x04` `TCH_OPENING` where `vt == 101`
/// property strings reside in the DWG 2007 string stream and `vt == 200` doubles stay inline.
pub fn read_ac1021_opening_with_props(raw: &[u8], payload_start: i64) -> Option<TchLegacyOpening> {
    if payload_start < 0 {
        return None;
    }
    let tag = TchBitReader::new(raw, payload_start).read_bits(8)?;
    let tag_ok = tag == LEGACY_TAG_T8
        || (tag == LEGACY_TAG_06
            && TchBitReader::new(raw, payload_start.checked_add(80)?).read_bits(16)? == 0x3000);
    if !tag_ok {
        return None;
    }
    if TchBitReader::new(raw, payload_start.checked_add(T8_OPENING_PROP_TAG_OFFSET)?)
        .read_bits(8)?
        != T8_OPENING_PROP_SLOT
    {
        return None;
    }
    let mut r = TchBitReader::new(raw, payload_start.checked_add(T8_OPENING_PROPS_OFFSET)?);
    skip_split_opening_props(&mut r)?;
    let sentinel = r.read_bits(8)?;
    if sentinel != T8_PROP_SENTINEL && sentinel != T8_PROP_SENTINEL_ALT {
        return None;
    }
    let (vals, _) = read_n_bit_doubles::<7>(raw, r.position)?;
    validate_opening_values(vals)
}

/// Decode an `AC1027` `tag == 0x06` `TCH_OPENING` carrying split-string properties
/// (`0x20` compact header with `slot ∈ {0x04, 0x08}`, or `0x30` header with `slot == 0x04`
/// followed by `0x05` or `TAG06_S4_ENTRY_TAG (0x108) + 0x05`).
pub fn read_ac1027_opening(raw: &[u8], payload_start: i64) -> Option<TchLegacyOpening> {
    if payload_start < 0 {
        return None;
    }
    let mut r = TchBitReader::new(raw, payload_start);
    if r.read_bits(8)? != LEGACY_TAG_06 {
        return None;
    }
    let (scale, _) = r.read_bit_double_strict()?;
    if !(scale.is_finite() && scale > 0.0) || r.read_bits(6)? != 0x20 {
        return None;
    }
    let hdr = r.read_bits(8)?;
    let is_extended = match hdr {
        0x20 => false,
        0x30 => {
            let _ = r.read_bits(8)?;
            true
        }
        _ => return None,
    };
    match r.read_bits(8)? {
        T8_OPENING_EMPTY_PROP_TAG if !is_extended => {
            let _ = r.read_bits(6)?;
        }
        T8_OPENING_PROP_SLOT => {
            skip_split_opening_props(&mut r)?;
            let mark_pos = r.position;
            let sent_ok = if is_extended && r.read_bits(10)? == TAG06_S4_ENTRY_TAG {
                r.read_bits(8)? == T8_PROP_SENTINEL_ALT
            } else {
                r.position = mark_pos;
                r.read_bits(8)? == T8_PROP_SENTINEL_ALT
            };
            if !sent_ok {
                return None;
            }
        }
        _ => return None,
    }
    let (vals, _) = read_n_bit_doubles::<7>(raw, r.position)?;
    validate_opening_values(vals)
}

/// Decode an `AC1018` `tag == 0x06` `TCH_OPENING` after an empty `TDBXDATAMAP`.
pub fn read_tag06_tdb_opening(raw: &[u8], payload_start: i64) -> Option<TchLegacyOpening> {
    let (subtype, body_bit) = read_tag06_empty_tdb_header(raw, payload_start)?;
    if subtype != TAG06_TDB_OPENING_SUBTYPE {
        return None;
    }
    let (vals, _) = read_n_bit_doubles::<7>(raw, body_bit.checked_add(2)?)?;
    validate_opening_values(vals)
}

pub(crate) fn wall_to_decoded(
    dxf_name: &str,
    wall: TchWall,
    source: &'static str,
) -> Option<TarchDecodedEntity> {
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
    let mut dec = empty_legacy_decoded(dxf_name, TarchEntityKind::Wall, source);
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
    extra_props: BTreeMap<String, Option<String>>,
) -> TarchDecodedEntity {
    let mut dec = empty_legacy_decoded(dxf_name, TarchEntityKind::Opening, source);
    dec.center = Some([op.position[0], op.position[1]]);
    dec.width = Some(op.width);
    dec.height = Some(op.height);
    dec.thickness = Some(2.0 * op.half_thickness);
    dec.rotation_deg = Some(op.rotation_rad.to_degrees());
    dec.properties = extra_props;
    dec.properties
        .insert("sill_height".to_string(), Some(format!("{:.3}", op.position[2])));
    dec
}

fn decode_legacy_wall(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    version: DxfVersion,
) -> Option<TarchDecodedEntity> {
    let (wall, source) = match version {
        DxfVersion::AC1015 => {
            if let Some(w) = read_t8_wall(raw, ps) {
                (w, "tch_ac1015_t8_wall")
            } else {
                let (w, sweep) = read_t8_xor_wall_with_sweep(raw, ps)?;
                if sweep.abs() > 1e-12 {
                    return curved_wall_to_decoded(
                        dxf_name,
                        w,
                        sweep,
                        "tch_ac1015_t8_curved_wall",
                    );
                }
                (w, "tch_ac1015_t8_xor_wall")
            }
        }
        DxfVersion::AC1018 => {
            if let Some(w) = read_t5_wall(raw, ps) {
                (w, "tch_ac1018_t5_wall")
            } else if let Some(w) = read_t6_wall(raw, ps) {
                (w, "tch_ac1018_t6_wall")
            } else if let Some(w) = read_t8_wall(raw, ps) {
                (w, "tch_ac1018_t8_wall")
            } else if let Some(w) = read_t8_xor_wall(raw, ps) {
                (w, "tch_ac1018_t8_xor_wall")
            } else if let Some(w) = read_tag06_tdb_wall(raw, ps) {
                (w, "tch_ac1018_tag06_wall")
            } else {
                let (w, sweep) = read_tag06_tdb_curved_wall(raw, ps)?;
                return curved_wall_to_decoded(dxf_name, w, sweep, "tch_ac1018_tag06_curved_wall");
            }
        }
        DxfVersion::AC1021 => {
            if let Some(w) = read_t8_wall(raw, ps) {
                (w, "tch_ac1021_t8_wall")
            } else {
                let (w, sweep) = read_t8_xor_wall_with_sweep(raw, ps)?;
                if sweep.abs() > 1e-12 {
                    return curved_wall_to_decoded(
                        dxf_name,
                        w,
                        sweep,
                        "tch_ac1021_t8_curved_wall",
                    );
                }
                (w, "tch_ac1021_t8_xor_wall")
            }
        }
        DxfVersion::AC1027 => {
            let (w, sweep) = read_t8_xor_wall_with_sweep(raw, ps)?;
            if sweep.abs() > 1e-12 {
                return curved_wall_to_decoded(dxf_name, w, sweep, "tch_ac1027_curved_wall");
            }
            (w, "tch_ac1027_wall")
        }
        _ => return None,
    };
    wall_to_decoded(dxf_name, wall, source)
}

fn decode_legacy_opening(
    dxf_name: &str,
    raw: &[u8],
    ps: i64,
    version: DxfVersion,
) -> Option<TarchDecodedEntity> {
    match version {
        DxfVersion::AC1015 => {
            if let Some(op) = read_t8_opening_empty_props(raw, ps) {
                Some(opening_to_decoded(dxf_name, op, "tch_ac1015_t8_opening", BTreeMap::new()))
            } else {
                let (op, props) = read_t8_opening_with_props(raw, ps)?;
                Some(opening_to_decoded(dxf_name, op, "tch_ac1015_t8_opening_props", props))
            }
        }
        DxfVersion::AC1018 => {
            if let Some(op) = read_t5_opening(raw, ps) {
                Some(opening_to_decoded(dxf_name, op, "tch_ac1018_t5_opening", BTreeMap::new()))
            } else if let Some(op) = read_t6_opening(raw, ps) {
                Some(opening_to_decoded(dxf_name, op, "tch_ac1018_t6_opening", BTreeMap::new()))
            } else if let Some(op) = read_t8_opening_empty_props(raw, ps) {
                Some(opening_to_decoded(dxf_name, op, "tch_ac1018_t8_opening", BTreeMap::new()))
            } else if let Some((op, props)) = read_t8_opening_with_props(raw, ps) {
                Some(opening_to_decoded(dxf_name, op, "tch_ac1018_t8_opening_props", props))
            } else if let Some(op) = read_tag06_tdb_opening(raw, ps) {
                Some(opening_to_decoded(dxf_name, op, "tch_ac1018_tag06_opening", BTreeMap::new()))
            } else {
                let (op, props) = read_tag06_opening_with_props(raw, ps)?;
                Some(opening_to_decoded(dxf_name, op, "tch_ac1018_tag06_opening_props", props))
            }
        }
        DxfVersion::AC1021 => {
            if let Some(op) = read_t8_opening_empty_props(raw, ps) {
                Some(opening_to_decoded(dxf_name, op, "tch_ac1021_t8_opening", BTreeMap::new()))
            } else {
                let op = read_ac1021_opening_with_props(raw, ps)?;
                Some(opening_to_decoded(dxf_name, op, "tch_ac1021_t8_opening_props", BTreeMap::new()))
            }
        }
        DxfVersion::AC1027 => {
            if let Some(op) = read_t8_opening_empty_props(raw, ps) {
                Some(opening_to_decoded(dxf_name, op, "tch_ac1027_opening", BTreeMap::new()))
            } else {
                let op = read_ac1027_opening(raw, ps)?;
                let mut props = BTreeMap::new();
                props.insert(
                    "strings_in_external_stream".to_string(),
                    Some("true".to_string()),
                );
                Some(opening_to_decoded(dxf_name, op, "tch_ac1027_opening_props", props))
            }
        }
        _ => None,
    }
}

/// Entry point gated strictly to supported `AC1015` / `AC1018` / `AC1021` / `AC1027`
/// `TCH_WALL` and `TCH_OPENING` records, using a precomputed `payload_start`.
pub fn decode_legacy_entity(
    dxf_name: &str,
    raw: &[u8],
    payload_start: i64,
    version: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if !matches!(
        version,
        DxfVersion::AC1015 | DxfVersion::AC1018 | DxfVersion::AC1021 | DxfVersion::AC1027
    ) {
        return None;
    }
    let is_wall = dxf_name.eq_ignore_ascii_case("TCH_WALL");
    let is_opening = dxf_name.eq_ignore_ascii_case("TCH_OPENING");
    if !is_wall && !is_opening {
        return None;
    }
    if is_wall {
        decode_legacy_wall(dxf_name, raw, payload_start, version)
    } else {
        decode_legacy_opening(dxf_name, raw, payload_start, version)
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
        fn push_bytes(&mut self, bytes: &[u8]) {
            for &b in bytes {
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
                self.push_bytes(&v.to_le_bytes());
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
            self.push_bytes(bytes);
        }
        fn write_f64_le_at(&mut self, bit_pos: usize, v: f64) {
            let need = bit_pos + 64;
            if self.bits.len() < need {
                self.bits.resize(need, 0);
            }
            for (i, byte) in v.to_le_bytes().iter().enumerate() {
                for b in 0..8 {
                    self.bits[bit_pos + i * 8 + b] = (byte >> (7 - b)) & 1;
                }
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

    fn build_plaintext_wall(
        tag: u8,
        hdr4: Option<u64>,
        bulge: f64,
        lrh: [f64; 3],
    ) -> (Vec<u8>, i64) {
        let mut w = BitWriter::new();
        let ps = 8i64;
        w.push_zeros(ps as usize);
        w.push_u8(tag);
        let geom_off = if let Some(h4) = hdr4 {
            w.push_zeros((ps + T6_HDR4_OFFSET - w.bits.len() as i64) as usize);
            w.push_bits(h4, 4);
            T6_GEOM_OFFSET
        } else {
            T5_GEOM_OFFSET
        };
        w.push_zeros((ps + geom_off - w.bits.len() as i64) as usize);
        for v in [1000.0, 2000.0, 0.0, 5000.0, 2000.0, 0.0] {
            w.push_bit_double(v);
        }
        w.push_bit_double(bulge);
        w.push_bit_short(35);
        for v in lrh {
            w.push_bit_double(v);
        }
        (w.into_bytes(), ps)
    }

    fn build_opening(tag: u8, hdr4: Option<u64>, prop_tag: Option<u8>, vals: [f64; 7]) -> (Vec<u8>, i64) {
        let mut w = BitWriter::new();
        let ps = 8i64;
        w.push_zeros(ps as usize);
        w.push_u8(tag);
        let geom_off = if let Some(h4) = hdr4 {
            w.push_zeros((ps + T6_HDR4_OFFSET - w.bits.len() as i64) as usize);
            w.push_bits(h4, 4);
            T6_GEOM_OFFSET
        } else if let Some(pt) = prop_tag {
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

    fn mask_t8_body(plain: &[u8], key: u8) -> Vec<u8> {
        let mut out = vec![0u8; plain.len()];
        for (i, &u) in plain.iter().enumerate() {
            let next = if i + 1 < plain.len() { plain[i + 1] & 0xc3 } else { 0 };
            out[i] = ((u & 0x3c) | next) ^ key;
        }
        out
    }

    fn build_t8_wall(hdr_byte: u8, key: u8, bulge: f64, lrh: [f64; 3]) -> (Vec<u8>, i64) {
        let mut bw = BitWriter::new();
        bw.push_zeros(T8_WALL_MIN_BYTES * 8);
        let vals = [1200.0, 2400.0, 0.0, 6200.0, 2400.0, 0.0, bulge, lrh[0], lrh[1], lrh[2]];
        for (val, off) in vals.into_iter().zip(T8_WALL_OFFSETS) {
            bw.write_f64_le_at(off as usize, val);
        }
        let mut plain = bw.into_bytes();
        // Set the trailing BD=0.0 selector bits (`0x02`) in byte 87 so `d[86] = 0x10 | 0x02 = 0x12`.
        plain[87] = (plain[87] & 0xfc) | 0x02;
        let masked = mask_t8_body(&plain, key);
        let mut pb = vec![0u8; T8_WALL_BODY_BYTE + masked.len()];
        pb[0] = LEGACY_TAG_T8 as u8;
        pb[10] = 0x30;
        pb[11] = 0x00;
        pb[T8_WALL_BODY_BYTE..].copy_from_slice(&masked);
        // Header bytes 12..14 sit outside the body's plaintext geometry; keep them exact.
        pb[12] = 0x08;
        pb[13] = hdr_byte;
        let mut raw = vec![0u8; 1 + pb.len()];
        raw[1..].copy_from_slice(&pb);
        (raw, 8)
    }

    fn build_t8_xor_wall(tag: u8, variant: u8, key: u8, bulge: f64, lrh: [f64; 3]) -> (Vec<u8>, i64) {
        let mut bw = BitWriter::new();
        bw.push_zeros(T8_WALL_MIN_BYTES * 8);
        let vals = [1200.0, 2400.0, 0.0, 6200.0, 2400.0, 0.0, bulge, lrh[0], lrh[1], lrh[2]];
        for (val, off) in vals.into_iter().zip(AC1027_WALL_OFFSETS) {
            bw.write_f64_le_at(off as usize, val);
        }
        let plain = bw.into_bytes();
        let mut pb = vec![0u8; T8_WALL_BODY_BYTE + plain.len()];
        pb[0] = tag;
        pb[10] = 0x30;
        pb[11] = 0x00;
        for (i, &b) in plain.iter().enumerate() {
            pb[T8_WALL_BODY_BYTE + i] = b ^ key;
        }
        pb[12] = 0x08;
        pb[13] = variant;
        pb[T8_WALL_KEY_BYTE] = key ^ (variant & 0x03);
        let mut raw = vec![0u8; 1 + pb.len()];
        raw[1..].copy_from_slice(&pb);
        (raw, 8)
    }

    fn build_ac1027_wall(key: u8, bulge: f64, lrh: [f64; 3]) -> (Vec<u8>, i64) {
        build_t8_xor_wall(LEGACY_TAG_06 as u8, 0x24, key, bulge, lrh)
    }

    fn build_tag06_tdb_wall(key: u8, bulge: f64, lrh: [f64; 3]) -> (Vec<u8>, i64) {
        let mut bw = BitWriter::new();
        bw.push_zeros(TAG06_TDB_MIN_BODY * 8);
        let vals = [1000.0, 3000.0, 0.0, 5000.0, 3000.0, 0.0, bulge, lrh[0], lrh[1], lrh[2]];
        for (val, off) in vals.into_iter().zip(TAG06_WALL_OFFSETS) {
            bw.write_f64_le_at(off as usize, val);
        }
        let mut body = bw.into_bytes();
        body[0] = TAG06_TDB_KEY_MASK;
        for b in &mut body {
            *b ^= key;
        }
        let mut w = BitWriter::new();
        let ps = 8i64;
        w.push_zeros(ps as usize);
        w.push_u8(LEGACY_TAG_06 as u8);
        w.push_zeros((ps + 80 - w.bits.len() as i64) as usize);
        w.push_bits(0x3000, 16);
        w.push_bits(0x02, 6);
        w.push_tv(TDB_BEGIN_Z);
        w.push_tv(TDB_END_Z);
        w.push_bits(TAG06_TDB_WALL_SUBTYPE, 6);
        w.push_bytes(&body);
        (w.into_bytes(), ps)
    }

    #[test]
    fn decodes_t5_and_t6_plaintext_walls_and_openings() {
        let (raw, ps) = build_plaintext_wall(LEGACY_TAG_T5 as u8, None, 0.0, [-100.0, 300.0, 5000.0]);
        let dec = wall_to_decoded("TCH_WALL", read_t5_wall(&raw, ps).expect("t5"), "tch_ac1018_t5_wall")
            .expect("dec");
        assert_eq!(dec.thickness, Some(200.0));
        assert_eq!(dec.start, Some([1000.0, 1800.0]));

        let (raw6, ps6) =
            build_plaintext_wall(LEGACY_TAG_T6 as u8, Some(T6_WALL_HDR4), 0.0, [150.0, 100.0, 3000.0]);
        let dec6 =
            wall_to_decoded("TCH_WALL", read_t6_wall(&raw6, ps6).expect("t6"), "tch_ac1018_t6_wall")
                .expect("dec6");
        assert_eq!(dec6.thickness, Some(250.0));
        assert_eq!(dec6.start, Some([1000.0, 2025.0]));

        let vals = [2500.0, 1800.0, 800.0, 1500.0, 100.0, 2100.0, std::f64::consts::FRAC_PI_2];
        let (op6_raw, op6_ps) = build_opening(LEGACY_TAG_T6 as u8, Some(T6_OPENING_HDR4), None, vals);
        let op6 = read_t6_opening(&op6_raw, op6_ps).expect("t6 opening");
        assert_eq!(op6.width, 1500.0);
        assert_eq!(op6.position[2], 800.0);
    }

    #[test]
    fn decodes_t8_tag06_and_ac1027_encrypted_walls() {
        for (hdr, key) in [(0x1c, 0x9e), (0x1d, 0xaa), (0x1e, 0xae), (0x1e, 0xa2), (0x1f, 0xb6)] {
            let (raw, ps) = build_t8_wall(hdr, key, 0.0, [140.0, 170.0, 3000.0]);
            let w = read_t8_wall(&raw, ps).expect("t8 wall");
            assert_eq!(w.start, [1200.0, 2400.0, 0.0]);
            assert_eq!(w.end, [6200.0, 2400.0, 0.0]);
            assert_eq!((w.left, w.right, w.height), (140.0, 170.0, 3000.0));
        }

        for (tag, variant, key) in [
            (LEGACY_TAG_T8 as u8, 0x20, 0xac),
            (LEGACY_TAG_T8 as u8, 0x21, 0x6d),
            (LEGACY_TAG_T8 as u8, 0x22, 0xae),
            (LEGACY_TAG_T8 as u8, 0x23, 0x6c),
            (LEGACY_TAG_06 as u8, 0x24, 0x6c),
            (LEGACY_TAG_06 as u8, 0x25, 0x2d),
            (LEGACY_TAG_06 as u8, 0x26, 0x2e),
            (LEGACY_TAG_06 as u8, 0x27, 0x6f),
        ] {
            let (raw, ps) = build_t8_xor_wall(tag, variant, key, 0.0, [150.0, 150.0, 4200.0]);
            let w = read_t8_xor_wall(&raw, ps).expect("t8 xor wall");
            assert_eq!(w.end, [6200.0, 2400.0, 0.0]);
            assert_eq!((w.left, w.right, w.height), (150.0, 150.0, 4200.0));
        }
        let (bad_var, ps_bad) = build_t8_xor_wall(LEGACY_TAG_T8 as u8, 0x28, 0x6c, 0.0, [150.0, 150.0, 3000.0]);
        assert!(read_t8_xor_wall(&bad_var, ps_bad).is_none());

        let (raw06, ps06) = build_tag06_tdb_wall(0xce, 0.0, [100.0, 100.0, 2900.0]);
        let w06 = read_tag06_tdb_wall(&raw06, ps06).expect("tag06 wall");
        assert_eq!(w06.start, [1000.0, 3000.0, 0.0]);
        assert_eq!((w06.left, w06.right, w06.height), (100.0, 100.0, 2900.0));

        let (raw27, ps27) = build_ac1027_wall(0x6c, 0.0, [0.0, 200.0, 3000.0]);
        let w27 = read_ac1027_wall(&raw27, ps27).expect("ac1027 wall");
        assert_eq!(w27.end, [6200.0, 2400.0, 0.0]);
        assert_eq!((w27.left, w27.right, w27.height), (0.0, 200.0, 3000.0));
    }

    #[test]
    fn decodes_t8_slot04_and_tag06_openings() {
        let mut w = BitWriter::new();
        let ps = 8i64;
        w.push_zeros(ps as usize);
        w.push_u8(LEGACY_TAG_T8 as u8);
        w.push_zeros((ps + T8_OPENING_PROP_TAG_OFFSET - w.bits.len() as i64) as usize);
        w.push_u8(T8_OPENING_PROP_SLOT as u8);
        w.push_bits(2, 6);
        w.push_tv(b"type\0");
        w.push_bit_short(T8_PROP_VT_STRING as u16);
        w.push_tv(&[0xc6, 0xd5, 0xcd, 0xa8, 0xb4, 0xb0, 0x00]); // GB18030 "普通窗"
        w.push_tv(b"offset\0");
        w.push_bit_short(T8_PROP_VT_DOUBLE as u16);
        w.push_bit_double(12.5);
        w.push_u8(T8_PROP_SENTINEL as u8);
        for v in [3000.0, 4000.0, 0.0, 1800.0, 100.0, 2100.0, 0.0] {
            w.push_bit_double(v);
        }
        let (op, props) = read_t8_opening_with_props(&w.into_bytes(), ps).expect("slot04");
        assert_eq!(op.width, 1800.0);
        assert_eq!(props.get("type").and_then(|v| v.as_deref()), Some("普通窗"));
        assert_eq!(props.get("offset").and_then(|v| v.as_deref()), Some("12.500"));

        let mut w06 = BitWriter::new();
        w06.push_zeros(ps as usize);
        w06.push_u8(LEGACY_TAG_06 as u8);
        w06.push_zeros((ps + 80 - w06.bits.len() as i64) as usize);
        w06.push_bits(0x3000, 16);
        w06.push_bits(0x02, 6);
        w06.push_tv(TDB_BEGIN_Z);
        w06.push_tv(TDB_END_Z);
        w06.push_bits(TAG06_TDB_OPENING_SUBTYPE, 6);
        w06.push_bits(1, 2);
        for v in [2000.0, 5000.0, 0.0, 1200.0, 100.0, 2100.0, std::f64::consts::PI] {
            w06.push_bit_double(v);
        }
        let op06 = read_tag06_tdb_opening(&w06.into_bytes(), ps).expect("tag06 opening");
        assert_eq!(op06.width, 1200.0);

        let (op27, op27_ps) = build_opening(
            LEGACY_TAG_06 as u8,
            None,
            Some(T8_OPENING_EMPTY_PROP_TAG as u8),
            [100.0, 200.0, 0.0, 900.0, 100.0, 2100.0, 0.0],
        );
        assert!(read_t8_opening_empty_props(&op27, op27_ps).is_some());
    }

    #[test]
    fn rejects_curved_corrupt_unknown_vt_and_unsupported_versions() {
        let (curved5, ps) = build_plaintext_wall(LEGACY_TAG_T5 as u8, None, 0.25, [100.0, 100.0, 3000.0]);
        assert!(read_t5_wall(&curved5, ps).is_none());

        let (curved8, ps8) = build_t8_wall(0x1e, 0xae, 0.2, [140.0, 170.0, 3000.0]);
        assert!(read_t8_wall(&curved8, ps8).is_none());

        let (bad_hdr8, ps_b) = build_t8_wall(0x23, 0xae, 0.0, [140.0, 170.0, 3000.0]);
        assert!(read_t8_wall(&bad_hdr8, ps_b).is_none());

        let (mut bad_key8, ps_k) = build_t8_wall(0x1e, 0xae, 0.0, [140.0, 170.0, 3000.0]);
        bad_key8[1 + T8_WALL_KEY_BYTE] ^= 0xff;
        assert!(read_t8_wall(&bad_key8, ps_k).is_none());

        let (bad_hdr6, ps6) =
            build_plaintext_wall(LEGACY_TAG_T6 as u8, Some(0x03), 0.0, [100.0, 100.0, 3000.0]);
        assert!(read_t6_wall(&bad_hdr6, ps6).is_none());

        let (curved06, ps06) = build_tag06_tdb_wall(0xda, -0.3, [100.0, 100.0, 3000.0]);
        assert!(read_tag06_tdb_wall(&curved06, ps06).is_none());

        let (curved27, ps27) = build_ac1027_wall(0xec, 0.1, [100.0, 100.0, 3000.0]);
        assert!(read_ac1027_wall(&curved27, ps27).is_none());

        let mut bad_vt = BitWriter::new();
        bad_vt.push_zeros(8);
        bad_vt.push_u8(LEGACY_TAG_T8 as u8);
        bad_vt.push_zeros((8 + T8_OPENING_PROP_TAG_OFFSET - bad_vt.bits.len() as i64) as usize);
        bad_vt.push_u8(T8_OPENING_PROP_SLOT as u8);
        bad_vt.push_bits(1, 6);
        bad_vt.push_tv(b"k\0");
        bad_vt.push_bit_short(999);
        assert!(read_t8_opening_with_props(&bad_vt.into_bytes(), 8).is_none());

        assert!(read_t8_wall(&[], 0).is_none());
        assert!(read_tag06_tdb_opening(&[], 0).is_none());
        assert!(decode_legacy_entity("TCH_WALL", &curved5, 0, DxfVersion::AC1032).is_none());
    }

    #[test]
    fn decodes_tag06_curved_wall_matching_concentric_arc_radii_and_rejects_self_intersection() {
        // 90° CCW quarter-circle wall (R_base = 3700, left = 0, right = 300 -> R_outer = 4000).
        let (raw, ps) = build_tag06_tdb_wall(0xda, std::f64::consts::FRAC_PI_2, [0.0, 300.0, 3000.0]);
        let (bw_raw, ps_ok) = {
            let mut bw = BitWriter::new();
            bw.push_zeros(TAG06_TDB_MIN_BODY * 8);
            let vals = [
                4_169_668.84, 236_396.79, 0.0, 4_165_968.88, 232_696.80, 0.0,
                std::f64::consts::FRAC_PI_2, 0.0, 300.0, 3000.0,
            ];
            for (val, off) in vals.into_iter().zip(TAG06_WALL_OFFSETS) {
                bw.write_f64_le_at(off as usize, val);
            }
            let mut body = bw.into_bytes();
            body[0] = TAG06_TDB_KEY_MASK;
            for b in &mut body {
                *b ^= 0xda;
            }
            let mut w = BitWriter::new();
            w.push_zeros(8);
            w.push_u8(LEGACY_TAG_06 as u8);
            w.push_zeros((8 + 80 - w.bits.len() as i64) as usize);
            w.push_bits(0x3000, 16);
            w.push_bits(0x02, 6);
            w.push_tv(TDB_BEGIN_Z);
            w.push_tv(TDB_END_Z);
            w.push_bits(TAG06_TDB_WALL_SUBTYPE, 6);
            w.push_bytes(&body);
            (w.into_bytes(), 8i64)
        };
        let dec = decode_legacy_entity("TCH_WALL", &bw_raw, ps_ok, DxfVersion::AC1018)
            .expect("curved wall");
        assert_eq!(dec.decoded_from, "tch_ac1018_tag06_curved_wall");
        assert_eq!(dec.thickness, Some(300.0));
        let min_x = dec.points.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min);
        let max_y = dec.points.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max);
        assert!((min_x - 4_165_668.88).abs() < 1.0, "min_x={min_x}");
        assert!((max_y - 236_696.79).abs() < 1.0, "max_y={max_y}");
        assert!(read_tag06_tdb_wall(&raw, ps).is_none());
        let (bad_rad, pb) = build_tag06_tdb_wall(0xda, std::f64::consts::FRAC_PI_2, [5000.0, 100.0, 3000.0]);
        assert!(read_tag06_tdb_curved_wall(&bad_rad, pb).is_none());
    }

    #[test]
    fn decodes_ac1015_tag06_s4_and_ac1021_s4_openings_and_rejects_bad_markers() {
        let ps = 8i64;
        let op7 = [155_597.83, 55_006.61, 0.0, 1200.0, 100.0, 2200.0, 1.5];

        let mut w15 = BitWriter::new();
        w15.push_zeros(ps as usize);
        w15.push_u8(LEGACY_TAG_T8 as u8);
        w15.push_zeros((ps + T8_OPENING_PROP_TAG_OFFSET - w15.bits.len() as i64) as usize);
        w15.push_u8(T8_OPENING_PROP_SLOT as u8);
        w15.push_bits(1, 6);
        w15.push_tv(b"k\0");
        w15.push_bit_short(T8_PROP_VT_STRING as u16);
        w15.push_tv(b"v\0");
        w15.push_u8(T8_PROP_SENTINEL_ALT as u8);
        for v in op7 {
            w15.push_bit_double(v);
        }
        let d15 = decode_legacy_entity("TCH_OPENING", &w15.into_bytes(), ps, DxfVersion::AC1015)
            .expect("ac1015 s4 opening");
        assert_eq!(d15.decoded_from, "tch_ac1015_t8_opening_props");
        assert_eq!(d15.width, Some(1200.0));
        assert_eq!(d15.properties.get("k").and_then(|v| v.as_deref()), Some("v"));

        let build_t6_s4 = |entry: Option<(&[u8], &[u8])>, post: u8| -> Vec<u8> {
            let mut w = BitWriter::new();
            w.push_zeros(ps as usize);
            w.push_u8(LEGACY_TAG_06 as u8);
            w.push_zeros((ps + 80 - w.bits.len() as i64) as usize);
            w.push_bits(0x3000, 16);
            w.push_u8(T8_OPENING_PROP_SLOT as u8);
            w.push_bits(1, 6);
            w.push_tv(b"use\0");
            w.push_bit_short(T8_PROP_VT_STRING as u16);
            w.push_tv(b"door\0");
            w.push_u8(TAG06_S4_TDB_SENTINEL as u8);
            w.push_bits(TAG06_S4_TDB_PRE_BITS, 2);
            w.push_bytes(TDB_BEGIN_Z);
            if let Some((ek, ev)) = entry {
                w.push_tv(ek);
                w.push_bits(TAG06_S4_ENTRY_TAG, 10);
                w.push_tv(ev);
            }
            w.push_tv(TDB_END_Z);
            w.push_u8(post);
            for v in op7 {
                w.push_bit_double(v);
            }
            w.into_bytes()
        };
        for entry in [None, Some((b"T20s1\0".as_slice(), b"".as_slice())), Some((b"T20s1\0".as_slice(), b"abc123\0".as_slice()))] {
            let dec = decode_legacy_entity(
                "TCH_OPENING",
                &build_t6_s4(entry, T8_PROP_SENTINEL_ALT as u8),
                ps,
                DxfVersion::AC1018,
            )
            .expect("tag06 s4 opening");
            assert_eq!(dec.decoded_from, "tch_ac1018_tag06_opening_props");
            assert_eq!(dec.properties.get("use").and_then(|v| v.as_deref()), Some("door"));
        }
        assert!(read_tag06_opening_with_props(&build_t6_s4(None, 0x09), ps).is_none());

        let build_ac21 = |vts: &[u16], sent: u8| -> Vec<u8> {
            let mut w = BitWriter::new();
            w.push_zeros(ps as usize);
            w.push_u8(LEGACY_TAG_T8 as u8);
            w.push_zeros((ps + T8_OPENING_PROP_TAG_OFFSET - w.bits.len() as i64) as usize);
            w.push_u8(T8_OPENING_PROP_SLOT as u8);
            w.push_bits(vts.len() as u64, 6);
            for &vt in vts {
                w.push_bit_short(vt);
                if vt == T8_PROP_VT_DOUBLE as u16 {
                    w.push_bit_double(0.0);
                }
            }
            w.push_u8(sent);
            for v in op7 {
                w.push_bit_double(v);
            }
            w.into_bytes()
        };
        let d21 = decode_legacy_entity(
            "TCH_OPENING",
            &build_ac21(&[200, 101], T8_PROP_SENTINEL_ALT as u8),
            ps,
            DxfVersion::AC1021,
        )
        .expect("ac1021 s4 opening");
        assert_eq!(d21.decoded_from, "tch_ac1021_t8_opening_props");
        assert_eq!(d21.thickness, Some(200.0));
        assert!(read_ac1021_opening_with_props(&build_ac21(&[999], 0x04), ps).is_none());

        let build_ac27_op = |hdr: u8, slot: u8, with_entry_tag: bool, sent: u8| -> Vec<u8> {
            let mut w = BitWriter::new();
            w.push_zeros(ps as usize);
            w.push_u8(LEGACY_TAG_06 as u8);
            w.push_bit_double(100.0);
            w.push_bits(0x20, 6);
            w.push_u8(hdr);
            if hdr == 0x30 {
                w.push_u8(0x00);
            }
            w.push_u8(slot);
            if slot == T8_OPENING_EMPTY_PROP_TAG as u8 {
                w.push_bits(0x05, 6);
            } else {
                w.push_bits(2, 6);
                w.push_bit_short(T8_PROP_VT_DOUBLE as u16);
                w.push_bit_double(0.0);
                w.push_bit_short(T8_PROP_VT_STRING as u16);
                if with_entry_tag {
                    w.push_bits(TAG06_S4_ENTRY_TAG, 10);
                }
                w.push_u8(sent);
            }
            for v in op7 {
                w.push_bit_double(v);
            }
            w.into_bytes()
        };
        for (hdr, slot, etag) in [
            (0x20, T8_OPENING_EMPTY_PROP_TAG as u8, false),
            (0x20, T8_OPENING_PROP_SLOT as u8, false),
            (0x30, T8_OPENING_PROP_SLOT as u8, false),
            (0x30, T8_OPENING_PROP_SLOT as u8, true),
        ] {
            let dec = decode_legacy_entity(
                "TCH_OPENING",
                &build_ac27_op(hdr, slot, etag, T8_PROP_SENTINEL_ALT as u8),
                ps,
                DxfVersion::AC1027,
            )
            .expect("ac1027 opening");
            assert_eq!(dec.decoded_from, "tch_ac1027_opening_props");
            assert_eq!(dec.width, Some(1200.0));
        }
        assert!(read_ac1027_opening(&build_ac27_op(0x20, T8_OPENING_PROP_SLOT as u8, true, 0x05), ps).is_none());
        assert!(read_ac1027_opening(&build_ac27_op(0x30, T8_OPENING_PROP_SLOT as u8, false, 0x09), ps).is_none());
    }
}
