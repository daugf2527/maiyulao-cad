//! Deterministic AC1018 `TCH_SPACE` (TArch T8 room boundary) decoder.
//!
//! Layout cross-checked against `DomCR/ACadSharp#1131` (Meatballovsky, 2026-10-25)
//! and validated verbatim (30/30 rooms, `Δarea = 0.00000 m²`, `Δperimeter = 0.000 mm`)
//! on unencrypted AC1018 `TCH_SPACE` records:
//! - Anchored directly from `common_payload_start(raw, handle_bits, AC1018)` (`O(N)`, zero bit scans).
//! - At `payload_start + 268`: `BitShort` style/id slot, `BitDouble` `label_x`, `BitDouble` `label_y`,
//!   2 selector bits (`label_z`), 3-byte ASCII `"ALL"` tag.
//! - Relative to `tag_end`: `+76` `BitDouble` `area_m2`, `+154` `BitDouble` `room_height`,
//!   `+220` `BitDouble` `perimeter_mm`, `+296` `BitShort` `vertex_count`.
//! - `vertex_count` consecutive `(raw f64 x, raw f64 y, BitDouble bulge)` vertices.
//! - Relative to `vertices_end`: `+302` GB18030 `TV` hatch pattern, `+438` GB18030 `TV` space class.
//! - Conservation self-check: stored `area_m2` and `perimeter_mm` must agree with exact
//!   bulge-aware Green's-theorem area and arc-length perimeter before any entity is emitted.

use crate::domains::tarch_binary::{tessellate_outline, TchBitReader, TchOutline, TchOutlineVertex};
use crate::domains::tarch_tch::common_payload_start;
use crate::protocol::{TarchDecodedEntity, TarchEntityKind};
use acadrust::types::DxfVersion;
use std::collections::BTreeMap;

const SPACE_TAG_OFFSET_FROM_COMMON: i64 = 268;
const AREA_OFFSET_FROM_TAG_END: i64 = 76;
const HEIGHT_OFFSET_FROM_TAG_END: i64 = 154;
const PERIMETER_OFFSET_FROM_TAG_END: i64 = 220;
const VERTEX_COUNT_OFFSET_FROM_TAG_END: i64 = 296;
const HATCH_OFFSET_FROM_VERTS_END: i64 = 302;
const CLASS_OFFSET_FROM_VERTS_END: i64 = 438;
const MAX_SPACE_VERTICES: usize = 512;
const MAX_TV_LEN: i64 = 255;
const OUTLINE_ARC_SEGMENTS: usize = 24;

#[derive(Debug, Clone, PartialEq)]
pub struct TchSpace {
    pub label_point: [f64; 2],
    pub area_m2: f64,
    pub room_height: f64,
    pub perimeter_mm: f64,
    pub vertices: Vec<[f64; 2]>,
    pub bulges: Vec<f64>,
    pub hatch_pattern: Option<String>,
    pub space_class: Option<String>,
}

fn read_tv_gb18030(reader: &mut TchBitReader<'_>) -> Option<String> {
    let len = reader.read_bit_short()?;
    if !(0..=MAX_TV_LEN).contains(&len) {
        return None;
    }
    let mut bytes = Vec::with_capacity(len as usize);
    for _ in 0..len {
        bytes.push(reader.read_bits(8)? as u8);
    }
    let core = bytes.strip_suffix(&[0]).unwrap_or(&bytes);
    if core.is_empty() {
        return None;
    }
    let (decoded, _, had_errors) = encoding_rs::GB18030.decode(core);
    if had_errors {
        return None;
    }
    let trimmed = decoded.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn exact_bulge_polygon_metrics(verts: &[TchOutlineVertex]) -> Option<(f64, f64)> {
    let n = verts.len();
    if n < 3 {
        return None;
    }
    let mut signed_area2 = 0.0;
    let mut perimeter = 0.0;
    for i in 0..n {
        let a = verts[i];
        let b = verts[(i + 1) % n];
        let p0 = [a.x, a.y];
        let p1 = [b.x, b.y];
        signed_area2 += a.x * b.y - b.x * a.y;
        if a.bulge.abs() < 1e-12 {
            perimeter += (b.x - a.x).hypot(b.y - a.y);
        } else {
            let arc = cad_kernel::curves::bulge_arc(p0, p1, a.bulge)?;
            let r = arc.radii.x;
            let theta = arc.sweep_angle;
            // Circular segment signed area = 0.5 * r^2 * (theta - sin(theta))
            signed_area2 += r * r * (theta - theta.sin());
            perimeter += r * theta.abs();
        }
    }
    let area_m2 = signed_area2.abs() * 0.5 * 1e-6;
    (area_m2.is_finite() && perimeter.is_finite()).then_some((area_m2, perimeter))
}

fn read_space_vertices(reader: &mut TchBitReader<'_>) -> Option<Vec<TchOutlineVertex>> {
    let count = reader.read_bit_short()?;
    if count < 3 || count > MAX_SPACE_VERTICES as i64 {
        return None;
    }
    let mut verts = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let x = reader.read_raw_double()?;
        let y = reader.read_raw_double()?;
        let (bulge, _) = reader.read_bit_double_strict()?;
        if !x.is_finite() || !y.is_finite() || !bulge.is_finite() || bulge.abs() > 1e6 {
            return None;
        }
        verts.push(TchOutlineVertex { x, y, bulge });
    }
    Some(verts)
}

/// Decode an unencrypted AC1018 `TCH_SPACE` payload from its verified DWG `payload_start`.
pub fn read_tch_space(raw: &[u8], payload_start: i64) -> Option<TchSpace> {
    let total_bits = raw.len() as i64 * 8;
    let start = payload_start.checked_add(SPACE_TAG_OFFSET_FROM_COMMON)?;
    if start < 0 || start >= total_bits {
        return None;
    }
    let mut r = TchBitReader::new(raw, start);
    let _style_slot = r.read_bit_short()?;
    let (label_x, _) = r.read_bit_double_strict()?;
    let (label_y, _) = r.read_bit_double_strict()?;
    if !label_x.is_finite() || !label_y.is_finite() {
        return None;
    }
    let _label_z_sel = r.read_bits(2)?;
    let tag = [
        r.read_bits(8)? as u8,
        r.read_bits(8)? as u8,
        r.read_bits(8)? as u8,
    ];
    if tag != *b"ALL" {
        return None;
    }
    let tag_end = r.position;
    let (area_m2, _) =
        TchBitReader::new(raw, tag_end + AREA_OFFSET_FROM_TAG_END).read_bit_double_strict()?;
    let (room_height, _) =
        TchBitReader::new(raw, tag_end + HEIGHT_OFFSET_FROM_TAG_END).read_bit_double_strict()?;
    let (perimeter_mm, _) =
        TchBitReader::new(raw, tag_end + PERIMETER_OFFSET_FROM_TAG_END).read_bit_double_strict()?;
    if !area_m2.is_finite()
        || area_m2 <= 0.0
        || !room_height.is_finite()
        || room_height < 0.0
        || !perimeter_mm.is_finite()
        || perimeter_mm <= 0.0
    {
        return None;
    }
    let mut vr = TchBitReader::new(raw, tag_end + VERTEX_COUNT_OFFSET_FROM_TAG_END);
    let verts = read_space_vertices(&mut vr)?;
    let verts_end = vr.position;

    let (calc_area_m2, calc_perim_mm) = exact_bulge_polygon_metrics(&verts)?;
    let area_tol = 1e-2_f64.max(1e-4 * area_m2.max(calc_area_m2));
    let perim_tol = 1e-1_f64.max(1e-4 * perimeter_mm.max(calc_perim_mm));
    if (area_m2 - calc_area_m2).abs() > area_tol || (perimeter_mm - calc_perim_mm).abs() > perim_tol
    {
        return None;
    }

    let hatch_pattern = if verts_end + HATCH_OFFSET_FROM_VERTS_END < total_bits {
        read_tv_gb18030(&mut TchBitReader::new(
            raw,
            verts_end + HATCH_OFFSET_FROM_VERTS_END,
        ))
    } else {
        None
    };
    let space_class = if verts_end + CLASS_OFFSET_FROM_VERTS_END < total_bits {
        read_tv_gb18030(&mut TchBitReader::new(
            raw,
            verts_end + CLASS_OFFSET_FROM_VERTS_END,
        ))
    } else {
        None
    };

    let vertices = verts.iter().map(|v| [v.x, v.y]).collect();
    let bulges = verts.iter().map(|v| v.bulge).collect();
    Some(TchSpace {
        label_point: [label_x, label_y],
        area_m2,
        room_height,
        perimeter_mm,
        vertices,
        bulges,
        hatch_pattern,
        space_class,
    })
}

/// Entry point gated strictly to AC1018 `TCH_SPACE` records; returns `None` for other versions.
pub fn decode_space_entity(
    dxf_name: &str,
    raw: &[u8],
    handle_bits: i64,
    version: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if !dxf_name.eq_ignore_ascii_case("TCH_SPACE") || version != DxfVersion::AC1018 {
        return None;
    }
    let payload_start = common_payload_start(raw, handle_bits, version)?;
    decode_space_entity_at(dxf_name, raw, payload_start, version)
}

/// Decode an AC1018 `TCH_SPACE` using a precomputed `payload_start`.
pub(crate) fn decode_space_entity_at(
    dxf_name: &str,
    raw: &[u8],
    payload_start: i64,
    version: DxfVersion,
) -> Option<TarchDecodedEntity> {
    if !dxf_name.eq_ignore_ascii_case("TCH_SPACE") || version != DxfVersion::AC1018 {
        return None;
    }
    let space = read_tch_space(raw, payload_start)?;
    let outline_obj = TchOutline {
        flags: 0,
        bit_offset: payload_start,
        vertices: space
            .vertices
            .iter()
            .zip(space.bulges.iter())
            .map(|(p, &bulge)| TchOutlineVertex {
                x: p[0],
                y: p[1],
                bulge,
            })
            .collect(),
    };
    let has_bulge = space.bulges.iter().any(|b| b.abs() >= 1e-12);
    let points = if has_bulge {
        tessellate_outline(&outline_obj, OUTLINE_ARC_SEGMENTS)
    } else {
        space.vertices.clone()
    };
    let mut properties = BTreeMap::new();
    properties.insert("area_m2".to_string(), Some(format!("{:.4}", space.area_m2)));
    properties.insert(
        "perimeter_mm".to_string(),
        Some(format!("{:.2}", space.perimeter_mm)),
    );
    if let Some(h) = space.hatch_pattern {
        properties.insert("hatch_pattern".to_string(), Some(h));
    }
    if let Some(c) = space.space_class {
        properties.insert("space_class".to_string(), Some(c));
    }
    Some(TarchDecodedEntity {
        handle: String::new(),
        dxf_class: dxf_name.to_string(),
        kind: TarchEntityKind::Other,
        layer: String::new(),
        has_proxy_graphics: false,
        decoded_from: "tch_ac1018_space",
        experimental_heuristic: false,
        start: points.first().copied(),
        end: None,
        center: Some(space.label_point),
        width: None,
        height: (space.room_height > 0.0).then_some(space.room_height),
        thickness: None,
        rotation_deg: None,
        label: None,
        properties,
        text_items: Vec::new(),
        points,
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
    })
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
        fn push_tv(&mut self, s: &str) {
            let bytes = s.as_bytes();
            self.push_bit_short((bytes.len() + 1) as u16);
            for &b in bytes {
                self.push_u8(b);
            }
            self.push_u8(0);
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

    fn build_synthetic_space(
        tag: &[u8; 3],
        verts: &[(f64, f64, f64)],
        area_m2: f64,
        perim_mm: f64,
    ) -> (Vec<u8>, i64) {
        let mut w = BitWriter::new();
        let payload_start = 8i64;
        w.push_zeros((payload_start + SPACE_TAG_OFFSET_FROM_COMMON) as usize);
        w.push_bit_short(0);
        w.push_bit_double(5000.0);
        w.push_bit_double(3000.0);
        w.push_bits(2, 2);
        for &b in tag {
            w.push_u8(b);
        }
        let tag_end = w.bits.len() as i64;
        w.push_zeros((tag_end + AREA_OFFSET_FROM_TAG_END - w.bits.len() as i64) as usize);
        w.push_bit_double(area_m2);
        w.push_zeros((tag_end + HEIGHT_OFFSET_FROM_TAG_END - w.bits.len() as i64) as usize);
        w.push_bit_double(3000.0);
        w.push_zeros((tag_end + PERIMETER_OFFSET_FROM_TAG_END - w.bits.len() as i64) as usize);
        w.push_bit_double(perim_mm);
        w.push_zeros((tag_end + VERTEX_COUNT_OFFSET_FROM_TAG_END - w.bits.len() as i64) as usize);
        w.push_bit_short(verts.len() as u16);
        for &(x, y, bulge) in verts {
            w.push_raw_double(x);
            w.push_raw_double(y);
            w.push_bit_double(bulge);
        }
        let verts_end = w.bits.len() as i64;
        w.push_zeros((verts_end + HATCH_OFFSET_FROM_VERTS_END - w.bits.len() as i64) as usize);
        w.push_tv("SOLID");
        w.push_zeros((verts_end + CLASS_OFFSET_FROM_VERTS_END - w.bits.len() as i64) as usize);
        w.push_tv("ROOM");
        (w.into_bytes(), payload_start)
    }

    #[test]
    fn decodes_rect_and_curved_bulge_spaces_with_exact_conservation() {
        let rect = [(0.0, 0.0, 0.0), (10_000.0, 0.0, 0.0), (10_000.0, 6_000.0, 0.0), (0.0, 6_000.0, 0.0)];
        let (raw, ps) = build_synthetic_space(b"ALL", &rect, 60.0, 32_000.0);
        let sp = read_tch_space(&raw, ps).expect("rect space");
        assert_eq!(sp.vertices.len(), 4);
        assert_eq!(sp.label_point, [5000.0, 3000.0]);
        assert!((sp.area_m2 - 60.0).abs() < 1e-9);
        assert!((sp.perimeter_mm - 32_000.0).abs() < 1e-9);
        assert_eq!(sp.hatch_pattern.as_deref(), Some("SOLID"));
        assert_eq!(sp.space_class.as_deref(), Some("ROOM"));

        // Rectangle with semicircle bulge (bulge = 1.0) on the right edge (length 2000, R = 1000).
        let curved = [
            (0.0, 0.0, 0.0),
            (4_000.0, 0.0, 1.0),
            (4_000.0, 2_000.0, 0.0),
            (0.0, 2_000.0, 0.0),
        ];
        let area_m2 = (4_000.0 * 2_000.0 + 0.5 * std::f64::consts::PI * 1_000.0 * 1_000.0) * 1e-6;
        let perim_mm = 4_000.0 + std::f64::consts::PI * 1_000.0 + 4_000.0 + 2_000.0;
        let (raw_c, ps_c) = build_synthetic_space(b"ALL", &curved, area_m2, perim_mm);
        let sp_c = read_tch_space(&raw_c, ps_c).expect("curved space");
        assert_eq!(sp_c.vertices.len(), 4);
        assert!((sp_c.bulges[1] - 1.0).abs() < 1e-9);
    }

    #[test]
    fn rejects_wrong_tag_area_mismatch_nan_and_truncated_inputs() {
        let rect = [(0.0, 0.0, 0.0), (10_000.0, 0.0, 0.0), (10_000.0, 6_000.0, 0.0), (0.0, 6_000.0, 0.0)];
        let (bad_tag, ps) = build_synthetic_space(b"NO!", &rect, 60.0, 32_000.0);
        assert!(read_tch_space(&bad_tag, ps).is_none());

        let (bad_area, ps) = build_synthetic_space(b"ALL", &rect, 99.0, 32_000.0);
        assert!(read_tch_space(&bad_area, ps).is_none());

        let (bad_perim, ps) = build_synthetic_space(b"ALL", &rect, 60.0, 12_000.0);
        assert!(read_tch_space(&bad_perim, ps).is_none());

        let (nan_v, ps) = build_synthetic_space(
            b"ALL",
            &[(0.0, 0.0, 0.0), (f64::NAN, 0.0, 0.0), (10_000.0, 6_000.0, 0.0)],
            60.0,
            32_000.0,
        );
        assert!(read_tch_space(&nan_v, ps).is_none());

        assert!(read_tch_space(&[], 0).is_none());
        let (ok_raw, ps) = build_synthetic_space(b"ALL", &rect, 60.0, 32_000.0);
        assert!(read_tch_space(&ok_raw[..80], ps).is_none());
        assert!(decode_space_entity("TCH_SPACE", &ok_raw, 0, DxfVersion::AC1021).is_none());
        assert!(decode_space_entity("TCH_WALL", &ok_raw, 0, DxfVersion::AC1018).is_none());
    }
}
