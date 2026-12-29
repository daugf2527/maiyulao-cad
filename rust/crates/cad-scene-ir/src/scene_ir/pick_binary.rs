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

fn push_rtc_bbox(out: &mut Vec<u8>, bbox: [f64; 4], rtc_x: f64, rtc_y: f64) {
    let x0 = (bbox[0] - rtc_x) as f32;
    let y0 = (bbox[1] - rtc_y) as f32;
    let x1 = (bbox[2] - rtc_x) as f32;
    let y1 = (bbox[3] - rtc_y) as f32;
    let (lo_x, hi_x) = if x0 <= x1 { (x0, x1) } else { (x1, x0) };
    let (lo_y, hi_y) = if y0 <= y1 { (y0, y1) } else { (y1, y0) };
    for v in [lo_x, lo_y, hi_x, hi_y] {
        out.extend_from_slice(&v.to_le_bytes());
    }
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
}
