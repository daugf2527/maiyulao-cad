//! Compact aligned binary encoder (`CPCK` v1) for Web UI spatial picking and box selection.

use rustc_hash::FxHashMap;

use super::{is_web_linework_etype, u32_checked, DrawingUnits, WebEntityDto};
use crate::CadError;

const PICK_BINARY_MAGIC: [u8; 4] = *b"CPCK";
const PICK_BINARY_VERSION: u32 = 1;
const PICK_HEADER_BYTES: usize = 56;

struct StringInterner {
    map: FxHashMap<String, u32>,
    ends: Vec<u32>,
    blob: Vec<u8>,
}

impl StringInterner {
    fn new() -> Self {
        Self { map: FxHashMap::default(), ends: Vec::new(), blob: Vec::new() }
    }

    fn intern(&mut self, s: &str) -> Result<u32, CadError> {
        if let Some(&idx) = self.map.get(s) {
            return Ok(idx);
        }
        let idx = u32_checked(self.ends.len(), "pick string count")?;
        self.blob.extend_from_slice(s.as_bytes());
        let end = u32_checked(self.blob.len(), "pick string blob bytes")?;
        self.ends.push(end);
        self.map.insert(s.to_owned(), idx);
        Ok(idx)
    }

    fn intern_i32(&mut self, s: &str) -> Result<i32, CadError> {
        let idx = self.intern(s)?;
        i32::try_from(idx).map_err(|_| CadError::runtime("pick string index exceeds i32"))
    }

    fn intern_opt_i32(&mut self, s: Option<&str>) -> Result<i32, CadError> {
        match s {
            Some(v) => self.intern_i32(v),
            None => Ok(-1),
        }
    }
}

fn compute_rtc_origin(entities: &[WebEntityDto]) -> (f64, f64) {
    let (mut min_x, mut min_y) = (f64::INFINITY, f64::INFINITY);
    let (mut max_x, mut max_y) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    for ent in entities {
        if ent.bbox.iter().all(|v| v.is_finite()) {
            min_x = min_x.min(ent.bbox[0]).min(ent.bbox[2]);
            min_y = min_y.min(ent.bbox[1]).min(ent.bbox[3]);
            max_x = max_x.max(ent.bbox[0]).max(ent.bbox[2]);
            max_y = max_y.max(ent.bbox[1]).max(ent.bbox[3]);
        }
    }
    if min_x.is_finite() && max_x.is_finite() && min_y.is_finite() && max_y.is_finite() {
        (0.5 * (min_x + max_x), 0.5 * (min_y + max_y))
    } else {
        (0.0, 0.0)
    }
}

/// Directed IEEE-754 rounding down so `[f32_down(lo), f32_up(hi)]` always encloses `[lo, hi]`.
pub(super) fn f32_down(v: f64) -> f32 {
    let r = v as f32;
    if r.is_finite() && f64::from(r) > v { r.next_down() } else { r }
}

/// Directed IEEE-754 rounding up so `[f32_down(lo), f32_up(hi)]` always encloses `[lo, hi]`.
pub(super) fn f32_up(v: f64) -> f32 {
    let r = v as f32;
    if r.is_finite() && f64::from(r) < v { r.next_up() } else { r }
}

fn push_rtc_bbox(out: &mut Vec<u8>, bbox: [f64; 4], rtc_x: f64, rtc_y: f64) {
    let (min_x, max_x) = (bbox[0].min(bbox[2]), bbox[0].max(bbox[2]));
    let (min_y, max_y) = (bbox[1].min(bbox[3]), bbox[1].max(bbox[3]));
    for v in [
        f32_down(min_x - rtc_x),
        f32_down(min_y - rtc_y),
        f32_up(max_x - rtc_x),
        f32_up(max_y - rtc_y),
    ] {
        out.extend_from_slice(&v.to_le_bytes());
    }
}

#[cfg(test)]
pub(super) fn push_rtc_bbox_for_test(out: &mut Vec<u8>, bbox: [f64; 4], rtc_x: f64, rtc_y: f64) {
    push_rtc_bbox(out, bbox, rtc_x, rtc_y);
}

/// Encode grouped Web UI sheet entities into aligned little-endian `CPCK` v1 bytes.
pub(super) fn encode_pick_binary_v1(
    units: &DrawingUnits,
    entities: &[WebEntityDto],
) -> Result<Vec<u8>, CadError> {
    let (rtc_x, rtc_y) = compute_rtc_origin(entities);
    let mut part_count = 0usize;
    let mut point_count = 0usize;
    for ent in entities {
        part_count = part_count.saturating_add(ent.parts.len());
        for part in &ent.parts {
            point_count = point_count.saturating_add(part.points.len());
        }
    }

    let mut strings = StringInterner::new();
    let units_name_idx = strings.intern(&units.name)?;
    let ent_count = entities.len();

    let mut ent_len_area = Vec::with_capacity(ent_count * 16);
    let mut ent_ints = Vec::with_capacity(ent_count * 24);
    let mut ent_bbox = Vec::with_capacity(ent_count * 16);
    let mut ent_part_starts = Vec::with_capacity((ent_count + 1) * 4);
    let mut part_meta = Vec::with_capacity(part_count * 16);
    let mut part_bbox = Vec::with_capacity(part_count * 16);
    let mut part_pt_starts = Vec::with_capacity((part_count + 1) * 4);
    let mut coords = Vec::with_capacity(point_count * 8);

    let mut cur_part = 0usize;
    let mut cur_pt = 0usize;
    for (ei, ent) in entities.iter().enumerate() {
        let owner_idx = u32_checked(ei, "pick entity owner index")?;
        ent_part_starts.extend_from_slice(&u32_checked(cur_part, "pick part start")?.to_le_bytes());
        ent_len_area.extend_from_slice(&ent.length.to_le_bytes());
        ent_len_area.extend_from_slice(&ent.area.to_le_bytes());
        let ints = [
            strings.intern_i32(&ent.handle_hex)?,
            strings.intern_opt_i32(ent.space.as_deref())?,
            strings.intern_i32(&ent.etype)?,
            strings.intern_i32(&ent.layer)?,
            strings.intern_opt_i32(ent.block.as_deref())?,
            strings.intern_opt_i32(ent.text.as_deref())?,
        ];
        for v in ints {
            ent_ints.extend_from_slice(&v.to_le_bytes());
        }
        push_rtc_bbox(&mut ent_bbox, ent.bbox, rtc_x, rtc_y);

        for part in &ent.parts {
            part_pt_starts.extend_from_slice(&u32_checked(cur_pt, "pick point start")?.to_le_bytes());
            let flags = u32::from(part.closed) | (u32::from(is_web_linework_etype(&part.etype)) << 1);
            for v in [owner_idx, strings.intern(&part.etype)?, strings.intern(&part.layer)?, flags] {
                part_meta.extend_from_slice(&v.to_le_bytes());
            }
            push_rtc_bbox(&mut part_bbox, part.bbox, rtc_x, rtc_y);
            for p in &part.points {
                if p[0].is_finite() && p[1].is_finite() {
                    coords.extend_from_slice(&((p[0] - rtc_x) as f32).to_le_bytes());
                    coords.extend_from_slice(&((p[1] - rtc_y) as f32).to_le_bytes());
                    cur_pt += 1;
                }
            }
            cur_part += 1;
        }
    }
    ent_part_starts.extend_from_slice(&u32_checked(cur_part, "pick part end")?.to_le_bytes());
    part_pt_starts.extend_from_slice(&u32_checked(cur_pt, "pick point end")?.to_le_bytes());

    let string_count = u32_checked(strings.ends.len(), "pick string count")?;
    let string_blob_bytes = u32_checked(strings.blob.len(), "pick string blob bytes")?;
    let mut buf = Vec::with_capacity(
        PICK_HEADER_BYTES
            + ent_len_area.len()
            + ent_ints.len()
            + ent_bbox.len()
            + ent_part_starts.len()
            + part_meta.len()
            + part_bbox.len()
            + part_pt_starts.len()
            + coords.len()
            + strings.ends.len() * 4
            + strings.blob.len(),
    );
    buf.extend_from_slice(&PICK_BINARY_MAGIC);
    for v in [
        PICK_BINARY_VERSION,
        string_count,
        u32_checked(ent_count, "pick entity count")?,
        u32_checked(cur_part, "pick part count")?,
        u32_checked(cur_pt, "pick point count")?,
        units_name_idx,
        string_blob_bytes,
    ] {
        buf.extend_from_slice(&v.to_le_bytes());
    }
    buf.extend_from_slice(&units.to_meters.unwrap_or(f64::NAN).to_le_bytes());
    buf.extend_from_slice(&rtc_x.to_le_bytes());
    buf.extend_from_slice(&rtc_y.to_le_bytes());
    buf.extend_from_slice(&ent_len_area);
    buf.extend_from_slice(&ent_ints);
    buf.extend_from_slice(&ent_bbox);
    buf.extend_from_slice(&ent_part_starts);
    buf.extend_from_slice(&part_meta);
    buf.extend_from_slice(&part_bbox);
    buf.extend_from_slice(&part_pt_starts);
    buf.extend_from_slice(&coords);
    for end in &strings.ends {
        buf.extend_from_slice(&end.to_le_bytes());
    }
    buf.extend_from_slice(&strings.blob);
    Ok(buf)
}

struct PickOffsets {
    sc: usize,
    ec: usize,
    pc: usize,
    ptc: usize,
    units_name_idx: usize,
    to_meters_raw: f64,
    rtc_x: f64,
    rtc_y: f64,
    la_off: usize,
    ints_off: usize,
    eps_off: usize,
    pm_off: usize,
    pbox_off: usize,
    pps_off: usize,
    coords_off: usize,
    sends_off: usize,
    blob_off: usize,
}

fn read_le_bytes<const N: usize>(buf: &[u8], off: usize, label: &str) -> Result<[u8; N], CadError> {
    let end = off
        .checked_add(N)
        .ok_or_else(|| CadError::runtime(format!("{label} binary offset overflow")))?;
    buf.get(off..end)
        .and_then(|s| s.try_into().ok())
        .ok_or_else(|| CadError::runtime(format!("{label} binary offset out of bounds")))
}

pub(super) fn read_u16_le(buf: &[u8], off: usize, label: &str) -> Result<u16, CadError> {
    Ok(u16::from_le_bytes(read_le_bytes(buf, off, label)?))
}

pub(super) fn read_u32_le(buf: &[u8], off: usize, label: &str) -> Result<u32, CadError> {
    Ok(u32::from_le_bytes(read_le_bytes(buf, off, label)?))
}

pub(super) fn read_i32_le(buf: &[u8], off: usize, label: &str) -> Result<i32, CadError> {
    Ok(i32::from_le_bytes(read_le_bytes(buf, off, label)?))
}

pub(super) fn read_f32_le(buf: &[u8], off: usize, label: &str) -> Result<f32, CadError> {
    Ok(f32::from_le_bytes(read_le_bytes(buf, off, label)?))
}

pub(super) fn read_f64_le(buf: &[u8], off: usize, label: &str) -> Result<f64, CadError> {
    Ok(f64::from_le_bytes(read_le_bytes(buf, off, label)?))
}

pub(super) fn checked_region_end(start: usize, count: usize, stride: usize, label: &str) -> Result<usize, CadError> {
    let span = count
        .checked_mul(stride)
        .ok_or_else(|| CadError::runtime(format!("{label} binary offset overflow")))?;
    start
        .checked_add(span)
        .ok_or_else(|| CadError::runtime(format!("{label} binary offset overflow")))
}

fn parse_pick_offsets(buf: &[u8]) -> Result<PickOffsets, CadError> {
    if buf.len() < PICK_HEADER_BYTES || buf.get(0..4) != Some(&PICK_BINARY_MAGIC) {
        return Err(CadError::runtime("invalid pick binary header"));
    }
    if read_u32_le(buf, 4, "pick")? != PICK_BINARY_VERSION {
        return Err(CadError::runtime("unsupported pick binary version"));
    }
    let sc = read_u32_le(buf, 8, "pick")? as usize;
    let ec = read_u32_le(buf, 12, "pick")? as usize;
    let pc = read_u32_le(buf, 16, "pick")? as usize;
    let ptc = read_u32_le(buf, 20, "pick")? as usize;
    let units_name_idx = read_u32_le(buf, 24, "pick")? as usize;
    let blob_len = read_u32_le(buf, 28, "pick")? as usize;
    let to_meters_raw = read_f64_le(buf, 32, "pick")?;
    let rtc_x = read_f64_le(buf, 40, "pick")?;
    let rtc_y = read_f64_le(buf, 48, "pick")?;
    let ec_plus_1 = ec.checked_add(1).ok_or_else(|| CadError::runtime("pick binary offset overflow"))?;
    let pc_plus_1 = pc.checked_add(1).ok_or_else(|| CadError::runtime("pick binary offset overflow"))?;
    let la_off = PICK_HEADER_BYTES;
    let ints_off = checked_region_end(la_off, ec, 16, "pick")?;
    let ebox_off = checked_region_end(ints_off, ec, 24, "pick")?;
    let eps_off = checked_region_end(ebox_off, ec, 16, "pick")?;
    let pm_off = checked_region_end(eps_off, ec_plus_1, 4, "pick")?;
    let pbox_off = checked_region_end(pm_off, pc, 16, "pick")?;
    let pps_off = checked_region_end(pbox_off, pc, 16, "pick")?;
    let coords_off = checked_region_end(pps_off, pc_plus_1, 4, "pick")?;
    let sends_off = checked_region_end(coords_off, ptc, 8, "pick")?;
    let blob_off = checked_region_end(sends_off, sc, 4, "pick")?;
    if blob_off.checked_add(blob_len) != Some(buf.len()) {
        return Err(CadError::runtime("pick binary length mismatch"));
    }
    Ok(PickOffsets {
        sc, ec, pc, ptc, units_name_idx, to_meters_raw, rtc_x, rtc_y,
        la_off, ints_off, eps_off, pm_off, pbox_off, pps_off, coords_off, sends_off, blob_off,
    })
}

fn read_pick_str<'a>(buf: &'a [u8], o: &PickOffsets, idx: usize) -> Result<&'a str, CadError> {
    if idx >= o.sc {
        return Err(CadError::runtime("pick string index out of bounds"));
    }
    let start = if idx == 0 {
        0
    } else {
        read_u32_le(buf, checked_region_end(o.sends_off, idx - 1, 4, "pick")?, "pick")? as usize
    };
    let end = read_u32_le(buf, checked_region_end(o.sends_off, idx, 4, "pick")?, "pick")? as usize;
    if start > end {
        return Err(CadError::runtime("pick string range invalid"));
    }
    let s_off = o.blob_off.checked_add(start).ok_or_else(|| CadError::runtime("pick string offset overflow"))?;
    let e_off = o.blob_off.checked_add(end).ok_or_else(|| CadError::runtime("pick string offset overflow"))?;
    let slice = buf
        .get(s_off..e_off)
        .ok_or_else(|| CadError::runtime("pick string slice out of bounds"))?;
    std::str::from_utf8(slice).map_err(|_| CadError::runtime("pick string is not valid UTF-8"))
}

fn read_pick_opt_str(buf: &[u8], o: &PickOffsets, idx: i32) -> Result<Option<String>, CadError> {
    if idx < 0 {
        return Ok(None);
    }
    Ok(Some(read_pick_str(buf, o, idx as usize)?.to_owned()))
}

fn read_world_bbox(buf: &[u8], off: usize, rtc_x: f64, rtc_y: f64) -> Result<[f64; 4], CadError> {
    Ok([
        f64::from(read_f32_le(buf, off, "pick")?) + rtc_x,
        f64::from(read_f32_le(buf, checked_region_end(off, 1, 4, "pick")?, "pick")?) + rtc_y,
        f64::from(read_f32_le(buf, checked_region_end(off, 2, 4, "pick")?, "pick")?) + rtc_x,
        f64::from(read_f32_le(buf, checked_region_end(off, 3, 4, "pick")?, "pick")?) + rtc_y,
    ])
}

pub(super) fn read_pick_rtc_origin(buf: &[u8]) -> Result<[f64; 2], CadError> {
    let o = parse_pick_offsets(buf)?;
    let _ = (o.units_name_idx, o.to_meters_raw);
    Ok([o.rtc_x, o.rtc_y])
}

fn entity_part_range(buf: &[u8], o: &PickOffsets, entity_idx: usize) -> Result<(usize, usize), CadError> {
    if entity_idx >= o.ec {
        return Err(CadError::runtime("pick entity index out of bounds"));
    }
    let eps_i = checked_region_end(o.eps_off, entity_idx, 4, "pick")?;
    let p_start = read_u32_le(buf, eps_i, "pick")? as usize;
    let p_end = read_u32_le(buf, checked_region_end(eps_i, 1, 4, "pick")?, "pick")? as usize;
    if p_start > p_end || p_end > o.pc {
        return Err(CadError::runtime("pick entity part range out of bounds"));
    }
    Ok((p_start, p_end))
}

/// Liang–Barsky closed-segment vs. axis-aligned rectangle test (mirrors `segTouches` in `web/src/lib/pickBinary.ts`).
fn segment_touches_rect(bbox: [f64; 4], a: [f64; 2], b: [f64; 2]) -> bool {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let (mut t0, mut t1) = (0.0_f64, 1.0_f64);
    for (p, q) in [(-dx, a[0] - bbox[0]), (dx, bbox[2] - a[0]), (-dy, a[1] - bbox[1]), (dy, bbox[3] - a[1])] {
        if p == 0.0 {
            if q < 0.0 {
                return false;
            }
        } else if p < 0.0 {
            t0 = t0.max(q / p);
        } else {
            t1 = t1.min(q / p);
        }
    }
    t0 <= t1
}

/// Crossing test for one part (mirrors `partIntersectsRtc` in `web/src/lib/pickBinary.ts`): part AABB
/// overlap first, then exact polyline geometry for linework parts, closing the ring for closed parts and `CIRCLE`.
fn part_intersects_bbox(buf: &[u8], o: &PickOffsets, pi: usize, bbox: [f64; 4]) -> Result<bool, CadError> {
    let pb = read_world_bbox(buf, checked_region_end(o.pbox_off, pi, 16, "pick")?, o.rtc_x, o.rtc_y)?;
    if pb[0] > bbox[2] || pb[2] < bbox[0] || pb[1] > bbox[3] || pb[3] < bbox[1] {
        return Ok(false);
    }
    let pm = checked_region_end(o.pm_off, pi, 16, "pick")?;
    let flags = read_u32_le(buf, pm + 12, "pick")?;
    let pps_i = checked_region_end(o.pps_off, pi, 4, "pick")?;
    let pt_start = read_u32_le(buf, pps_i, "pick")? as usize;
    let pt_end = read_u32_le(buf, checked_region_end(pps_i, 1, 4, "pick")?, "pick")? as usize;
    if pt_start > pt_end || pt_end > o.ptc {
        return Err(CadError::runtime("pick part point range out of bounds"));
    }
    if flags & 2 == 0 || pt_end - pt_start < 2 {
        return Ok(true);
    }
    let point = |ti: usize| -> Result<[f64; 2], CadError> {
        let off = checked_region_end(o.coords_off, ti, 8, "pick")?;
        Ok([f64::from(read_f32_le(buf, off, "pick")?) + o.rtc_x, f64::from(read_f32_le(buf, off + 4, "pick")?) + o.rtc_y])
    };
    let mut prev = point(pt_start)?;
    for ti in pt_start + 1..pt_end {
        let cur = point(ti)?;
        if segment_touches_rect(bbox, prev, cur) {
            return Ok(true);
        }
        prev = cur;
    }
    let closed = flags & 1 != 0 || read_pick_str(buf, o, read_u32_le(buf, pm + 4, "pick")? as usize)? == "CIRCLE";
    Ok(closed && segment_touches_rect(bbox, prev, point(pt_start)?))
}

/// Window pick (`inside_only`, mirrors `queryPickArea(!crossing)`) needs at least one part and every part's
/// bbox inside `bbox`; crossing pick needs any part whose exact geometry touches `bbox`.
pub(super) fn pick_entity_parts_match_bbox(
    buf: &[u8],
    entity_idx: usize,
    bbox: [f64; 4],
    inside_only: bool,
) -> Result<bool, CadError> {
    let o = parse_pick_offsets(buf)?;
    let (p_start, p_end) = entity_part_range(buf, &o, entity_idx)?;
    if inside_only && p_start == p_end {
        return Ok(false);
    }
    for pi in p_start..p_end {
        let hit = if inside_only {
            let pb = read_world_bbox(buf, checked_region_end(o.pbox_off, pi, 16, "pick")?, o.rtc_x, o.rtc_y)?;
            pb[0] >= bbox[0] && pb[1] >= bbox[1] && pb[2] <= bbox[2] && pb[3] <= bbox[3]
        } else {
            part_intersects_bbox(buf, &o, pi, bbox)?
        };
        // Window: first part outside decides `false`; crossing: first touching part decides `true`.
        if hit != inside_only {
            return Ok(hit);
        }
    }
    Ok(inside_only)
}

pub(super) fn decode_pick_entity_v1(
    buf: &[u8],
    entity_idx: usize,
) -> Result<super::WebEntityDto, CadError> {
    let o = parse_pick_offsets(buf)?;
    let (p_start, p_end) = entity_part_range(buf, &o, entity_idx)?;
    let la = checked_region_end(o.la_off, entity_idx, 16, "pick")?;
    let ints = checked_region_end(o.ints_off, entity_idx, 24, "pick")?;
    let length = read_f64_le(buf, la, "pick")?;
    let area = read_f64_le(buf, checked_region_end(la, 1, 8, "pick")?, "pick")?;
    let handle_hex = read_pick_opt_str(buf, &o, read_i32_le(buf, ints, "pick")?)?.unwrap_or_default();
    let space = read_pick_opt_str(buf, &o, read_i32_le(buf, ints + 4, "pick")?)?;
    let etype = read_pick_opt_str(buf, &o, read_i32_le(buf, ints + 8, "pick")?)?.unwrap_or_default();
    let layer = read_pick_opt_str(buf, &o, read_i32_le(buf, ints + 12, "pick")?)?.unwrap_or_default();
    let block = read_pick_opt_str(buf, &o, read_i32_le(buf, ints + 16, "pick")?)?;
    let text = read_pick_opt_str(buf, &o, read_i32_le(buf, ints + 20, "pick")?)?;
    let ebox_base = checked_region_end(o.ints_off, o.ec, 24, "pick")?;
    let ebox = read_world_bbox(buf, checked_region_end(ebox_base, entity_idx, 16, "pick")?, o.rtc_x, o.rtc_y)?;
    let mut parts = Vec::with_capacity(p_end - p_start);
    for pi in p_start..p_end {
        let pm = checked_region_end(o.pm_off, pi, 16, "pick")?;
        let p_etype = read_pick_str(buf, &o, read_u32_le(buf, pm + 4, "pick")? as usize)?.to_owned();
        let p_layer = read_pick_str(buf, &o, read_u32_le(buf, pm + 8, "pick")? as usize)?.to_owned();
        let closed = (read_u32_le(buf, pm + 12, "pick")? & 1) != 0;
        let p_bbox = read_world_bbox(buf, checked_region_end(o.pbox_off, pi, 16, "pick")?, o.rtc_x, o.rtc_y)?;
        let pps_i = checked_region_end(o.pps_off, pi, 4, "pick")?;
        let pt_start = read_u32_le(buf, pps_i, "pick")? as usize;
        let pt_end = read_u32_le(buf, checked_region_end(pps_i, 1, 4, "pick")?, "pick")? as usize;
        if pt_start > pt_end || pt_end > o.ptc {
            return Err(CadError::runtime("pick part point range out of bounds"));
        }
        let mut points = Vec::with_capacity(pt_end - pt_start);
        for ti in pt_start..pt_end {
            let off = checked_region_end(o.coords_off, ti, 8, "pick")?;
            points.push([
                f64::from(read_f32_le(buf, off, "pick")?) + o.rtc_x,
                f64::from(read_f32_le(buf, off + 4, "pick")?) + o.rtc_y,
            ]);
        }
        parts.push(super::WebPartDto { etype: p_etype, layer: p_layer, bbox: p_bbox, points, closed });
    }
    Ok(super::WebEntityDto {
        handle_hex, space, etype, layer, bbox: ebox, text, length, area, block, parts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene_ir::WebPartDto;

    fn u32_at(buf: &[u8], off: usize) -> u32 { u32::from_le_bytes(buf[off..off + 4].try_into().unwrap()) }
    fn i32_at(buf: &[u8], off: usize) -> i32 { i32::from_le_bytes(buf[off..off + 4].try_into().unwrap()) }
    fn f32_at(buf: &[u8], off: usize) -> f32 { f32::from_le_bytes(buf[off..off + 4].try_into().unwrap()) }
    fn f64_at(buf: &[u8], off: usize) -> f64 { f64::from_le_bytes(buf[off..off + 8].try_into().unwrap()) }

    #[test]
    fn encodes_empty_sheet_with_aligned_header() {
        let units = crate::scene_ir::drawing_units_from_code(4);
        let buf = encode_pick_binary_v1(&units, &[]).unwrap();
        assert_eq!(&buf[0..4], b"CPCK");
        assert_eq!((u32_at(&buf, 4), u32_at(&buf, 8), u32_at(&buf, 12), u32_at(&buf, 16), u32_at(&buf, 20)), (1, 1, 0, 0, 0));
        assert_eq!((f64_at(&buf, 32), f64_at(&buf, 40), f64_at(&buf, 48)), (0.001, 0.0, 0.0));
        let expected_len = PICK_HEADER_BYTES + 4 + 4 + 4 + "Millimeters".len();
        assert_eq!(buf.len(), expected_len);
    }

    #[test]
    fn encodes_entities_spaces_blocks_text_and_rtc_coords() {
        let units = crate::scene_ir::drawing_units_from_code(0);
        let entities = vec![
            WebEntityDto {
                handle_hex: "A1".to_owned(), space: Some("Layout1:VP2".to_owned()),
                etype: "LINE".to_owned(), layer: "0".to_owned(), bbox: [100.0, 200.0, 110.0, 200.0],
                text: None, length: 10.0, area: 0.0, block: None,
                parts: vec![WebPartDto {
                    etype: "LINE".to_owned(), layer: "0".to_owned(), bbox: [100.0, 200.0, 110.0, 200.0],
                    points: vec![[100.0, 200.0], [110.0, 200.0]], closed: false,
                }],
            },
            WebEntityDto {
                handle_hex: "B2".to_owned(), space: None,
                etype: "INSERT".to_owned(), layer: "DOOR".to_owned(), bbox: [120.0, 210.0, 122.0, 214.0],
                text: Some("D-01".to_owned()), length: 0.0, area: 8.0, block: Some("DOOR_BLK".to_owned()),
                parts: vec![WebPartDto {
                    etype: "TEXT".to_owned(), layer: "DOOR".to_owned(), bbox: [120.0, 210.0, 122.0, 214.0],
                    points: Vec::new(), closed: true,
                }],
            },
        ];
        let buf = encode_pick_binary_v1(&units, &entities).unwrap();
        let (sc, ec, pc, ptc, u_idx, blob_len) = (
            u32_at(&buf, 8) as usize, u32_at(&buf, 12) as usize, u32_at(&buf, 16) as usize,
            u32_at(&buf, 20) as usize, u32_at(&buf, 24) as usize, u32_at(&buf, 28) as usize,
        );
        assert_eq!((ec, pc, ptc, u_idx), (2, 2, 2, 0));
        assert!(f64_at(&buf, 32).is_nan());
        let (rtc_x, rtc_y) = (f64_at(&buf, 40), f64_at(&buf, 48));
        assert!((rtc_x - 111.0).abs() < 1e-9 && (rtc_y - 207.0).abs() < 1e-9);

        let la_off = PICK_HEADER_BYTES;
        let ints_off = la_off + ec * 16;
        let ebox_off = ints_off + ec * 24;
        let eps_off = ebox_off + ec * 16;
        let pm_off = eps_off + (ec + 1) * 4;
        let pbox_off = pm_off + pc * 16;
        let pps_off = pbox_off + pc * 16;
        let coords_off = pps_off + (pc + 1) * 4;
        let sends_off = coords_off + ptc * 8;
        let blob_off = sends_off + sc * 4;
        assert_eq!(buf.len(), blob_off + blob_len);

        let s_at = |idx: i32| -> Option<&str> {
            if idx < 0 { return None; }
            let i = idx as usize;
            let start = if i == 0 { 0 } else { u32_at(&buf, sends_off + (i - 1) * 4) as usize };
            let end = u32_at(&buf, sends_off + i * 4) as usize;
            Some(std::str::from_utf8(&buf[blob_off + start..blob_off + end]).unwrap())
        };
        assert_eq!((f64_at(&buf, la_off), f64_at(&buf, la_off + 24)), (10.0, 8.0));
        assert_eq!(s_at(i32_at(&buf, ints_off + 4)), Some("Layout1:VP2"));
        assert_eq!(s_at(i32_at(&buf, ints_off + 24 + 16)), Some("DOOR_BLK"));
        assert_eq!(s_at(i32_at(&buf, ints_off + 24 + 20)), Some("D-01"));
        assert_eq!((u32_at(&buf, pm_off + 12), u32_at(&buf, pm_off + 28)), (2, 1));
        assert!((f64::from(f32_at(&buf, coords_off)) + rtc_x - 100.0).abs() < 1e-4);
        assert!((f64::from(f32_at(&buf, coords_off + 4)) + rtc_y - 200.0).abs() < 1e-4);
    }

    fn part_of(etype: &str, points: &[[f64; 2]], closed: bool) -> WebPartDto {
        let mut bbox = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
        for p in points {
            bbox = [bbox[0].min(p[0]), bbox[1].min(p[1]), bbox[2].max(p[0]), bbox[3].max(p[1])];
        }
        WebPartDto { etype: etype.to_owned(), layer: "0".to_owned(), bbox, points: points.to_vec(), closed }
    }

    fn line_part(a: [f64; 2], b: [f64; 2]) -> WebPartDto { part_of("LINE", &[a, b], false) }

    fn entity_of(handle: &str, etype: &str, parts: Vec<WebPartDto>) -> WebEntityDto {
        let mut bbox = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
        for p in &parts {
            bbox = [bbox[0].min(p.bbox[0]), bbox[1].min(p.bbox[1]), bbox[2].max(p.bbox[2]), bbox[3].max(p.bbox[3])];
        }
        if parts.is_empty() {
            bbox = [0.0, 0.0, 1.0, 1.0];
        }
        WebEntityDto {
            handle_hex: handle.to_owned(), space: None, etype: etype.to_owned(), layer: "0".to_owned(), bbox,
            text: None, length: 0.0, area: 0.0, block: None, parts,
        }
    }

    fn hits(entities: &[WebEntityDto], bbox: [f64; 4], inside_only: bool) -> Vec<bool> {
        let buf = encode_pick_binary_v1(&crate::scene_ir::drawing_units_from_code(0), entities).unwrap();
        (0..entities.len()).map(|i| pick_entity_parts_match_bbox(&buf, i, bbox, inside_only).unwrap()).collect()
    }

    /// #1775 ①: `inside=1` window must require every sub-part inside, not any.
    #[test]
    fn window_pick_requires_every_part_inside_bbox() {
        let block = entity_of(
            "1", "INSERT",
            vec![line_part([5.0, 5.0], [15.0, 15.0]), line_part([900.0, 900.0], [1000.0, 1000.0])],
        );
        let small = entity_of("2", "LINE", vec![line_part([5.0, 10.0], [15.0, 10.0])]);
        let all_in = entity_of(
            "3", "INSERT",
            vec![line_part([1.0, 1.0], [2.0, 2.0]), line_part([3.0, 3.0], [19.0, 19.0])],
        );
        let empty = entity_of("4", "INSERT", Vec::new());
        let ents = [block, small, all_in, empty];
        assert_eq!(hits(&ents, [0.0, 0.0, 20.0, 20.0], true), vec![false, true, true, false]);
        assert_eq!(hits(&ents, [0.0, 0.0, 20.0, 20.0], false), vec![true, true, true, false]);
        assert_eq!(hits(&ents, [-1.0, -1.0, 1001.0, 1001.0], true), vec![true, true, true, false]);
    }

    /// #1775 ②: `inside=0` crossing must test the encoded segments, not only the part AABB.
    #[test]
    fn crossing_pick_uses_segment_geometry_not_part_bbox() {
        let diag = [entity_of("1", "LINE", vec![line_part([0.0, 100.0], [100.0, 0.0])])];
        assert_eq!(hits(&diag, [0.0, 0.0, 10.0, 10.0], false), vec![false]);
        assert_eq!(hits(&diag, [45.0, 45.0, 55.0, 55.0], false), vec![true]);
        // Touching the query rectangle's corner exactly still counts as crossing (closed test).
        assert_eq!(hits(&diag, [50.0, 50.0, 60.0, 60.0], false), vec![true]);
        // An open polyline whose bbox covers the query box but whose segments all miss it.
        let l_shape = [entity_of(
            "2", "LWPOLYLINE",
            vec![part_of("LWPOLYLINE", &[[0.0, 100.0], [0.0, 0.0], [100.0, 0.0]], false)],
        )];
        assert_eq!(hits(&l_shape, [40.0, 40.0, 60.0, 60.0], false), vec![false]);
        assert_eq!(hits(&l_shape, [-5.0, 40.0, 5.0, 60.0], false), vec![true]);
    }

    /// Closed rings and `CIRCLE` close back to the first vertex, like `partIntersectsRtc`; open ones do not.
    #[test]
    fn crossing_pick_closes_rings_for_closed_parts_and_circles() {
        // The only segment reaching the box is the implicit closing edge (100,100)->(0,0).
        let pts = [[0.0, 0.0], [100.0, 0.0], [100.0, 100.0]];
        let ents = [
            entity_of("1", "LWPOLYLINE", vec![part_of("LWPOLYLINE", &pts, true)]),
            entity_of("2", "LWPOLYLINE", vec![part_of("LWPOLYLINE", &pts, false)]),
            entity_of("3", "CIRCLE", vec![part_of("CIRCLE", &pts, false)]),
        ];
        assert_eq!(hits(&ents, [20.0, 30.0, 40.0, 60.0], false), vec![true, false, true]);
    }

    /// Non-linework parts (TEXT, HATCH, points) keep the part-AABB crossing test.
    #[test]
    fn crossing_pick_keeps_bbox_test_for_non_linework_and_point_parts() {
        let mut text = part_of("TEXT", &[[0.0, 100.0], [100.0, 0.0]], false);
        text.bbox = [0.0, 0.0, 100.0, 100.0];
        let ents = [
            entity_of("1", "TEXT", vec![text]),
            entity_of("2", "LINE", vec![part_of("LINE", &[[5.0, 5.0]], false)]),
        ];
        assert_eq!(hits(&ents, [0.0, 0.0, 10.0, 10.0], false), vec![true, true]);
        assert_eq!(hits(&ents, [200.0, 200.0, 210.0, 210.0], false), vec![false, false]);
    }
}
