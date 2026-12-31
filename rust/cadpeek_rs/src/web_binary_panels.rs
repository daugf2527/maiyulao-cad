//! Compact aligned binary encoders (`CINS` v1, `CRMS` v1) for Web UI takeoff panels.

use crate::CadError;
use rustc_hash::FxHashMap;
use serde_json::Value;

const INSTANCES_MAGIC: [u8; 4] = *b"CINS";
const ROOMS_MAGIC: [u8; 4] = *b"CRMS";
const BINARY_VERSION: u32 = 1;
const INSTANCES_HEADER_BYTES: usize = 32;
const ROOMS_HEADER_BYTES: usize = 48;

struct StrPool {
    map: FxHashMap<String, u32>,
    ends: Vec<u32>,
    blob: Vec<u8>,
}

impl StrPool {
    fn new() -> Self {
        Self { map: FxHashMap::default(), ends: Vec::new(), blob: Vec::new() }
    }

    fn intern(&mut self, s: &str) -> Result<u32, CadError> {
        if let Some(&idx) = self.map.get(s) {
            return Ok(idx);
        }
        let idx = u32::try_from(self.ends.len()).map_err(|_| CadError::runtime("string table count overflow"))?;
        self.blob.extend_from_slice(s.as_bytes());
        let end = u32::try_from(self.blob.len()).map_err(|_| CadError::runtime("string table bytes overflow"))?;
        self.ends.push(end);
        self.map.insert(s.to_owned(), idx);
        Ok(idx)
    }

    fn intern_i32(&mut self, s: &str) -> Result<i32, CadError> {
        i32::try_from(self.intern(s)?).map_err(|_| CadError::runtime("string table index exceeds i32"))
    }

    fn intern_opt_i32(&mut self, s: Option<&str>) -> Result<i32, CadError> {
        match s {
            Some(v) => self.intern_i32(v),
            None => Ok(-1),
        }
    }

    fn append_to(&self, buf: &mut Vec<u8>) {
        for &end in &self.ends {
            buf.extend_from_slice(&end.to_le_bytes());
        }
        buf.extend_from_slice(&self.blob);
    }
}

fn u32_of(val: usize, label: &str) -> Result<u32, CadError> {
    u32::try_from(val).map_err(|_| CadError::runtime(format!("{label} exceeds u32")))
}

fn parse_bbox4(val: Option<&Value>) -> Option<[f64; 4]> {
    let arr = val?.as_array()?;
    if arr.len() != 4 {
        return None;
    }
    let out = [arr[0].as_f64()?, arr[1].as_f64()?, arr[2].as_f64()?, arr[3].as_f64()?];
    out.iter().all(|n| n.is_finite()).then_some(out)
}

/// Encode a `measure --instances` JSON payload into aligned `CINS` v1 bytes.
pub fn encode_instances_binary_v1(val: &Value) -> Result<Vec<u8>, CadError> {
    let total = u32::try_from(val.get("total").and_then(Value::as_u64).unwrap_or(0))
        .map_err(|_| CadError::runtime("instances total exceeds u32"))?;
    let truncated = val.get("truncated").and_then(Value::as_bool) == Some(true);
    let items = val.get("instances").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);

    let mut strings = StrPool::new();
    let mut meta = Vec::with_capacity(items.len() * 20);
    let mut bboxes = Vec::with_capacity(items.len() * 16);
    let mut path_starts = Vec::with_capacity((items.len() + 1) * 4);
    let mut path_strs = Vec::new();
    let mut path_cursor = 0usize;

    for item in items {
        let handle = item.get("handle_hex").and_then(Value::as_str).unwrap_or("");
        let block_name = item.get("block_name").and_then(Value::as_str).unwrap_or("");
        let canonical = item.get("canonical_block").and_then(Value::as_str).unwrap_or("");
        let layer = item.get("layer").and_then(Value::as_str);
        let bbox = parse_bbox4(item.get("bbox"));
        let ints = [
            strings.intern_i32(handle)?,
            strings.intern_i32(block_name)?,
            strings.intern_i32(canonical)?,
            strings.intern_opt_i32(layer)?,
            i32::from(bbox.is_some()),
        ];
        for v in ints {
            meta.extend_from_slice(&v.to_le_bytes());
        }
        let b = bbox.unwrap_or([0.0; 4]);
        for coord in b {
            bboxes.extend_from_slice(&(coord as f32).to_le_bytes());
        }
        path_starts.extend_from_slice(&u32_of(path_cursor, "instance path start")?.to_le_bytes());
        if let Some(arr) = item.get("insert_handle_path").and_then(Value::as_array) {
            for seg in arr {
                if let Some(s) = seg.as_str() {
                    path_strs.push(strings.intern(s)?);
                    path_cursor += 1;
                }
            }
        }
    }
    path_starts.extend_from_slice(&u32_of(path_cursor, "instance path end")?.to_le_bytes());

    let mut buf = Vec::with_capacity(
        INSTANCES_HEADER_BYTES + meta.len() + bboxes.len() + path_starts.len() + path_strs.len() * 4 + strings.ends.len() * 4 + strings.blob.len(),
    );
    buf.extend_from_slice(&INSTANCES_MAGIC);
    for v in [
        BINARY_VERSION,
        total,
        u32::from(truncated),
        u32_of(items.len(), "instances count")?,
        u32_of(path_cursor, "instances path items")?,
        u32_of(strings.ends.len(), "instances strings")?,
        u32_of(strings.blob.len(), "instances string bytes")?,
    ] {
        buf.extend_from_slice(&v.to_le_bytes());
    }
    buf.extend_from_slice(&meta);
    buf.extend_from_slice(&bboxes);
    buf.extend_from_slice(&path_starts);
    for idx in path_strs {
        buf.extend_from_slice(&idx.to_le_bytes());
    }
    strings.append_to(&mut buf);
    Ok(buf)
}

fn rooms_rtc_origin(rooms: &[Value]) -> (f64, f64) {
    let (mut min_x, mut min_y) = (f64::INFINITY, f64::INFINITY);
    let (mut max_x, mut max_y) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    for room in rooms {
        if let Some(b) = parse_bbox4(room.get("bbox")) {
            min_x = min_x.min(b[0]).min(b[2]);
            min_y = min_y.min(b[1]).min(b[3]);
            max_x = max_x.max(b[0]).max(b[2]);
            max_y = max_y.max(b[1]).max(b[3]);
        }
    }
    if min_x.is_finite() && max_x.is_finite() && min_y.is_finite() && max_y.is_finite() {
        (0.5 * (min_x + max_x), 0.5 * (min_y + max_y))
    } else {
        (0.0, 0.0)
    }
}

/// Encode a `measure --rooms` JSON payload into aligned `CRMS` v1 bytes with RTC `f32` vertices.
pub fn encode_rooms_binary_v1(val: &Value) -> Result<Vec<u8>, CadError> {
    let total_area_m2 = val.get("rooms_total_area_m2").and_then(Value::as_f64).unwrap_or(f64::NAN);
    let rooms = val.get("rooms").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    let (rtc_x, rtc_y) = rooms_rtc_origin(rooms);

    let mut strings = StrPool::new();
    let mut areas = Vec::with_capacity(rooms.len() * 16);
    let mut meta = Vec::with_capacity(rooms.len() * 8);
    let mut bboxes = Vec::with_capacity(rooms.len() * 16);
    let mut pt_starts = Vec::with_capacity((rooms.len() + 1) * 4);
    let mut coords = Vec::new();
    let mut pt_cursor = 0usize;

    for room in rooms {
        let area_m2 = room.get("area_m2").and_then(Value::as_f64).unwrap_or(f64::NAN);
        let area_cad = room.get("area_cad").and_then(Value::as_f64).unwrap_or(0.0);
        areas.extend_from_slice(&area_m2.to_le_bytes());
        areas.extend_from_slice(&area_cad.to_le_bytes());

        let id = i32::try_from(room.get("id").and_then(Value::as_i64).unwrap_or(0))
            .map_err(|_| CadError::runtime("room id exceeds i32"))?;
        let name_idx = strings.intern_opt_i32(room.get("name").and_then(Value::as_str))?;
        meta.extend_from_slice(&id.to_le_bytes());
        meta.extend_from_slice(&name_idx.to_le_bytes());

        let b = parse_bbox4(room.get("bbox")).unwrap_or([0.0; 4]);
        let x0 = (b[0] - rtc_x) as f32;
        let y0 = (b[1] - rtc_y) as f32;
        let x1 = (b[2] - rtc_x) as f32;
        let y1 = (b[3] - rtc_y) as f32;
        for v in [x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)] {
            bboxes.extend_from_slice(&v.to_le_bytes());
        }

        pt_starts.extend_from_slice(&u32_of(pt_cursor, "room pt start")?.to_le_bytes());
        if let Some(verts) = room.get("vertices").and_then(Value::as_array) {
            for pt in verts {
                let Some(pair) = pt.as_array().filter(|a| a.len() == 2) else { continue };
                let (Some(x), Some(y)) = (pair[0].as_f64(), pair[1].as_f64()) else { continue };
                if x.is_finite() && y.is_finite() {
                    coords.extend_from_slice(&((x - rtc_x) as f32).to_le_bytes());
                    coords.extend_from_slice(&((y - rtc_y) as f32).to_le_bytes());
                    pt_cursor += 1;
                }
            }
        }
    }
    pt_starts.extend_from_slice(&u32_of(pt_cursor, "room pt end")?.to_le_bytes());

    let mut buf = Vec::with_capacity(
        ROOMS_HEADER_BYTES + areas.len() + meta.len() + bboxes.len() + pt_starts.len() + coords.len() + strings.ends.len() * 4 + strings.blob.len(),
    );
    buf.extend_from_slice(&ROOMS_MAGIC);
    for v in [
        BINARY_VERSION,
        u32_of(rooms.len(), "room count")?,
        u32_of(pt_cursor, "room point count")?,
        u32_of(strings.ends.len(), "room string count")?,
        u32_of(strings.blob.len(), "room string bytes")?,
    ] {
        buf.extend_from_slice(&v.to_le_bytes());
    }
    buf.extend_from_slice(&total_area_m2.to_le_bytes());
    buf.extend_from_slice(&rtc_x.to_le_bytes());
    buf.extend_from_slice(&rtc_y.to_le_bytes());
    buf.extend_from_slice(&areas);
    buf.extend_from_slice(&meta);
    buf.extend_from_slice(&bboxes);
    buf.extend_from_slice(&pt_starts);
    buf.extend_from_slice(&coords);
    strings.append_to(&mut buf);
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn u32_at(buf: &[u8], off: usize) -> u32 { u32::from_le_bytes(buf[off..off + 4].try_into().unwrap()) }
    fn i32_at(buf: &[u8], off: usize) -> i32 { i32::from_le_bytes(buf[off..off + 4].try_into().unwrap()) }
    fn f32_at(buf: &[u8], off: usize) -> f32 { f32::from_le_bytes(buf[off..off + 4].try_into().unwrap()) }
    fn f64_at(buf: &[u8], off: usize) -> f64 { f64::from_le_bytes(buf[off..off + 8].try_into().unwrap()) }

    #[test]
    fn encodes_instances_binary_v1_roundtrip() {
        let payload = json!({
            "total": 2,
            "truncated": true,
            "instances": [
                { "handle_hex": "A1", "block_name": "BLK", "canonical_block": "BLK", "layer": "L1", "bbox": [1.0, 2.0, 3.0, 4.0], "insert_handle_path": ["P0", "A1"] },
                { "handle_hex": "B2", "block_name": "BLK", "canonical_block": "BLK", "bbox": null }
            ]
        });
        let buf = encode_instances_binary_v1(&payload).unwrap();
        assert_eq!(&buf[0..4], b"CINS");
        assert_eq!((u32_at(&buf, 4), u32_at(&buf, 8), u32_at(&buf, 12), u32_at(&buf, 16), u32_at(&buf, 20)), (1, 2, 1, 2, 2));
        let meta_off = INSTANCES_HEADER_BYTES;
        assert_eq!((i32_at(&buf, meta_off + 16), i32_at(&buf, meta_off + 20 + 12), i32_at(&buf, meta_off + 20 + 16)), (1, -1, 0));
        let bbox_off = meta_off + 40;
        assert_eq!(f32_at(&buf, bbox_off + 8), 3.0);
        let pstarts_off = bbox_off + 32;
        assert_eq!((u32_at(&buf, pstarts_off), u32_at(&buf, pstarts_off + 4), u32_at(&buf, pstarts_off + 8)), (0, 2, 2));
    }

    #[test]
    fn encodes_rooms_binary_v1_roundtrip() {
        let payload = json!({
            "rooms_total_area_m2": 12.5,
            "rooms": [
                { "id": 7, "name": "Lobby", "area_m2": 12.5, "area_cad": 12500000.0, "bbox": [10.0, 20.0, 15.0, 22.5], "vertices": [[10.0, 20.0], [15.0, 20.0], [15.0, 22.5]] },
                { "id": 8, "name": null, "area_m2": null, "area_cad": 4.0, "bbox": [0.0, 0.0, 2.0, 2.0], "vertices": [] }
            ]
        });
        let buf = encode_rooms_binary_v1(&payload).unwrap();
        assert_eq!(&buf[0..4], b"CRMS");
        assert_eq!((u32_at(&buf, 4), u32_at(&buf, 8), u32_at(&buf, 12)), (1, 2, 3));
        assert_eq!(f64_at(&buf, 24), 12.5);
        let (rtc_x, rtc_y) = (f64_at(&buf, 32), f64_at(&buf, 40));
        assert!((rtc_x - 7.5).abs() < 1e-9 && (rtc_y - 11.25).abs() < 1e-9);
        assert_eq!(f64_at(&buf, ROOMS_HEADER_BYTES), 12.5);
        assert!(f64_at(&buf, ROOMS_HEADER_BYTES + 16).is_nan());
        let meta_off = ROOMS_HEADER_BYTES + 32;
        assert_eq!((i32_at(&buf, meta_off), i32_at(&buf, meta_off + 8), i32_at(&buf, meta_off + 12)), (7, 8, -1));
    }
}
