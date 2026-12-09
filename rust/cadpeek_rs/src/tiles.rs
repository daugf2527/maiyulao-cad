//! Pure-Rust GeoData extractor, coordinate projection engine, R*-tree spatial indexer,
//! `rayon` multi-core Slippy/Deep-Zoom tile pyramid generator & Leaflet previewer.
//!
//! Zero C/C++ GIS dependencies (no PROJ/GDAL/GEOS):
//! - Native `AcDbGeoData` extraction via `acadrust::objects::ObjectType::GeoData` + ASCII DXF fallback
//! - Pure-Rust projections: EPSG:3857 Web Mercator, EPSG:4326/4490 geographic degrees,
//!   EPSG:4513..4554 CGCS2000 3-degree & 4491..4512 6-degree Gauss-Kruger,
//!   EPSG:2327..2390 Xian80, EPSG:21413..21483 Beijing54, EPSG:32601..32760 UTM,
//!   EPSG:27700 British National Grid (OSGB36 + 7-param Helmert), EPSG:3301 Estonia L-EST97 (LCC 2SP)
//! - `rstar 0.14` R*-Tree spatial index + `rayon` parallel tile rasterization via `tiny-skia` + `fontdue`
//! - Outputs `{out_dir}/{z}/{x}/{y}.{png|jpg}`, `{out_dir}/tilemap.json`, and `{out_dir}/index.html`

use crate::ctb::{parse_ctb_file, CtbMap};
use crate::fidelity_ext::{collect_mesh_wireframe_edges, extract_proxy_fallback};
use crate::hatch_table::{
    build_var_width_quads, extract_mtext_inline_aci, fit_table_cell_lines,
    generate_hatch_pattern_segments, MergedTableLayout,
};
use crate::render::{
    append_bulge_arc, build_linetype_tables, build_text_style_font_map, cached_shx_registry,
    effective_text_rot, elems_to_dash_vec, is_renderable_ps_viewport, load_cached_doc,
    load_font_bytes, name_fallback_dash_px, transparency_to_alpha_u8,
    viewport_model_to_paper_mat, Mat2D, PaletteLut, ThemeMode,
};
use crate::shx_font::ShxFontRegistry;
use crate::{
    build_layer_states, build_text_style_map, cad_text_has_underline, compute_block_bboxes,
    compute_smart_bbox_rs, decode_cad_text_rs, decode_cad_text_with_font_rs, detect_ucs_deg,
    entity_bbox_rotated_indexed, entity_is_visible, entity_raw_bbox_2d, eval_spline_2d,
    format_dim_override_text, is_finite_box, ocs_xy, parse_mtext_leading_hw, resolve_active_layout,
    resolve_insert_xclip_wcs_indexed, resolve_style_wf_h, resolve_table_cell_text, rot_xy,
    strip_mtext_formatting, strip_mtext_formatting_with_font, text_anchor_ocs, LayerState, XClipMap,
};
use acadrust::entities::attribute_definition::{
    HorizontalAlignment as AttHAlign, VerticalAlignment as AttVAlign,
};
use acadrust::entities::hatch::{BoundaryEdge, HatchStyleType};
use acadrust::entities::mtext::AttachmentPoint;
use acadrust::entities::text::{TextHorizontalAlignment, TextVerticalAlignment};
use acadrust::entities::AttributeEntity;
use acadrust::objects::ObjectType;
use acadrust::{CadDocument, Color, EntityType, Handle, LineWeight};
use fontdue::{Font, FontSettings, Metrics};
use jpeg_encoder::{ColorType, Encoder};
use rayon::prelude::*;
use regex::Regex;
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI, TAU};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;
use tiny_skia::{
    Color as SkColor, FillRule, LineCap, LineJoin, Mask, Paint, PathBuilder, Pixmap, Stroke,
    StrokeDash, Transform,
};

const EARTH_RADIUS_M: f64 = 6_378_137.0;
const EARTH_HALF_CIRC_M: f64 = PI * EARTH_RADIUS_M;
const MAX_MERCATOR_LAT: f64 = 85.0511287798066;
const MAX_TILES_HARD_CAP: usize = 4096;

static TILE_FONT_CACHE: OnceLock<Mutex<HashMap<String, Arc<Font>>>> = OnceLock::new();

fn load_tile_font(font_path: Option<&str>) -> Option<Arc<Font>> {
    let key = font_path.unwrap_or("__default__").to_string();
    let cache = TILE_FONT_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(g) = cache.lock() {
        if let Some(f) = g.get(&key) {
            return Some(Arc::clone(f));
        }
    }
    let (bytes, idx) = load_font_bytes(font_path)?;
    let font = Font::from_bytes(
        bytes.as_slice(),
        FontSettings {
            collection_index: idx,
            scale: 40.0,
            ..FontSettings::default()
        },
    )
    .or_else(|_| {
        Font::from_bytes(
            bytes.as_slice(),
            FontSettings {
                collection_index: 0,
                scale: 40.0,
                ..FontSettings::default()
            },
        )
    })
    .ok()?;
    let arc = Arc::new(font);
    if let Ok(mut g) = cache.lock() {
        g.insert(key, Arc::clone(&arc));
    }
    Some(arc)
}

// ---------------------------------------------------------------------------
// 1. Native AcDbGeoData Extractor + ASCII DXF Fallback
// ---------------------------------------------------------------------------

#[derive(Serialize, Clone, Debug)]
pub struct GeoDataInfo {
    pub epsg: Option<u32>,
    pub crs_name: Option<String>,
    pub crs_xml_snippet: Option<String>,
    pub design_point: [f64; 3],
    pub reference_point: [f64; 3],
    pub north_direction: [f64; 2],
    pub scale_factor: f64,
    pub is_geographic_deg: bool,
    pub source: &'static str,
}

#[derive(Clone, Debug, Default)]
struct RawGeoFields {
    coordinate_type: i16,
    design_point: [f64; 3],
    reference_point: [f64; 3],
    north_direction: [f64; 2],
    scale_factor: f64,
    definition: String,
    geo_rss_tag: String,
}

/// Extract EPSG code, CRS name, and geographic-degree flag from MapGuide XML or WKT string.
pub fn parse_crs_from_definition(raw_def: &str) -> (Option<u32>, Option<String>, bool) {
    let def = raw_def.replace("^J", "\n");
    let trimmed = def.trim();
    if trimmed.is_empty() {
        return (None, None, false);
    }

    // 1. CRS Name
    let crs_name = [
        r#"(?i)<(?:Projected|Geographic)CoordinateSystem[^>]*\bid="([^"]+)""#,
        r#"(?i)<(?:Projected|Geographic)CRS[^>]*\bid="([^"]+)""#,
        r#"(?i)<Name>\s*([^<\r\n]+?)\s*</Name>"#,
        r#"(?i)(?:PROJCS|GEOGCS)\s*\[\s*"([^"]+)""#,
    ]
    .iter()
    .find_map(|pat| {
        Regex::new(pat)
            .ok()
            .and_then(|re| re.captures(trimmed))
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().trim().to_string())
            .filter(|s| !s.is_empty())
    });

    // 2. EPSG Code (prioritize CoordinateSystem alias / AuthorityCode over Datum/Ellipsoid aliases)
    let mut epsg: Option<u32> = None;

    let priority_patterns = [
        r#"(?i)<Alias[^>]*\bid="([0-9]{4,5})"[^>]*\btype="CoordinateSystem""#,
        r#"(?i)<Alias[^>]*\btype="CoordinateSystem"[^>]*\bid="([0-9]{4,5})""#,
        r#"(?i)<AuthorityCode>\s*([0-9]{4,5})\s*</AuthorityCode>"#,
        r#"(?i)<(?:Projected|Geographic)CRS[^>]*>[\s\S]{0,400}?([0-9]{4,5})"#,
    ];
    for pat in priority_patterns {
        if let Ok(re) = Regex::new(pat) {
            if let Some(cap) = re.captures(trimmed) {
                if let Some(code) = cap.get(1).and_then(|m| m.as_str().parse::<u32>().ok()) {
                    epsg = Some(code);
                    break;
                }
            }
        }
    }

    // WKT outer AUTHORITY["EPSG","xxxx"] (last match in WKT is the top-level CRS authority)
    if epsg.is_none() {
        if let Ok(re) = Regex::new(r#"(?i)AUTHORITY\s*\[\s*"EPSG"\s*,\s*"([0-9]{4,5})"\s*\]"#) {
            for cap in re.captures_iter(trimmed) {
                if let Some(code) = cap.get(1).and_then(|m| m.as_str().parse::<u32>().ok()) {
                    epsg = Some(code);
                }
            }
        }
    }

    // Generic EPSG[^0-9]*([0-9]{4,5}) (bounded <=16 non-digit chars so MapGuide <Namespace>EPSG Code</Namespace> never bleeds into Datum/Ellipsoid)
    if epsg.is_none() {
        if let Ok(re) = Regex::new(r"(?i)EPSG[^0-9A-Za-z<]{0,16}([0-9]{4,5})") {
            if let Some(cap) = re.captures(trimmed) {
                if let Some(code) = cap.get(1).and_then(|m| m.as_str().parse::<u32>().ok()) {
                    epsg = Some(code);
                }
            }
        }
    }

    let is_geo_deg = matches!(epsg, Some(4326 | 4490 | 4269 | 4258 | 4610 | 4214))
        || (trimmed.contains("<GeographicCoordinateSystem")
            && !trimmed.contains("<ProjectedCoordinateSystem"))
        || (trimmed.contains("<GeographicCRS") && !trimmed.contains("<ProjectedCRS"))
        || (trimmed.starts_with("GEOGCS[") && !trimmed.contains("PROJCS["));

    (epsg, crs_name, is_geo_deg)
}

fn parse_georss_point(tag: &str) -> Option<(f64, f64)> {
    let re = Regex::new(r"<georss:point>\s*([-+]?\d+(?:\.\d+)?)\s+([-+]?\d+(?:\.\d+)?)\s*</georss:point>").ok()?;
    let cap = re.captures(tag)?;
    let lat: f64 = cap.get(1)?.as_str().parse().ok()?;
    let lon: f64 = cap.get(2)?.as_str().parse().ok()?;
    if lat.is_finite() && lon.is_finite() && (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon) {
        Some((lon, lat))
    } else {
        None
    }
}

fn build_geodata_info(raw: RawGeoFields, source: &'static str) -> GeoDataInfo {
    let (epsg, crs_name, mut is_geographic_deg) = parse_crs_from_definition(&raw.definition);
    if raw.coordinate_type == 3 {
        is_geographic_deg = true;
    }
    let clean_snippet = {
        let collapsed: String = raw
            .definition
            .replace("^J", " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if collapsed.is_empty() {
            None
        } else {
            let snip: String = collapsed.chars().take(240).collect();
            Some(snip)
        }
    };
    let nx = raw.north_direction[0];
    let ny = raw.north_direction[1];
    let north = if nx.is_finite() && ny.is_finite() && nx.hypot(ny) > 1e-9 {
        [nx, ny]
    } else {
        [0.0, 1.0]
    };
    let scale = if raw.scale_factor.is_finite() && raw.scale_factor > 0.0 {
        raw.scale_factor
    } else {
        1.0
    };
    GeoDataInfo {
        epsg,
        crs_name,
        crs_xml_snippet: clean_snippet,
        design_point: raw.design_point,
        reference_point: raw.reference_point,
        north_direction: north,
        scale_factor: scale,
        is_geographic_deg,
        source,
    }
}

fn scan_dxf_geodata_reader<R: BufRead>(reader: R) -> Option<RawGeoFields> {
    let mut lines = reader.lines();
    let mut in_geodata = false;
    let mut found = false;
    let mut version: i32 = 2;
    let mut fields = RawGeoFields {
        north_direction: [0.0, 1.0],
        scale_factor: 1.0,
        ..Default::default()
    };

    while let Some(Ok(code_line)) = lines.next() {
        let code = code_line.trim();
        let Some(Ok(val_line)) = lines.next() else {
            break;
        };
        let val = val_line.trim_end_matches(&['\r', '\n'][..]);
        if code == "0" {
            if in_geodata {
                break;
            }
            if val.trim().eq_ignore_ascii_case("GEODATA") {
                in_geodata = true;
                found = true;
                continue;
            }
            continue;
        }
        if !in_geodata {
            continue;
        }
        let vtrim = val.trim();
        match code {
            "90" => version = vtrim.parse().unwrap_or(version),
            "70" => fields.coordinate_type = vtrim.parse().unwrap_or(fields.coordinate_type),
            "10" => fields.design_point[0] = vtrim.parse().unwrap_or(fields.design_point[0]),
            "20" => fields.design_point[1] = vtrim.parse().unwrap_or(fields.design_point[1]),
            "30" => fields.design_point[2] = vtrim.parse().unwrap_or(fields.design_point[2]),
            "11" => fields.reference_point[0] = vtrim.parse().unwrap_or(fields.reference_point[0]),
            "21" => fields.reference_point[1] = vtrim.parse().unwrap_or(fields.reference_point[1]),
            "31" => fields.reference_point[2] = vtrim.parse().unwrap_or(fields.reference_point[2]),
            "12" => fields.north_direction[0] = vtrim.parse().unwrap_or(fields.north_direction[0]),
            "22" => fields.north_direction[1] = vtrim.parse().unwrap_or(fields.north_direction[1]),
            "40" => fields.scale_factor = vtrim.parse().unwrap_or(fields.scale_factor),
            "301" => fields.definition.push_str(val),
            "303" => {
                if version != 1 || val.contains('<') || fields.definition.contains('<') {
                    fields.definition.push_str(val);
                } else if fields.definition.is_empty() {
                    fields.definition.push_str(val);
                }
            }
            "304" => {
                if fields.definition.is_empty() {
                    fields.definition.push_str(val);
                }
            }
            "302" => fields.geo_rss_tag = vtrim.to_string(),
            _ => {}
        }
    }

    if found {
        Some(fields)
    } else {
        None
    }
}

fn scan_dxf_geodata_file(path: &Path) -> Option<RawGeoFields> {
    let mut f = File::open(path).ok()?;
    let mut head = [0u8; 6];
    let n = f.read(&mut head).ok()?;
    // Skip binary DWG files (AC10xx)
    if n >= 4 && &head[..4] == b"AC10" {
        return None;
    }
    drop(f);
    let file = File::open(path).ok()?;
    scan_dxf_geodata_reader(BufReader::new(file))
}

/// Extract `AcDbGeoData` metadata natively from `CadDocument` (`ObjectType::GeoData`),
/// falling back to a direct ASCII DXF group-code scan on `raw_path` when needed.
pub fn extract_geodata_rs(doc: &CadDocument, raw_path: Option<&Path>) -> Option<GeoDataInfo> {
    let mut best_obj: Option<(&acadrust::objects::GeoData, usize)> = None;
    for obj in doc.objects.values() {
        if let ObjectType::GeoData(g) = obj {
            let score = (!g.coordinate_system_definition.is_empty()) as usize * 4
                + (!g.coordinate_system_wkt.is_empty()) as usize * 2
                + (!g.geo_rss_tag.is_empty()) as usize
                + ((g.reference_point.x != 0.0 || g.reference_point.y != 0.0) as usize);
            if best_obj.map(|(_, s)| score > s).unwrap_or(true) {
                best_obj = Some((g, score));
            }
        }
    }

    if let Some((g, score)) = best_obj {
        let def = if !g.coordinate_system_definition.is_empty() {
            g.coordinate_system_definition.clone()
        } else if !g.coordinate_system_wkt.is_empty() {
            g.coordinate_system_wkt.clone()
        } else {
            g.coordinate_system_datum.clone()
        };
        if score > 0 || !def.is_empty() {
            return Some(build_geodata_info(
                RawGeoFields {
                    coordinate_type: g.coordinate_type,
                    design_point: [g.design_point.x, g.design_point.y, g.design_point.z],
                    reference_point: [g.reference_point.x, g.reference_point.y, g.reference_point.z],
                    north_direction: [g.north_direction.x, g.north_direction.y],
                    scale_factor: g.horizontal_unit_scale,
                    definition: def,
                    geo_rss_tag: g.geo_rss_tag.clone(),
                },
                "acadrust_geodata",
            ));
        }
    }

    if let Some(p) = raw_path {
        if let Some(raw) = scan_dxf_geodata_file(p) {
            return Some(build_geodata_info(raw, "dxf_raw_scan"));
        }
    }

    None
}

// ---------------------------------------------------------------------------
// 2. Pure-Rust Coordinate Projections (WGS84 / Web Mercator / TM / LCC / BNG)
// ---------------------------------------------------------------------------

/// Convert WGS84 `(lon, lat)` degrees to Web Mercator `EPSG:3857` `(mx, my)` meters.
#[inline]
pub fn lonlat_to_mercator(lon: f64, lat: f64) -> (f64, f64) {
    let clamped_lat = lat.clamp(-MAX_MERCATOR_LAT, MAX_MERCATOR_LAT);
    let mx = EARTH_RADIUS_M * lon.to_radians();
    let my = EARTH_RADIUS_M * (FRAC_PI_4 + clamped_lat.to_radians() * 0.5).tan().ln();
    (mx, my)
}

/// Convert Web Mercator `EPSG:3857` `(mx, my)` meters to WGS84 `(lon, lat)` degrees.
#[inline]
pub fn mercator_to_lonlat(mx: f64, my: f64) -> (f64, f64) {
    let lon = (mx / EARTH_RADIUS_M).to_degrees();
    let lat = (2.0 * (my / EARTH_RADIUS_M).exp().atan() - FRAC_PI_2).to_degrees();
    (lon, lat)
}

/// Convert WGS84 `(lon, lat)` degrees to Slippy Map XYZ tile `(tx, ty)` at `zoom`.
#[inline]
pub fn wgs84_to_tile_xy(lon: f64, lat: f64, zoom: u32) -> (u32, u32) {
    let z = zoom.min(28);
    let n = (1u64 << z) as f64;
    let max_idx = (1u64 << z).saturating_sub(1);
    let clamped_lat = lat.clamp(-MAX_MERCATOR_LAT, MAX_MERCATOR_LAT);
    let lat_rad = clamped_lat.to_radians();
    let x_f = ((lon + 180.0) / 360.0) * n;
    let y_f = (1.0 - (lat_rad.tan() + 1.0 / lat_rad.cos()).ln() / PI) * 0.5 * n;
    let tx = (x_f.floor() as i64).clamp(0, max_idx as i64) as u32;
    let ty = (y_f.floor() as i64).clamp(0, max_idx as i64) as u32;
    (tx, ty)
}

/// Return Web Mercator `EPSG:3857` bounds `(xmin, ymin, xmax, ymax)` in meters for Slippy tile `(z, x, y)`.
#[inline]
pub fn tile_bounds_mercator(z: u32, x: u32, y: u32) -> (f64, f64, f64, f64) {
    let n = (1u64 << z.min(28)) as f64;
    let tile_span = (2.0 * EARTH_HALF_CIRC_M) / n;
    let xmin = -EARTH_HALF_CIRC_M + (x as f64) * tile_span;
    let xmax = xmin + tile_span;
    let ymax = EARTH_HALF_CIRC_M - (y as f64) * tile_span;
    let ymin = ymax - tile_span;
    (xmin, ymin, xmax, ymax)
}

/// Auto-detect geographic degree coordinates (e.g. `cgcs2000_multipolygon.dxf`) when `AcDbGeoData` is absent.
pub fn detect_geographic_deg_bbox(bbox: (f64, f64, f64, f64)) -> bool {
    let (xmin, ymin, xmax, ymax) = bbox;
    if !is_finite_box(bbox) {
        return false;
    }
    let span_x = (xmax - xmin).abs();
    let span_y = (ymax - ymin).abs();
    xmin >= -180.0
        && xmax <= 180.0
        && ymin >= -90.0
        && ymax <= 90.0
        && span_x > 1e-7
        && span_y > 1e-7
        && span_x < 2.0
        && span_y < 2.0
        // Reject tiny origin-centered architectural parts like [0..1.5, 0..1.2]
        && (xmin.abs() > 2.0 || ymin.abs() > 2.0)
}

#[derive(Clone, Copy, Debug)]
struct TmParams {
    a: f64,
    f: f64,
    lon0_deg: f64,
    lat0_deg: f64,
    k0: f64,
    fe: f64,
    fn_: f64,
}

impl TmParams {
    #[inline]
    fn meridional_arc(&self, phi: f64) -> f64 {
        let e2 = 2.0 * self.f - self.f * self.f;
        let e4 = e2 * e2;
        let e6 = e4 * e2;
        let c0 = 1.0 - e2 / 4.0 - 3.0 * e4 / 64.0 - 5.0 * e6 / 256.0;
        let c2 = 3.0 * e2 / 8.0 + 3.0 * e4 / 32.0 + 45.0 * e6 / 1024.0;
        let c4 = 15.0 * e4 / 256.0 + 45.0 * e6 / 1024.0;
        let c6 = 35.0 * e6 / 3072.0;
        self.a * (c0 * phi - c2 * (2.0 * phi).sin() + c4 * (4.0 * phi).sin() - c6 * (6.0 * phi).sin())
    }

    fn inverse(&self, easting: f64, northing: f64) -> (f64, f64) {
        let e2 = 2.0 * self.f - self.f * self.f;
        let ep2 = e2 / (1.0 - e2);
        let sqrt_1_e2 = (1.0 - e2).sqrt();
        let e1 = (1.0 - sqrt_1_e2) / (1.0 + sqrt_1_e2);
        let e4 = e2 * e2;
        let e6 = e4 * e2;
        let c0 = 1.0 - e2 / 4.0 - 3.0 * e4 / 64.0 - 5.0 * e6 / 256.0;

        let m0 = self.meridional_arc(self.lat0_deg.to_radians());
        let m = m0 + (northing - self.fn_) / self.k0;
        let mu = m / (self.a * c0);

        let e1_2 = e1 * e1;
        let e1_3 = e1_2 * e1;
        let e1_4 = e1_2 * e1_2;
        let j1 = 1.5 * e1 - 27.0 * e1_3 / 32.0;
        let j2 = 21.0 * e1_2 / 16.0 - 55.0 * e1_4 / 32.0;
        let j3 = 151.0 * e1_3 / 96.0;
        let j4 = 1097.0 * e1_4 / 512.0;
        let phi1 = mu
            + j1 * (2.0 * mu).sin()
            + j2 * (4.0 * mu).sin()
            + j3 * (6.0 * mu).sin()
            + j4 * (8.0 * mu).sin();

        let sin_p = phi1.sin();
        let cos_p = phi1.cos().max(1e-12);
        let tan_p = sin_p / cos_p;
        let c1 = ep2 * cos_p * cos_p;
        let c1_2 = c1 * c1;
        let t1 = tan_p * tan_p;
        let t1_2 = t1 * t1;
        let denom = 1.0 - e2 * sin_p * sin_p;
        let n1 = self.a / denom.sqrt();
        let r1 = self.a * (1.0 - e2) / denom.powf(1.5);
        let d = (easting - self.fe) / (n1 * self.k0);
        let d2 = d * d;
        let d4 = d2 * d2;
        let d6 = d4 * d2;

        let lat_rad = phi1
            - (n1 * tan_p / r1)
                * (d2 * 0.5
                    - (5.0 + 3.0 * t1 + 10.0 * c1 - 4.0 * c1_2 - 9.0 * ep2) * d4 / 24.0
                    + (61.0 + 90.0 * t1 + 298.0 * c1 + 45.0 * t1_2 - 252.0 * ep2 - 3.0 * c1_2)
                        * d6
                        / 720.0);
        let lon_rad = self.lon0_deg.to_radians()
            + (d - (1.0 + 2.0 * t1 + c1) * d * d2 / 6.0
                + (5.0 - 2.0 * c1 + 28.0 * t1 - 3.0 * c1_2 + 8.0 * ep2 + 24.0 * t1_2) * d * d4
                    / 120.0)
                / cos_p;

        (lon_rad.to_degrees(), lat_rad.to_degrees())
    }

    fn forward(&self, lon_deg: f64, lat_deg: f64) -> (f64, f64) {
        let e2 = 2.0 * self.f - self.f * self.f;
        let ep2 = e2 / (1.0 - e2);
        let phi = lat_deg.to_radians();
        let lam = lon_deg.to_radians();
        let lam0 = self.lon0_deg.to_radians();

        let sin_p = phi.sin();
        let cos_p = phi.cos();
        let tan_p = phi.tan();
        let n_val = self.a / (1.0 - e2 * sin_p * sin_p).sqrt();
        let t = tan_p * tan_p;
        let c = ep2 * cos_p * cos_p;
        let a_p = cos_p * (lam - lam0);
        let a2 = a_p * a_p;
        let a4 = a2 * a2;
        let m = self.meridional_arc(phi);
        let m0 = self.meridional_arc(self.lat0_deg.to_radians());

        let easting = self.fe
            + self.k0
                * n_val
                * (a_p
                    + (1.0 - t + c) * a_p * a2 / 6.0
                    + (5.0 - 18.0 * t + t * t + 72.0 * c - 58.0 * ep2) * a_p * a4 / 120.0);
        let northing = self.fn_
            + self.k0
                * (m - m0
                    + n_val
                        * tan_p
                        * (a2 * 0.5
                            + (5.0 - t + 9.0 * c + 4.0 * c * c) * a4 / 24.0
                            + (61.0 - 58.0 * t + t * t + 600.0 * c - 330.0 * ep2) * a4 * a2
                                / 720.0));
        (easting, northing)
    }
}

#[derive(Clone, Copy, Debug)]
struct Lcc2SpParams {
    a: f64,
    f: f64,
    lon0_deg: f64,
    lat0_deg: f64,
    lat1_deg: f64,
    lat2_deg: f64,
    fe: f64,
    fn_: f64,
}

impl Lcc2SpParams {
    fn constants(&self) -> (f64, f64, f64, f64) {
        let e2 = 2.0 * self.f - self.f * self.f;
        let e = e2.sqrt();
        let m_fn = |phi: f64| phi.cos() / (1.0 - e2 * phi.sin().powi(2)).sqrt();
        let t_fn = |phi: f64| {
            let es = e * phi.sin();
            (FRAC_PI_4 - phi * 0.5).tan() / ((1.0 - es) / (1.0 + es)).powf(e * 0.5)
        };
        let p0 = self.lat0_deg.to_radians();
        let p1 = self.lat1_deg.to_radians();
        let p2 = self.lat2_deg.to_radians();
        let m1 = m_fn(p1);
        let m2 = m_fn(p2);
        let t0 = t_fn(p0);
        let t1 = t_fn(p1);
        let t2 = t_fn(p2);
        let n = (m1.ln() - m2.ln()) / (t1.ln() - t2.ln());
        let big_f = m1 / (n * t1.powf(n));
        let rho0 = self.a * big_f * t0.powf(n);
        (e, n, big_f, rho0)
    }

    fn inverse(&self, easting: f64, northing: f64) -> (f64, f64) {
        let (e, n, big_f, rho0) = self.constants();
        let dx = easting - self.fe;
        let dy = rho0 - (northing - self.fn_);
        let rho = n.signum() * dx.hypot(dy);
        let t_val = (rho / (self.a * big_f)).powf(1.0 / n);
        let theta = if n >= 0.0 {
            dx.atan2(dy)
        } else {
            (-dx).atan2(-dy)
        };
        let lon_rad = self.lon0_deg.to_radians() + theta / n;
        let mut phi = FRAC_PI_2 - 2.0 * t_val.atan();
        for _ in 0..8 {
            let es = e * phi.sin();
            phi = FRAC_PI_2 - 2.0 * (t_val * ((1.0 - es) / (1.0 + es)).powf(e * 0.5)).atan();
        }
        (lon_rad.to_degrees(), phi.to_degrees())
    }

    fn forward(&self, lon_deg: f64, lat_deg: f64) -> (f64, f64) {
        let (e, n, big_f, rho0) = self.constants();
        let phi = lat_deg.to_radians();
        let es = e * phi.sin();
        let t_val = (FRAC_PI_4 - phi * 0.5).tan() / ((1.0 - es) / (1.0 + es)).powf(e * 0.5);
        let rho = self.a * big_f * t_val.powf(n);
        let theta = n * (lon_deg.to_radians() - self.lon0_deg.to_radians());
        let easting = self.fe + rho * theta.sin();
        let northing = self.fn_ + rho0 - rho * theta.cos();
        (easting, northing)
    }
}

/// 7-parameter Helmert datum transform between Airy 1830 (OSGB36) and WGS84.
fn helmert_geodetic(
    lon_deg: f64,
    lat_deg: f64,
    src_a: f64,
    src_f: f64,
    dst_a: f64,
    dst_f: f64,
    forward_to_wgs84: bool,
) -> (f64, f64) {
    let sign = if forward_to_wgs84 { 1.0 } else { -1.0 };
    let dx = 446.448 * sign;
    let dy = -125.157 * sign;
    let dz = 542.060 * sign;
    let s = -20.4894e-6 * sign;
    let arcsec_to_rad = PI / (180.0 * 3600.0);
    let rx = 0.1502 * arcsec_to_rad * sign;
    let ry = 0.2470 * arcsec_to_rad * sign;
    let rz = 0.8421 * arcsec_to_rad * sign;

    let phi = lat_deg.to_radians();
    let lam = lon_deg.to_radians();
    let e2 = 2.0 * src_f - src_f * src_f;
    let nu = src_a / (1.0 - e2 * phi.sin().powi(2)).sqrt();
    let x1 = nu * phi.cos() * lam.cos();
    let y1 = nu * phi.cos() * lam.sin();
    let z1 = (1.0 - e2) * nu * phi.sin();

    let x2 = dx + (1.0 + s) * x1 - rz * y1 + ry * z1;
    let y2 = dy + rz * x1 + (1.0 + s) * y1 - rx * z1;
    let z2 = dz - ry * x1 + rx * y1 + (1.0 + s) * z1;

    let dst_e2 = 2.0 * dst_f - dst_f * dst_f;
    let p = x2.hypot(y2);
    let lam2 = y2.atan2(x2);
    let mut phi2 = z2.atan2(p * (1.0 - dst_e2));
    for _ in 0..6 {
        let nu2 = dst_a / (1.0 - dst_e2 * phi2.sin().powi(2)).sqrt();
        phi2 = (z2 + dst_e2 * nu2 * phi2.sin()).atan2(p);
    }
    (lam2.to_degrees(), phi2.to_degrees())
}

const GRS80_A: f64 = 6_378_137.0;
const GRS80_F: f64 = 1.0 / 298.257222101;
const WGS84_F: f64 = 1.0 / 298.257223563;
const AIRY30_A: f64 = 6_377_563.396;
const AIRY30_B: f64 = 6_356_256.909;
const AIRY30_F: f64 = (AIRY30_A - AIRY30_B) / AIRY30_A;
const KRASSOVSKY_A: f64 = 6_378_245.0;
const KRASSOVSKY_F: f64 = 1.0 / 298.3;
const XIAN80_A: f64 = 6_378_140.0;
const XIAN80_F: f64 = 1.0 / 298.257;

#[derive(Clone, Copy, Debug)]
enum CrsKind {
    GeographicDeg,
    WebMercator,
    Tm { params: TmParams, osgb36_helmert: bool },
    Lcc2Sp(Lcc2SpParams),
}

fn resolve_crs_kind(epsg: u32, sample_easting: Option<f64>) -> Option<CrsKind> {
    match epsg {
        4326 | 4490 | 4269 | 4258 | 4610 | 4214 => Some(CrsKind::GeographicDeg),
        3857 | 900913 => Some(CrsKind::WebMercator),
        // British National Grid (OSGB36)
        27700 => Some(CrsKind::Tm {
            params: TmParams {
                a: AIRY30_A,
                f: AIRY30_F,
                lon0_deg: -2.0,
                lat0_deg: 49.0,
                k0: 0.9996012717,
                fe: 400_000.0,
                fn_: -100_000.0,
            },
            osgb36_helmert: true,
        }),
        // Estonia L-EST97
        3301 => Some(CrsKind::Lcc2Sp(Lcc2SpParams {
            a: GRS80_A,
            f: GRS80_F,
            lon0_deg: 24.0,
            lat0_deg: 57.51755393055556,
            lat1_deg: 58.0,
            lat2_deg: 59.333333333333336,
            fe: 500_000.0,
            fn_: 6_375_000.0,
        })),
        // CGCS2000 3-degree Gauss-Kruger WITH zone prefix (zone 25..45 -> 75E..135E)
        4513..=4533 => {
            let zone = epsg - 4513 + 25;
            let lon0_deg = (zone as f64) * 3.0;
            let fe = match sample_easting {
                Some(x) if x < 1_000_000.0 => 500_000.0,
                _ => (zone as f64) * 1_000_000.0 + 500_000.0,
            };
            Some(CrsKind::Tm {
                params: TmParams {
                    a: GRS80_A,
                    f: GRS80_F,
                    lon0_deg,
                    lat0_deg: 0.0,
                    k0: 1.0,
                    fe,
                    fn_: 0.0,
                },
                osgb36_helmert: false,
            })
        }
        // CGCS2000 3-degree Gauss-Kruger CM (no zone prefix: 4534=75E .. 4554=135E)
        4534..=4554 => {
            let lon0_deg = 75.0 + ((epsg - 4534) as f64) * 3.0;
            let fe = match sample_easting {
                Some(x) if x >= 10_000_000.0 => ((x / 1_000_000.0).floor()) * 1_000_000.0 + 500_000.0,
                _ => 500_000.0,
            };
            Some(CrsKind::Tm {
                params: TmParams {
                    a: GRS80_A,
                    f: GRS80_F,
                    lon0_deg,
                    lat0_deg: 0.0,
                    k0: 1.0,
                    fe,
                    fn_: 0.0,
                },
                osgb36_helmert: false,
            })
        }
        // CGCS2000 6-degree Gauss-Kruger (4491..4501 zone 13..23, 4502..4512 CM 75E..135E)
        4491..=4501 => {
            let zone = epsg - 4491 + 13;
            let lon0_deg = (zone as f64) * 6.0 - 3.0;
            let fe = match sample_easting {
                Some(x) if x < 1_000_000.0 => 500_000.0,
                _ => (zone as f64) * 1_000_000.0 + 500_000.0,
            };
            Some(CrsKind::Tm {
                params: TmParams {
                    a: GRS80_A,
                    f: GRS80_F,
                    lon0_deg,
                    lat0_deg: 0.0,
                    k0: 1.0,
                    fe,
                    fn_: 0.0,
                },
                osgb36_helmert: false,
            })
        }
        4502..=4512 => {
            let lon0_deg = 75.0 + ((epsg - 4502) as f64) * 6.0;
            Some(CrsKind::Tm {
                params: TmParams {
                    a: GRS80_A,
                    f: GRS80_F,
                    lon0_deg,
                    lat0_deg: 0.0,
                    k0: 1.0,
                    fe: 500_000.0,
                    fn_: 0.0,
                },
                osgb36_helmert: false,
            })
        }
        // Xian 1980 3-degree Gauss-Kruger (2349..2369 zone 25..45, 2370..2390 CM 75E..135E)
        2349..=2369 => {
            let zone = epsg - 2349 + 25;
            let lon0_deg = (zone as f64) * 3.0;
            let fe = match sample_easting {
                Some(x) if x < 1_000_000.0 => 500_000.0,
                _ => (zone as f64) * 1_000_000.0 + 500_000.0,
            };
            Some(CrsKind::Tm {
                params: TmParams {
                    a: XIAN80_A,
                    f: XIAN80_F,
                    lon0_deg,
                    lat0_deg: 0.0,
                    k0: 1.0,
                    fe,
                    fn_: 0.0,
                },
                osgb36_helmert: false,
            })
        }
        2370..=2390 => {
            let lon0_deg = 75.0 + ((epsg - 2370) as f64) * 3.0;
            Some(CrsKind::Tm {
                params: TmParams {
                    a: XIAN80_A,
                    f: XIAN80_F,
                    lon0_deg,
                    lat0_deg: 0.0,
                    k0: 1.0,
                    fe: 500_000.0,
                    fn_: 0.0,
                },
                osgb36_helmert: false,
            })
        }
        // Beijing 1954 3-degree Gauss-Kruger CM 75E..135E (2422..2442)
        2422..=2442 => {
            let lon0_deg = 75.0 + ((epsg - 2422) as f64) * 3.0;
            Some(CrsKind::Tm {
                params: TmParams {
                    a: KRASSOVSKY_A,
                    f: KRASSOVSKY_F,
                    lon0_deg,
                    lat0_deg: 0.0,
                    k0: 1.0,
                    fe: 500_000.0,
                    fn_: 0.0,
                },
                osgb36_helmert: false,
            })
        }
        // WGS84 UTM North (32601..32660) & South (32701..32760)
        32601..=32660 => {
            let zone = epsg - 32600;
            Some(CrsKind::Tm {
                params: TmParams {
                    a: EARTH_RADIUS_M,
                    f: WGS84_F,
                    lon0_deg: (zone as f64) * 6.0 - 183.0,
                    lat0_deg: 0.0,
                    k0: 0.9996,
                    fe: 500_000.0,
                    fn_: 0.0,
                },
                osgb36_helmert: false,
            })
        }
        32701..=32760 => {
            let zone = epsg - 32700;
            Some(CrsKind::Tm {
                params: TmParams {
                    a: EARTH_RADIUS_M,
                    f: WGS84_F,
                    lon0_deg: (zone as f64) * 6.0 - 183.0,
                    lat0_deg: 0.0,
                    k0: 0.9996,
                    fe: 500_000.0,
                    fn_: 10_000_000.0,
                },
                osgb36_helmert: false,
            })
        }
        _ => None,
    }
}

/// Project CRS `(x, y)` coordinates in `epsg` to WGS84 `(lon, lat)` degrees.
pub fn crs_to_wgs84(x: f64, y: f64, epsg: u32) -> Option<(f64, f64)> {
    let kind = resolve_crs_kind(epsg, Some(x))?;
    Some(match kind {
        CrsKind::GeographicDeg => (x, y),
        CrsKind::WebMercator => mercator_to_lonlat(x, y),
        CrsKind::Tm { params, osgb36_helmert } => {
            let (lon, lat) = params.inverse(x, y);
            if osgb36_helmert {
                helmert_geodetic(lon, lat, AIRY30_A, AIRY30_F, EARTH_RADIUS_M, WGS84_F, true)
            } else {
                (lon, lat)
            }
        }
        CrsKind::Lcc2Sp(params) => {
            // Handle Estonia L-EST97 swapped (N, E) axis order if encountered
            let (e, n) = if x > 6_000_000.0 && y < 1_000_000.0 {
                (y, x)
            } else {
                (x, y)
            };
            params.inverse(e, n)
        }
    })
}

/// Project WGS84 `(lon, lat)` degrees to CRS `(x, y)` coordinates in `epsg` (using `ref_easting` for zone prefix detection).
pub fn wgs84_to_crs(lon: f64, lat: f64, epsg: u32) -> Option<(f64, f64)> {
    wgs84_to_crs_with_ref(lon, lat, epsg, None)
}

fn wgs84_to_crs_with_ref(lon: f64, lat: f64, epsg: u32, ref_easting: Option<f64>) -> Option<(f64, f64)> {
    let kind = resolve_crs_kind(epsg, ref_easting)?;
    Some(match kind {
        CrsKind::GeographicDeg => (lon, lat),
        CrsKind::WebMercator => lonlat_to_mercator(lon, lat),
        CrsKind::Tm { params, osgb36_helmert } => {
            let (slon, slat) = if osgb36_helmert {
                helmert_geodetic(lon, lat, EARTH_RADIUS_M, WGS84_F, AIRY30_A, AIRY30_F, false)
            } else {
                (lon, lat)
            };
            params.forward(slon, slat)
        }
        CrsKind::Lcc2Sp(params) => params.forward(lon, lat),
    })
}

#[derive(Clone, Debug)]
enum GeoMappingMode {
    /// CAD coords are directly in `epsg` (e.g. --epsg override or auto-detected CGCS2000/WGS84 degrees)
    DirectCrs { epsg: u32 },
    /// CAD coords transform through `AcDbGeoData` `(design_point, reference_point, north_direction, scale_factor)` into `epsg`
    GeoDataCrs {
        epsg: u32,
        design: [f64; 2],
        reference: [f64; 2],
        ux: f64,
        uy: f64,
        scale: f64,
        is_geo_deg: bool,
    },
    /// Fallback local tangent plane centered at `<georss:point>` when XML has custom CRS without EPSG
    GeoRssEnu {
        design: [f64; 2],
        lon0: f64,
        lat0: f64,
        ux: f64,
        uy: f64,
        scale: f64,
    },
}

#[derive(Clone, Debug)]
struct CadGeoMapper {
    mode: GeoMappingMode,
    epsg: Option<u32>,
}

impl CadGeoMapper {
    fn from_inputs(
        geodata: Option<&GeoDataInfo>,
        georss_fallback: Option<(f64, f64)>,
        epsg_override: Option<u32>,
        raw_cad_bbox: (f64, f64, f64, f64),
    ) -> Result<Option<Self>, String> {
        if let Some(ep) = epsg_override {
            if resolve_crs_kind(ep, Some(raw_cad_bbox.0)).is_none() {
                return Err(format!("UnsupportedEPSG: EPSG:{ep} is not supported in pure-Rust projection table"));
            }
            if let Some(gd) = geodata {
                if gd.reference_point[0] != 0.0 || gd.reference_point[1] != 0.0 {
                    let len = gd.north_direction[0].hypot(gd.north_direction[1]).max(1e-9);
                    return Ok(Some(Self {
                        mode: GeoMappingMode::GeoDataCrs {
                            epsg: ep,
                            design: [gd.design_point[0], gd.design_point[1]],
                            reference: [gd.reference_point[0], gd.reference_point[1]],
                            ux: gd.north_direction[0] / len,
                            uy: gd.north_direction[1] / len,
                            scale: gd.scale_factor,
                            is_geo_deg: matches!(ep, 4326 | 4490 | 4269 | 4258),
                        },
                        epsg: Some(ep),
                    }));
                }
            }
            return Ok(Some(Self {
                mode: GeoMappingMode::DirectCrs { epsg: ep },
                epsg: Some(ep),
            }));
        }

        if let Some(gd) = geodata {
            if let Some(ep) = gd.epsg {
                if resolve_crs_kind(ep, Some(gd.reference_point[0])).is_some() {
                    let len = gd.north_direction[0].hypot(gd.north_direction[1]).max(1e-9);
                    return Ok(Some(Self {
                        mode: GeoMappingMode::GeoDataCrs {
                            epsg: ep,
                            design: [gd.design_point[0], gd.design_point[1]],
                            reference: [gd.reference_point[0], gd.reference_point[1]],
                            ux: gd.north_direction[0] / len,
                            uy: gd.north_direction[1] / len,
                            scale: gd.scale_factor,
                            is_geo_deg: gd.is_geographic_deg,
                        },
                        epsg: Some(ep),
                    }));
                }
            }
            if let Some((lon0, lat0)) = georss_fallback {
                let len = gd.north_direction[0].hypot(gd.north_direction[1]).max(1e-9);
                return Ok(Some(Self {
                    mode: GeoMappingMode::GeoRssEnu {
                        design: [gd.design_point[0], gd.design_point[1]],
                        lon0,
                        lat0,
                        ux: gd.north_direction[0] / len,
                        uy: gd.north_direction[1] / len,
                        scale: gd.scale_factor,
                    },
                    epsg: None,
                }));
            }
        }

        if detect_geographic_deg_bbox(raw_cad_bbox) {
            return Ok(Some(Self {
                mode: GeoMappingMode::DirectCrs { epsg: 4490 },
                epsg: Some(4490),
            }));
        }

        Ok(None)
    }

    #[inline]
    fn cad_to_wgs84(&self, wx: f64, wy: f64) -> (f64, f64) {
        match self.mode {
            GeoMappingMode::DirectCrs { epsg } => crs_to_wgs84(wx, wy, epsg).unwrap_or((wx, wy)),
            GeoMappingMode::GeoDataCrs {
                epsg,
                design,
                reference,
                ux,
                uy,
                scale,
                is_geo_deg,
            } => {
                let dx = wx - design[0];
                let dy = wy - design[1];
                let d_east = (dx * uy - dy * ux) * scale;
                let d_north = (dx * ux + dy * uy) * scale;
                if is_geo_deg {
                    let lat0 = reference[1];
                    let lon0 = reference[0];
                    let lat = lat0 + d_north / 111_319.49;
                    let lon = lon0 + d_east / (111_319.49 * lat0.to_radians().cos().abs().max(0.01));
                    (lon, lat)
                } else {
                    let cx = reference[0] + d_east;
                    let cy = reference[1] + d_north;
                    crs_to_wgs84(cx, cy, epsg).unwrap_or((cx, cy))
                }
            }
            GeoMappingMode::GeoRssEnu {
                design,
                lon0,
                lat0,
                ux,
                uy,
                scale,
            } => {
                let dx = wx - design[0];
                let dy = wy - design[1];
                let d_east = (dx * uy - dy * ux) * scale;
                let d_north = (dx * ux + dy * uy) * scale;
                let lat = lat0 + d_north / 111_319.49;
                let lon = lon0 + d_east / (111_319.49 * lat0.to_radians().cos().abs().max(0.01));
                (lon, lat)
            }
        }
    }

    #[inline]
    fn cad_to_mercator(&self, wx: f64, wy: f64) -> (f64, f64) {
        let (lon, lat) = self.cad_to_wgs84(wx, wy);
        lonlat_to_mercator(lon, lat)
    }

    fn bbox_cad_to_mercator(&self, b: (f64, f64, f64, f64)) -> (f64, f64, f64, f64) {
        let xm = 0.5 * (b.0 + b.2);
        let ym = 0.5 * (b.1 + b.3);
        let pts = [
            (b.0, b.1),
            (b.2, b.1),
            (b.2, b.3),
            (b.0, b.3),
            (xm, b.1),
            (xm, b.3),
            (b.0, ym),
            (b.2, ym),
        ];
        let mut mx0 = f64::INFINITY;
        let mut my0 = f64::INFINITY;
        let mut mx1 = f64::NEG_INFINITY;
        let mut my1 = f64::NEG_INFINITY;
        for (px, py) in pts {
            let (mx, my) = self.cad_to_mercator(px, py);
            if mx.is_finite() && my.is_finite() {
                mx0 = mx0.min(mx);
                my0 = my0.min(my);
                mx1 = mx1.max(mx);
                my1 = my1.max(my);
            }
        }
        (mx0, my0, mx1, my1)
    }
}

// ---------------------------------------------------------------------------
// 3. R*-Tree Spatial Index Flattening & Tile Culling
// ---------------------------------------------------------------------------

enum TileSource<'a> {
    Entity(&'a EntityType),
    Attribute(&'a AttributeEntity),
}

struct TileItem<'a> {
    source: TileSource<'a>,
    mat: Mat2D,
    parent_rgb: (u8, u8, u8),
    parent_lt: &'a str,
    parent_layer: &'a str,
    vp_clip_world: Option<(f64, f64, f64, f64)>,
    vp_frozen_idx: Option<usize>,
}

struct RawTileItem<'a> {
    source: TileSource<'a>,
    mat: Mat2D,
    parent_rgb: (u8, u8, u8),
    parent_lt: &'a str,
    parent_layer: &'a str,
    world_bbox: (f64, f64, f64, f64),
    is_text_like: bool,
    vp_clip_world: Option<(f64, f64, f64, f64)>,
    vp_frozen_idx: Option<usize>,
}

#[derive(Clone, Debug)]
pub(crate) struct TileJob {
    z: u32,
    tx: u32,
    ty: u32,
    bounds: (f64, f64, f64, f64),
    indices: Vec<usize>,
}

fn is_text_like_entity(e: &EntityType) -> bool {
    matches!(
        e,
        EntityType::Text(_)
            | EntityType::MText(_)
            | EntityType::AttributeEntity(_)
            | EntityType::Dimension(_)
            | EntityType::MultiLeader(_)
            | EntityType::Table(_)
            | EntityType::Tolerance(_)
    )
}

#[allow(clippy::too_many_arguments)]
fn expand_insert_to_items<'a>(
    doc: &'a CadDocument,
    ins: &'a acadrust::entities::Insert,
    layer_states: &HashMap<String, LayerState>,
    blk_bboxes: &HashMap<String, (f64, f64, f64, f64)>,
    xclip_map: &XClipMap,
    lut: &PaletteLut,
    parent_mat: Mat2D,
    parent_rgb: (u8, u8, u8),
    parent_lt: &'a str,
    parent_layer: &'a str,
    cos_a: f64,
    sin_a: f64,
    do_rot: bool,
    depth: usize,
    stack: &mut Vec<String>,
    out: &mut Vec<RawTileItem<'a>>,
) {
    if depth > 4 || stack.iter().any(|s| s == &ins.block_name) || out.len() > 250_000 {
        return;
    }
    let Some(br) = doc.block_records.get(&ins.block_name) else {
        return;
    };
    let mir = if ins.normal.z < -0.999 { -1.0 } else { 1.0 };
    let cols = ins.column_count.max(1).min(16) as usize;
    let rows = ins.row_count.max(1).min(16) as usize;
    let cr = ins.rotation.cos();
    let sr = ins.rotation.sin();
    let eff_sx = mir * ins.x_scale();
    let eff_rot = mir * ins.rotation;
    let ins_layer: &'a str = if ins.common.layer == "0" && !parent_layer.is_empty() {
        parent_layer
    } else {
        ins.common.layer.as_str()
    };
    let ins_rgb = lut.resolve(ins.common.color, ins_layer, layer_states, parent_rgb);
    let ins_lt = if !ins.common.linetype.is_empty() && !ins.common.linetype.eq_ignore_ascii_case("bylayer") {
        ins.common.linetype.as_str()
    } else {
        parent_lt
    };

    stack.push(ins.block_name.clone());
    for r in 0..rows {
        for c in 0..cols {
            let gx = (c as f64) * ins.column_spacing;
            let gy = (r as f64) * ins.row_spacing;
            let ox = mir * (ins.insert_point.x + gx * cr - gy * sr);
            let oy = ins.insert_point.y + gx * sr + gy * cr;
            let base_mat = parent_mat.mul(&Mat2D::from_insert(ox, oy, eff_sx, ins.y_scale(), eff_rot));
            let eff_mat = if br.base_point.x.abs() > 1e-9 || br.base_point.y.abs() > 1e-9 {
                base_mat.mul(&Mat2D::from_insert(-br.base_point.x, -br.base_point.y, 1.0, 1.0, 0.0))
            } else {
                base_mat
            };

            for h in &br.entity_handles {
                let Some(be) = doc.get_entity(*h) else {
                    continue;
                };
                if !entity_is_visible(be, layer_states) {
                    continue;
                }
                match be {
                    EntityType::Insert(sub)
                        if resolve_insert_xclip_wcs_indexed(doc, xclip_map, sub).is_none() =>
                    {
                        expand_insert_to_items(
                            doc, sub, layer_states, blk_bboxes, xclip_map, lut, eff_mat, ins_rgb,
                            ins_lt, ins_layer, cos_a, sin_a, do_rot, depth + 1, stack, out,
                        );
                    }
                    _ => {
                        let raw_b = entity_raw_bbox_2d(be).or_else(|| {
                            entity_bbox_rotated_indexed(
                                doc,
                                be,
                                blk_bboxes,
                                Some(xclip_map),
                                1.0,
                                0.0,
                                false,
                            )
                        });
                        if let Some((bx0, by0, bx1, by1)) = raw_b {
                            let corners = [(bx0, by0), (bx1, by0), (bx1, by1), (bx0, by1)];
                            let mut xmin = f64::INFINITY;
                            let mut ymin = f64::INFINITY;
                            let mut xmax = f64::NEG_INFINITY;
                            let mut ymax = f64::NEG_INFINITY;
                            for (lx, ly) in corners {
                                let (wx, wy) = eff_mat.apply(lx, ly);
                                let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
                                xmin = xmin.min(rx);
                                ymin = ymin.min(ry);
                                xmax = xmax.max(rx);
                                ymax = ymax.max(ry);
                            }
                            if is_finite_box((xmin, ymin, xmax, ymax)) {
                                out.push(RawTileItem {
                                    source: TileSource::Entity(be),
                                    mat: eff_mat,
                                    parent_rgb: ins_rgb,
                                    parent_lt: ins_lt,
                                    parent_layer: ins_layer,
                                    world_bbox: (xmin, ymin, xmax, ymax),
                                    is_text_like: is_text_like_entity(be),
                                    vp_clip_world: None,
                                    vp_frozen_idx: None,
                                });
                            }
                        }
                    }
                }
            }
        }
    }
    stack.pop();

    for att in &ins.attributes {
        if att.flags.invisible {
            continue;
        }
        let (ox, oy) = ocs_xy(att.normal.z, att.insertion_point.x, att.insertion_point.y);
        let (wx, wy) = parent_mat.apply(ox, oy);
        let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
        let pad = (att.height.abs() * att.value.chars().count().max(2) as f64).max(1e-4);
        let att_layer = if att.common.layer == "0" && !ins_layer.is_empty() {
            ins_layer
        } else {
            att.common.layer.as_str()
        };
        let a_rgb = lut.resolve(att.common.color, att_layer, layer_states, ins_rgb);
        out.push(RawTileItem {
            source: TileSource::Attribute(att),
            mat: parent_mat,
            parent_rgb: a_rgb,
            parent_lt: ins_lt,
            parent_layer: ins_layer,
            world_bbox: (rx - pad, ry - pad, rx + pad, ry + pad),
            is_text_like: true,
            vp_clip_world: None,
            vp_frozen_idx: None,
        });
    }
}

/// Cull tile jobs against an `rstar::RTree` and return non-empty jobs (capped at `max_tiles`).
pub(crate) fn cull_tiles_with_rtree(
    rtree: &RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    candidates: impl IntoIterator<Item = (u32, u32, u32, (f64, f64, f64, f64))>,
    seam_pad_frac: f64,
    max_tiles: usize,
) -> (Vec<TileJob>, usize, bool) {
    let mut jobs = Vec::new();
    let mut skipped_empty = 0usize;
    let mut capped = false;
    for (z, tx, ty, bounds) in candidates {
        let span = (bounds.2 - bounds.0).abs().max((bounds.3 - bounds.1).abs());
        let pad = span * seam_pad_frac;
        let env = AABB::from_corners(
            [bounds.0 - pad, bounds.1 - pad],
            [bounds.2 + pad, bounds.3 + pad],
        );
        let mut indices: Vec<usize> = rtree
            .locate_in_envelope_intersecting(env)
            .map(|it| it.data)
            .collect();
        if indices.is_empty() {
            skipped_empty += 1;
            continue;
        }
        indices.sort_unstable();
        indices.dedup();
        jobs.push(TileJob {
            z,
            tx,
            ty,
            bounds,
            indices,
        });
        if jobs.len() >= max_tiles {
            capped = true;
            break;
        }
    }
    (jobs, skipped_empty, capped)
}

// ---------------------------------------------------------------------------
// 4. Parallel Tile Rasterizer (tiny-skia + fontdue + Porter-Duff alpha text)
// ---------------------------------------------------------------------------

enum TileProj<'a> {
    LocalDeepZoom {
        xmin: f64,
        ymax: f64,
        scale: f64,
        do_rot: bool,
        cos_a: f64,
        sin_a: f64,
        width: u32,
        height: u32,
    },
    GeoMercator {
        mapper: &'a CadGeoMapper,
        mx_min: f64,
        my_max: f64,
        m_scale: f64,
        px_per_unit: f64,
        geo_rot_rad: f64,
        width: u32,
        height: u32,
    },
}

impl<'a> TileProj<'a> {
    #[inline]
    fn to_px(&self, wx: f64, wy: f64) -> (f32, f32) {
        match *self {
            TileProj::LocalDeepZoom {
                xmin,
                ymax,
                scale,
                do_rot,
                cos_a,
                sin_a,
                ..
            } => {
                let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
                let px = ((rx - xmin) * scale).clamp(-100_000.0, 100_000.0);
                let py = ((ymax - ry) * scale).clamp(-100_000.0, 100_000.0);
                (px as f32, py as f32)
            }
            TileProj::GeoMercator {
                mapper,
                mx_min,
                my_max,
                m_scale,
                ..
            } => {
                let (mx, my) = mapper.cad_to_mercator(wx, wy);
                let px = ((mx - mx_min) * m_scale).clamp(-100_000.0, 100_000.0);
                let py = ((my_max - my) * m_scale).clamp(-100_000.0, 100_000.0);
                (px as f32, py as f32)
            }
        }
    }

    #[inline]
    fn px_scale(&self) -> f64 {
        match *self {
            TileProj::LocalDeepZoom { scale, .. } => scale,
            TileProj::GeoMercator { px_per_unit, .. } => px_per_unit,
        }
    }

    #[inline]
    fn rot_offset_rad(&self) -> f64 {
        match *self {
            TileProj::LocalDeepZoom { do_rot, cos_a, sin_a, .. } => {
                if do_rot {
                    sin_a.atan2(cos_a)
                } else {
                    0.0
                }
            }
            TileProj::GeoMercator { geo_rot_rad, .. } => geo_rot_rad,
        }
    }

    #[inline]
    fn dims(&self) -> (u32, u32) {
        match *self {
            TileProj::LocalDeepZoom { width, height, .. }
            | TileProj::GeoMercator { width, height, .. } => (width, height),
        }
    }
}

struct TileCtx<'a, 'b> {
    doc: &'a CadDocument,
    layer_states: &'a HashMap<String, LayerState>,
    text_styles: &'a HashMap<String, (f64, f64)>,
    text_style_fonts: &'a HashMap<String, (String, String)>,
    shx_registry: &'a Arc<ShxFontRegistry>,
    xclip_map: &'a XClipMap,
    vp_frozen_layers: Option<&'a HashSet<String>>,
    linetypes: &'a HashMap<String, Vec<f64>>,
    lt_by_handle: &'a HashMap<Handle, String>,
    global_lt_scale: f64,
    proj: &'a TileProj<'a>,
    lut: &'a PaletteLut,
    pixmap: Pixmap,
    clip_mask: Option<Mask>,
    font: Option<&'a Arc<Font>>,
    glyph_cache: &'b mut HashMap<(char, u16), (Metrics, Vec<u8>)>,
    stroke_w: f32,
    subpixel_cull: bool,
    drawn: usize,
}

impl<'a, 'b> TileCtx<'a, 'b> {
    #[inline]
    fn style_font_name<'s>(&'s self, style_name: &str) -> &'s str {
        self.text_style_fonts
            .get(&style_name.to_ascii_lowercase())
            .map(|(ff, _)| ff.as_str())
            .unwrap_or("")
    }

    #[inline]
    fn effective_layer<'s>(&self, raw_layer: &'s str, parent_layer: &'s str) -> &'s str {
        if raw_layer == "0" && !parent_layer.is_empty() {
            parent_layer
        } else {
            raw_layer
        }
    }

    fn build_quad_clip_mask(&self, corners_world: [(f64, f64); 4]) -> Option<Mask> {
        let mut pb = PathBuilder::new();
        for (i, &(wx, wy)) in corners_world.iter().enumerate() {
            let (px, py) = self.proj.to_px(wx, wy);
            if !px.is_finite() || !py.is_finite() {
                return None;
            }
            if i == 0 {
                pb.move_to(px, py);
            } else {
                pb.line_to(px, py);
            }
        }
        pb.close();
        let path = pb.finish()?;
        let mut mask = Mask::new(self.pixmap.width(), self.pixmap.height())?;
        mask.fill_path(&path, FillRule::Winding, false, Transform::identity());
        if let Some(ref outer) = self.clip_mask {
            for (m, &o) in mask.data_mut().iter_mut().zip(outer.data().iter()) {
                *m = ((*m as u16 * o as u16) / 255) as u8;
            }
        }
        Some(mask)
    }

    fn resolve_entity_linetype_name(&self, e: &EntityType, eff_layer: &str, parent_lt: &str) -> String {
        let c = e.common();
        let raw = if !c.linetype.is_empty() {
            c.linetype.to_ascii_lowercase()
        } else if let Some(h) = c.linetype_handle {
            self.lt_by_handle.get(&h).cloned().unwrap_or_default()
        } else {
            String::new()
        };
        if raw == "byblock" {
            return parent_lt.to_string();
        }
        if raw.is_empty() || raw == "bylayer" {
            return self
                .layer_states
                .get(&eff_layer.to_ascii_lowercase())
                .map(|ls| ls.linetype.to_ascii_lowercase())
                .unwrap_or_else(|| "continuous".to_string());
        }
        raw
    }

    fn resolve_stroke_dash(&self, lt_lower: &str, ent_scale: f64, px_scale: f64) -> Option<StrokeDash> {
        if lt_lower.is_empty()
            || lt_lower == "continuous"
            || lt_lower == "bylayer"
            || lt_lower == "byblock"
        {
            return None;
        }
        let eff_scale = ent_scale.abs().max(1e-4) * self.global_lt_scale * px_scale;
        if let Some(elems) = self.linetypes.get(lt_lower) {
            if let Some(d) = elems_to_dash_vec(elems, eff_scale).and_then(|v| StrokeDash::new(v, 0.0)) {
                return Some(d);
            }
        }
        name_fallback_dash_px(lt_lower).and_then(|v| StrokeDash::new(v, 0.0))
    }

    fn stroke_world_pts(&mut self, pts: &[(f64, f64)], closed: bool, rgb: (u8, u8, u8), width_mul: f32) {
        self.stroke_world_pts_dashed(pts, closed, rgb, width_mul, None);
    }

    fn stroke_world_pts_dashed(
        &mut self,
        pts: &[(f64, f64)],
        closed: bool,
        rgb: (u8, u8, u8),
        width_mul: f32,
        dash: Option<StrokeDash>,
    ) {
        if pts.len() < 2 {
            return;
        }
        let mut pb = PathBuilder::new();
        let (x0, y0) = self.proj.to_px(pts[0].0, pts[0].1);
        if !x0.is_finite() || !y0.is_finite() {
            return;
        }
        pb.move_to(x0, y0);
        let limit = pts.len().min(8192);
        let mut min_px = x0;
        let mut min_py = y0;
        let mut max_px = x0;
        let mut max_py = y0;
        for &(wx, wy) in &pts[1..limit] {
            let (px, py) = self.proj.to_px(wx, wy);
            if px.is_finite() && py.is_finite() {
                min_px = min_px.min(px);
                min_py = min_py.min(py);
                max_px = max_px.max(px);
                max_py = max_py.max(py);
                pb.line_to(px, py);
            }
        }
        let (tw, th) = self.proj.dims();
        if max_px < -4.0 || min_px > (tw as f32) + 4.0 || max_py < -4.0 || min_py > (th as f32) + 4.0 {
            return;
        }
        if closed {
            pb.close();
        }
        if let Some(path) = pb.finish() {
            let mut paint = Paint::default();
            paint.set_color(SkColor::from_rgba8(rgb.0, rgb.1, rgb.2, 255));
            paint.anti_alias = true;
            let stroke = Stroke {
                width: (self.stroke_w * width_mul).max(0.55),
                line_cap: if dash.is_some() { LineCap::Butt } else { LineCap::Round },
                line_join: LineJoin::Round,
                dash,
                ..Stroke::default()
            };
            self.pixmap
                .stroke_path(&path, &paint, &stroke, Transform::identity(), self.clip_mask.as_ref());
            self.drawn += 1;
        }
    }

    fn fill_world_polys(&mut self, loops: &[Vec<(f64, f64)>], rgb: (u8, u8, u8), alpha: u8) {
        self.fill_world_polys_rule(loops, rgb, alpha, FillRule::EvenOdd);
    }

    fn fill_world_polys_rule(
        &mut self,
        loops: &[Vec<(f64, f64)>],
        rgb: (u8, u8, u8),
        alpha: u8,
        rule: FillRule,
    ) {
        let mut pb = PathBuilder::new();
        let mut any = false;
        let mut min_px = f32::INFINITY;
        let mut min_py = f32::INFINITY;
        let mut max_px = f32::NEG_INFINITY;
        let mut max_py = f32::NEG_INFINITY;
        for pts in loops {
            if pts.len() < 3 {
                continue;
            }
            let (x0, y0) = self.proj.to_px(pts[0].0, pts[0].1);
            if !x0.is_finite() || !y0.is_finite() {
                continue;
            }
            min_px = min_px.min(x0);
            min_py = min_py.min(y0);
            max_px = max_px.max(x0);
            max_py = max_py.max(y0);
            pb.move_to(x0, y0);
            for &(wx, wy) in &pts[1..pts.len().min(65536)] {
                let (px, py) = self.proj.to_px(wx, wy);
                if px.is_finite() && py.is_finite() {
                    min_px = min_px.min(px);
                    min_py = min_py.min(py);
                    max_px = max_px.max(px);
                    max_py = max_py.max(py);
                    pb.line_to(px, py);
                }
            }
            pb.close();
            any = true;
        }
        let (tw, th) = self.proj.dims();
        if !any || max_px < -2.0 || min_px > (tw as f32) + 2.0 || max_py < -2.0 || min_py > (th as f32) + 2.0 {
            return;
        }
        if let Some(path) = pb.finish() {
            let mut paint = Paint::default();
            paint.set_color(SkColor::from_rgba8(rgb.0, rgb.1, rgb.2, alpha));
            paint.anti_alias = true;
            self.pixmap
                .fill_path(&path, &paint, rule, Transform::identity(), self.clip_mask.as_ref());
            self.drawn += 1;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text_styled(
        &mut self,
        text: &str,
        wx: f64,
        wy: f64,
        height_world: f64,
        rot_rad: f64,
        width_factor: f64,
        align_x: f32,
        align_y: f32,
        rgb: (u8, u8, u8),
    ) {
        self.draw_text_styled_u(text, wx, wy, height_world, rot_rad, width_factor, align_x, align_y, false, rgb);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text_with_style(
        &mut self,
        style_name: Option<&str>,
        text: &str,
        wx: f64,
        wy: f64,
        height_world: f64,
        rot_rad: f64,
        width_factor: f64,
        align_x: f32,
        align_y: f32,
        underlined: bool,
        rgb: (u8, u8, u8),
    ) {
        if text.is_empty() {
            return;
        }
        if let Some(sname) = style_name {
            if let Some((primary_shx, bigfont_shx)) = self
                .text_style_fonts
                .get(&sname.to_ascii_lowercase())
                .map(|(p, b)| (p.as_str(), b.as_str()))
            {
                if !primary_shx.is_empty() || !bigfont_shx.is_empty() {
                    let h_abs = height_world.abs();
                    if let Some((polylines, total_w)) = self.shx_registry.layout_shx_text(
                        text,
                        primary_shx,
                        bigfont_shx,
                        h_abs,
                        width_factor,
                    ) {
                        if h_abs * self.proj.px_scale() < 1.5 {
                            return;
                        }
                        let dx = -total_w * (align_x as f64);
                        let dy = -h_abs * (align_y as f64);
                        let cr = rot_rad.cos();
                        let sr = rot_rad.sin();
                        let mut any = false;
                        for poly in &polylines {
                            if poly.len() < 2 {
                                continue;
                            }
                            let wpts: Vec<(f64, f64)> = poly
                                .iter()
                                .map(|&(lx, ly)| {
                                    let rx = lx + dx;
                                    let ry = ly + dy;
                                    (wx + rx * cr - ry * sr, wy + rx * sr + ry * cr)
                                })
                                .collect();
                            self.stroke_world_pts(&wpts, false, rgb, 0.85);
                            any = true;
                        }
                        if underlined && total_w > 1e-6 {
                            let uy = dy - h_abs * 0.12;
                            let p0 = (wx + dx * cr - uy * sr, wy + dx * sr + uy * cr);
                            let p1 = (
                                wx + (dx + total_w) * cr - uy * sr,
                                wy + (dx + total_w) * sr + uy * cr,
                            );
                            self.stroke_world_pts(&[p0, p1], false, rgb, 0.85);
                            any = true;
                        }
                        if any {
                            self.drawn += 1;
                            return;
                        }
                    }
                }
            }
        }
        self.draw_text_styled_u(
            text,
            wx,
            wy,
            height_world,
            rot_rad,
            width_factor,
            align_x,
            align_y,
            underlined,
            rgb,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text_styled_u(
        &mut self,
        text: &str,
        wx: f64,
        wy: f64,
        height_world: f64,
        rot_rad: f64,
        width_factor: f64,
        align_x: f32,
        align_y: f32,
        underlined: bool,
        rgb: (u8, u8, u8),
    ) {
        let Some(font) = self.font else {
            return;
        };
        if text.is_empty() {
            return;
        }
        let px_scale = self.proj.px_scale();
        let px_h = (height_world.abs() * px_scale * 1.28) as f32;
        if px_h < 2.2 {
            return;
        }
        let px_h = px_h.clamp(3.0, 96.0);
        let quant_h = (px_h.round() as u16).clamp(3, 96);
        let wf = (width_factor as f32).clamp(0.35, 1.8);
        let (base_x, base_y) = self.proj.to_px(wx, wy);
        let (tw, th) = self.proj.dims();
        let w = tw as i32;
        let h = th as i32;
        if base_x < -400.0 || base_x > (w as f32) + 400.0 || base_y < -200.0 || base_y > (h as f32) + 200.0 {
            return;
        }

        let eff_rot = -(rot_rad + self.proj.rot_offset_rad());
        let rotated = eff_rot.abs() > 0.02;
        let cos_r = eff_rot.cos() as f32;
        let sin_r = eff_rot.sin() as f32;

        let chars: Vec<char> = text.chars().take(512).take_while(|&c| c != '\r' && c != '\n').collect();
        if chars.is_empty() {
            return;
        }
        let mut total_w = 0.0f32;
        for &ch in &chars {
            let (m, _) = self
                .glyph_cache
                .entry((ch, quant_h))
                .or_insert_with(|| font.rasterize(ch, quant_h as f32));
            total_w += m.advance_width * wf;
        }

        let mut pen_x = -total_w * align_x;
        let y_shift = px_h * 0.85 * align_y;
        let mut drawn_any = false;
        let clip_data = self.clip_mask.as_ref().map(|m| m.data());
        let data = self.pixmap.data_mut();

        for ch in chars {
            let (metrics, bitmap) = &self.glyph_cache[&(ch, quant_h)];
            let gw = metrics.width;
            let gh = metrics.height;
            if gw > 0 && gh > 0 {
                let gx0 = pen_x + (metrics.xmin as f32) * wf;
                let gy0 = -(metrics.ymin as f32 + gh as f32) + y_shift;
                for row in 0..gh {
                    for col in 0..gw {
                        let cov = bitmap[row * gw + col];
                        if cov < 12 {
                            continue;
                        }
                        let lx = gx0 + (col as f32) * wf;
                        let ly = gy0 + row as f32;
                        let (sx, sy) = if rotated {
                            (base_x + lx * cos_r - ly * sin_r, base_y + lx * sin_r + ly * cos_r)
                        } else {
                            (base_x + lx, base_y + ly)
                        };
                        let ix = sx.round() as i32;
                        let iy = sy.round() as i32;
                        if ix >= 0 && ix < w && iy >= 0 && iy < h {
                            let p_idx = (iy as usize) * (w as usize) + (ix as usize);
                            let eff_cov = if let Some(cd) = clip_data {
                                ((cov as u32 * cd[p_idx] as u32) / 255) as u32
                            } else {
                                cov as u32
                            };
                            if eff_cov < 12 {
                                continue;
                            }
                            // Proper Porter-Duff SourceOver in premultiplied RGBA (transparent & opaque safe!)
                            let idx = p_idx * 4;
                            let sa = eff_cov;
                            let inv = 255 - sa;
                            let sr = (rgb.0 as u32 * sa) / 255;
                            let sg = (rgb.1 as u32 * sa) / 255;
                            let sb = (rgb.2 as u32 * sa) / 255;
                            data[idx] = (sr + (data[idx] as u32 * inv) / 255).min(255) as u8;
                            data[idx + 1] = (sg + (data[idx + 1] as u32 * inv) / 255).min(255) as u8;
                            data[idx + 2] = (sb + (data[idx + 2] as u32 * inv) / 255).min(255) as u8;
                            data[idx + 3] = (sa + (data[idx + 3] as u32 * inv) / 255).min(255) as u8;
                            drawn_any = true;
                        }
                    }
                }
            }
            pen_x += metrics.advance_width * wf;
        }

        if underlined && total_w > 1.5 {
            let ux0 = -total_w * align_x;
            let ux1 = ux0 + total_w;
            let uy = y_shift + (px_h * 0.14).max(1.2);
            let (sx0, sy0) = if rotated {
                (base_x + ux0 * cos_r - uy * sin_r, base_y + ux0 * sin_r + uy * cos_r)
            } else {
                (base_x + ux0, base_y + uy)
            };
            let (sx1, sy1) = if rotated {
                (base_x + ux1 * cos_r - uy * sin_r, base_y + ux1 * sin_r + uy * cos_r)
            } else {
                (base_x + ux1, base_y + uy)
            };
            let mut pb = PathBuilder::new();
            pb.move_to(sx0, sy0);
            pb.line_to(sx1, sy1);
            if let Some(p) = pb.finish() {
                let mut paint = Paint::default();
                paint.set_color(SkColor::from_rgba8(rgb.0, rgb.1, rgb.2, 255));
                paint.anti_alias = true;
                let st = Stroke {
                    width: (px_h * 0.075).clamp(0.75, 2.2),
                    ..Stroke::default()
                };
                self.pixmap
                    .stroke_path(&p, &paint, &st, Transform::identity(), self.clip_mask.as_ref());
            }
        }
        if drawn_any {
            self.drawn += 1;
        }
    }

    fn draw_attribute(
        &mut self,
        att: &AttributeEntity,
        mat: Mat2D,
        parent_rgb: (u8, u8, u8),
        parent_layer: &str,
    ) {
        if att.flags.invisible {
            return;
        }
        let eff_layer = self.effective_layer(&att.common.layer, parent_layer);
        if !self
            .layer_states
            .get(&eff_layer.to_ascii_lowercase())
            .map(|ls| ls.visible)
            .unwrap_or(true)
        {
            return;
        }
        if let Some(vp_frozen) = self.vp_frozen_layers {
            if vp_frozen.contains(&eff_layer.to_ascii_lowercase()) {
                return;
            }
        }
        let underlined = cad_text_has_underline(&att.value);
        let font_name = self.style_font_name(&att.text_style);
        let txt = decode_cad_text_with_font_rs(&att.value, font_name).trim().to_string();
        if txt.is_empty() {
            return;
        }
        let (wf, eff_h) = resolve_style_wf_h(
            self.text_styles,
            &att.text_style,
            Some(att.width_factor),
            att.height,
            0.88,
        );
        let v_align = match att.vertical_alignment {
            AttVAlign::Top => 1.0f32,
            AttVAlign::Middle => 0.5f32,
            _ => 0.0f32,
        };
        let (align_x, align_y, use_ap) = match att.horizontal_alignment {
            AttHAlign::Center => (0.5f32, v_align, true),
            AttHAlign::Middle => (0.5f32, 0.5f32, true),
            AttHAlign::Right => (1.0f32, v_align, true),
            _ => (
                0.0f32,
                v_align,
                matches!(att.vertical_alignment, AttVAlign::Top | AttVAlign::Middle),
            ),
        };
        let ap_ok = use_ap && (att.alignment_point.x.abs() > 1e-6 || att.alignment_point.y.abs() > 1e-6);
        let pt = if ap_ok { att.alignment_point } else { att.insertion_point };
        let (ox, oy) = ocs_xy(att.normal.z, pt.x, pt.y);
        let (wx, wy) = mat.apply(ox, oy);
        let a_rgb = self.lut.resolve(att.common.color, eff_layer, self.layer_states, parent_rgb);
        let eff_rot = effective_text_rot(att.rotation, att.normal.z, &mat);
        self.draw_text_with_style(
            Some(&att.text_style),
            &txt,
            wx,
            wy,
            eff_h * mat.scale_est(),
            eff_rot,
            wf,
            align_x,
            align_y,
            underlined,
            a_rgb,
        );
    }

    fn draw_block(
        &mut self,
        bname: &str,
        mat: Mat2D,
        parent_rgb: (u8, u8, u8),
        parent_lt: &str,
        parent_layer: &str,
        depth: usize,
        stack: &mut Vec<String>,
    ) {
        if depth > 6 || bname.is_empty() || stack.iter().any(|s| s == bname) {
            return;
        }
        let Some(br) = self.doc.block_records.get(bname) else {
            return;
        };
        let eff_mat = if br.base_point.x.abs() > 1e-9 || br.base_point.y.abs() > 1e-9 {
            mat.mul(&Mat2D::from_insert(-br.base_point.x, -br.base_point.y, 1.0, 1.0, 0.0))
        } else {
            mat
        };
        stack.push(bname.to_string());
        for h in &br.entity_handles {
            if let Some(be) = self.doc.get_entity(*h) {
                self.draw_entity(be, eff_mat, parent_rgb, parent_lt, parent_layer, depth + 1, stack);
            }
        }
        stack.pop();
    }

    fn draw_entity(
        &mut self,
        e: &EntityType,
        mat: Mat2D,
        parent_rgb: (u8, u8, u8),
        parent_lt: &str,
        parent_layer: &str,
        depth: usize,
        stack: &mut Vec<String>,
    ) {
        if !entity_is_visible(e, self.layer_states) {
            return;
        }
        let c = e.common();
        let eff_layer = self.effective_layer(&c.layer, parent_layer);
        let eff_layer_lower = eff_layer.to_ascii_lowercase();
        if !self
            .layer_states
            .get(&eff_layer_lower)
            .map(|ls| ls.visible)
            .unwrap_or(true)
        {
            return;
        }
        if let Some(vp_frozen) = self.vp_frozen_layers {
            if vp_frozen.contains(&eff_layer_lower) {
                return;
            }
        }
        let rgb = self.lut.resolve(c.color, eff_layer, self.layer_states, parent_rgb);
        let mut lw_mul = self.lut.lw_mul(c.color, eff_layer, self.layer_states);
        if (lw_mul - 1.0).abs() <= 0.02 {
            let mm = match c.line_weight {
                LineWeight::ByLayer => self.layer_states.get(&eff_layer_lower).and_then(|ls| ls.lineweight_mm),
                LineWeight::Value(_) => c.line_weight.millimeters(),
                _ => None,
            };
            if let Some(m) = mm.filter(|&v| v > 0.0) {
                lw_mul = (m / 0.25).clamp(0.55, 2.8) as f32;
            }
        }
        let px_scale = self.proj.px_scale() * mat.scale_est();
        let lt_name = self.resolve_entity_linetype_name(e, eff_layer, parent_lt);
        let dash = self.resolve_stroke_dash(&lt_name, c.linetype_scale, px_scale);
        let alpha_u8 = transparency_to_alpha_u8(c.transparency);

        match e {
            EntityType::Line(l) => {
                let p0 = mat.apply(l.start.x, l.start.y);
                let p1 = mat.apply(l.end.x, l.end.y);
                if self.subpixel_cull && (p1.0 - p0.0).hypot(p1.1 - p0.1) * self.proj.px_scale() < 0.35 {
                    return;
                }
                self.stroke_world_pts_dashed(&[p0, p1], false, rgb, lw_mul, dash);
            }
            EntityType::LwPolyline(lp) => {
                if lp.vertices.len() < 2 {
                    return;
                }
                let n = lp.vertices.len();
                let segs = if lp.is_closed { n } else { n - 1 };
                let has_var_w = lp.vertices.iter().any(|v| v.start_width > 1e-6 || v.end_width > 1e-6);
                let has_bulge = lp.vertices.iter().any(|v| v.bulge.abs() > 1e-6);
                if has_var_w && !has_bulge && lp.constant_width <= 1e-6 {
                    let wverts: Vec<(f64, f64, f64, f64)> = lp
                        .vertices
                        .iter()
                        .map(|v| {
                            let (ox, oy) = ocs_xy(lp.normal.z, v.location.x, v.location.y);
                            let (wx, wy) = mat.apply(ox, oy);
                            (wx, wy, v.start_width * mat.scale_est(), v.end_width * mat.scale_est())
                        })
                        .collect();
                    let quads = build_var_width_quads(&wverts, lp.is_closed);
                    if !quads.is_empty() {
                        self.fill_world_polys(&quads, rgb, alpha_u8);
                    }
                    let center_pts: Vec<(f64, f64)> = wverts.iter().map(|v| (v.0, v.1)).collect();
                    self.stroke_world_pts_dashed(&center_pts, lp.is_closed, rgb, lw_mul, dash);
                    return;
                }
                let b_sign = if lp.normal.z < -0.999 { -1.0 } else { 1.0 };
                let mut local_pts: Vec<(f64, f64)> = Vec::with_capacity(n + 8);
                local_pts.push(ocs_xy(lp.normal.z, lp.vertices[0].location.x, lp.vertices[0].location.y));
                for i in 0..segs {
                    let v0 = &lp.vertices[i];
                    let v1 = &lp.vertices[(i + 1) % n];
                    let p0 = ocs_xy(lp.normal.z, v0.location.x, v0.location.y);
                    let p1 = ocs_xy(lp.normal.z, v1.location.x, v1.location.y);
                    append_bulge_arc(&mut local_pts, p0, p1, v0.bulge * b_sign, px_scale);
                }
                let world_pts: Vec<(f64, f64)> = local_pts.into_iter().map(|(x, y)| mat.apply(x, y)).collect();
                let eff_mul = if lp.constant_width > 1e-6 {
                    let cw_px = (lp.constant_width * px_scale) as f32;
                    (cw_px / self.stroke_w.max(0.2)).clamp(lw_mul, 6.0)
                } else {
                    lw_mul
                };
                self.stroke_world_pts_dashed(&world_pts, lp.is_closed, rgb, eff_mul, dash);
            }
            EntityType::Polyline2D(p) => {
                if p.vertices.len() < 2 {
                    return;
                }
                let n = p.vertices.len();
                let closed = p.flags.is_closed();
                let segs = if closed { n } else { n - 1 };
                let b_sign = if p.normal.z < -0.999 { -1.0 } else { 1.0 };
                let mut pts = Vec::with_capacity(n + 8);
                pts.push(ocs_xy(p.normal.z, p.vertices[0].location.x, p.vertices[0].location.y));
                for i in 0..segs {
                    let v0 = &p.vertices[i];
                    let v1 = &p.vertices[(i + 1) % n];
                    let p0 = ocs_xy(p.normal.z, v0.location.x, v0.location.y);
                    let p1 = ocs_xy(p.normal.z, v1.location.x, v1.location.y);
                    append_bulge_arc(&mut pts, p0, p1, v0.bulge * b_sign, px_scale);
                }
                let wpts: Vec<(f64, f64)> = pts.into_iter().map(|(x, y)| mat.apply(x, y)).collect();
                self.stroke_world_pts_dashed(&wpts, closed, rgb, lw_mul, dash);
            }
            EntityType::Polyline3D(p) if p.vertices.len() >= 2 => {
                let wpts: Vec<(f64, f64)> = p.vertices.iter().map(|v| mat.apply(v.position.x, v.position.y)).collect();
                self.stroke_world_pts_dashed(&wpts, p.flags.closed, rgb, lw_mul, dash);
            }
            EntityType::Polyline(p) if p.vertices.len() >= 2 => {
                let wpts: Vec<(f64, f64)> = p.vertices.iter().map(|v| mat.apply(v.location.x, v.location.y)).collect();
                self.stroke_world_pts_dashed(&wpts, p.flags.is_closed(), rgb, lw_mul, dash);
            }
            EntityType::Circle(ci) => {
                let r = ci.radius.abs();
                let r_px = r * px_scale;
                if self.subpixel_cull && r_px < 0.25 {
                    return;
                }
                let (cx, cy) = ocs_xy(ci.normal.z, ci.center.x, ci.center.y);
                let steps = ((r_px * TAU / 3.0).ceil() as usize).clamp(12, 72);
                let mut pts = Vec::with_capacity(steps);
                for s in 0..steps {
                    let a = TAU * (s as f64) / (steps as f64);
                    pts.push(mat.apply(cx + r * a.cos(), cy + r * a.sin()));
                }
                self.stroke_world_pts_dashed(&pts, true, rgb, lw_mul, dash);
            }
            EntityType::Arc(ar) => {
                let r = ar.radius.abs();
                let raw_diff = ar.end_angle - ar.start_angle;
                let mut sweep = raw_diff.rem_euclid(TAU);
                if sweep < 1e-6 {
                    if raw_diff.abs() < 1e-4 {
                        return;
                    }
                    sweep = TAU;
                }
                let arc_px = r * sweep * px_scale;
                if self.subpixel_cull && arc_px < 0.3 {
                    return;
                }
                let steps = ((arc_px / 3.0).ceil() as usize).clamp(6, 64);
                let mut pts = Vec::with_capacity(steps + 1);
                for s in 0..=steps {
                    let a = ar.start_angle + sweep * (s as f64) / (steps as f64);
                    let (ox, oy) = ocs_xy(ar.normal.z, ar.center.x + r * a.cos(), ar.center.y + r * a.sin());
                    pts.push(mat.apply(ox, oy));
                }
                self.stroke_world_pts_dashed(&pts, false, rgb, lw_mul, dash);
            }
            EntityType::Ellipse(el) => {
                let a_len = el.major_axis.x.hypot(el.major_axis.y);
                if a_len < 1e-9 {
                    return;
                }
                let b_len = a_len * el.minor_axis_ratio.abs();
                let rot = el.major_axis.y.atan2(el.major_axis.x);
                let (cr, sr) = (rot.cos(), rot.sin());
                let mut sweep = el.end_parameter - el.start_parameter;
                if sweep <= 1e-9 {
                    sweep += TAU;
                }
                let steps = (((a_len * sweep * px_scale) / 3.0).ceil() as usize).clamp(12, 72);
                let mut pts = Vec::with_capacity(steps + 1);
                for s in 0..=steps {
                    let t = el.start_parameter + sweep * (s as f64) / (steps as f64);
                    let lx = a_len * t.cos();
                    let ly = b_len * t.sin();
                    pts.push(mat.apply(el.center.x + lx * cr - ly * sr, el.center.y + lx * sr + ly * cr));
                }
                self.stroke_world_pts_dashed(&pts, (sweep - TAU).abs() < 1e-3, rgb, lw_mul, dash);
            }
            EntityType::Spline(sp) => {
                let eval_pts = eval_spline_2d(sp);
                if eval_pts.len() >= 2 {
                    let wpts: Vec<(f64, f64)> = eval_pts.into_iter().map(|(x, y)| mat.apply(x, y)).collect();
                    self.stroke_world_pts_dashed(&wpts, false, rgb, lw_mul, dash);
                }
            }
            EntityType::MLine(ml) if ml.vertices.len() >= 2 => {
                let wpts: Vec<(f64, f64)> = ml.vertices.iter().map(|v| mat.apply(v.position.x, v.position.y)).collect();
                self.stroke_world_pts_dashed(&wpts, (ml.flags.bits() & 2) != 0, rgb, lw_mul, dash);
            }
            EntityType::Solid(so) => {
                let fill_rgb = self.lut.resolve_fill(c.color, &c.layer, self.layer_states, parent_rgb);
                let p0 = ocs_xy(so.normal.z, so.first_corner.x, so.first_corner.y);
                let p1 = ocs_xy(so.normal.z, so.second_corner.x, so.second_corner.y);
                let p2 = ocs_xy(so.normal.z, so.fourth_corner.x, so.fourth_corner.y);
                let p3 = ocs_xy(so.normal.z, so.third_corner.x, so.third_corner.y);
                let quad = vec![
                    mat.apply(p0.0, p0.1),
                    mat.apply(p1.0, p1.1),
                    mat.apply(p2.0, p2.1),
                    mat.apply(p3.0, p3.1),
                ];
                self.fill_world_polys(&[quad], fill_rgb, alpha_u8);
            }
            EntityType::Face3D(f) => {
                let pts = vec![
                    mat.apply(f.first_corner.x, f.first_corner.y),
                    mat.apply(f.second_corner.x, f.second_corner.y),
                    mat.apply(f.third_corner.x, f.third_corner.y),
                    mat.apply(f.fourth_corner.x, f.fourth_corner.y),
                ];
                self.stroke_world_pts_dashed(&pts, true, rgb, lw_mul, dash);
            }
            EntityType::Hatch(h) => {
                if self.subpixel_cull && h.paths.len() > 2048 {
                    return;
                }
                let mut loops: Vec<Vec<(f64, f64)>> = Vec::new();
                let mut ocs_xmin = f64::INFINITY;
                let mut ocs_ymin = f64::INFINITY;
                let mut ocs_xmax = f64::NEG_INFINITY;
                let mut ocs_ymax = f64::NEG_INFINITY;
                let mut push_ocs = |lx: f64, ly: f64, pts: &mut Vec<(f64, f64)>| {
                    ocs_xmin = ocs_xmin.min(lx);
                    ocs_ymin = ocs_ymin.min(ly);
                    ocs_xmax = ocs_xmax.max(lx);
                    ocs_ymax = ocs_ymax.max(ly);
                    let (ox, oy) = ocs_xy(h.normal.z, lx, ly);
                    pts.push(mat.apply(ox, oy));
                };
                for path in h.paths.iter().take(2048) {
                    let mut pts: Vec<(f64, f64)> = Vec::new();
                    for edge in &path.edges {
                        match edge {
                            BoundaryEdge::Line(le) => {
                                if pts.is_empty() {
                                    push_ocs(le.start.x, le.start.y, &mut pts);
                                }
                                push_ocs(le.end.x, le.end.y, &mut pts);
                            }
                            BoundaryEdge::Polyline(pe) => {
                                if pe.vertices.len() >= 2 {
                                    let n = pe.vertices.len();
                                    let segs = if pe.is_closed { n } else { n - 1 };
                                    let mut local = Vec::with_capacity(n + 4);
                                    local.push((pe.vertices[0].x, pe.vertices[0].y));
                                    for i in 0..segs {
                                        let v0 = &pe.vertices[i];
                                        let v1 = &pe.vertices[(i + 1) % n];
                                        append_bulge_arc(&mut local, (v0.x, v0.y), (v1.x, v1.y), v0.z, px_scale);
                                    }
                                    for (lx, ly) in local {
                                        push_ocs(lx, ly, &mut pts);
                                    }
                                }
                            }
                            BoundaryEdge::CircularArc(ca) => {
                                let mut sweep = (ca.end_angle - ca.start_angle).rem_euclid(TAU);
                                if sweep < 1e-6 {
                                    sweep = TAU;
                                }
                                let steps = ((sweep * 8.0).ceil() as usize).clamp(3, 24);
                                for s in 0..=steps {
                                    let a = if ca.counter_clockwise {
                                        ca.start_angle + sweep * (s as f64) / (steps as f64)
                                    } else {
                                        -ca.start_angle - sweep * (s as f64) / (steps as f64)
                                    };
                                    push_ocs(ca.center.x + ca.radius * a.cos(), ca.center.y + ca.radius * a.sin(), &mut pts);
                                }
                            }
                            BoundaryEdge::EllipticArc(ea) => {
                                let a_len = ea.major_axis_endpoint.x.hypot(ea.major_axis_endpoint.y);
                                if a_len > 1e-9 {
                                    let b_len = a_len * ea.minor_axis_ratio.abs();
                                    let rot = ea.major_axis_endpoint.y.atan2(ea.major_axis_endpoint.x);
                                    let (cr, sr) = (rot.cos(), rot.sin());
                                    let mut sweep = (ea.end_angle - ea.start_angle).rem_euclid(TAU);
                                    if sweep < 1e-6 {
                                        sweep = TAU;
                                    }
                                    let steps = ((sweep * 8.0).ceil() as usize).clamp(4, 24);
                                    for s in 0..=steps {
                                        let t = if ea.counter_clockwise {
                                            ea.start_angle + sweep * (s as f64) / (steps as f64)
                                        } else {
                                            -ea.start_angle - sweep * (s as f64) / (steps as f64)
                                        };
                                        let ex = a_len * t.cos();
                                        let ey = b_len * t.sin();
                                        push_ocs(ea.center.x + ex * cr - ey * sr, ea.center.y + ex * sr + ey * cr, &mut pts);
                                    }
                                }
                            }
                            BoundaryEdge::Spline(se) => {
                                for cp in &se.control_points {
                                    push_ocs(cp.x, cp.y, &mut pts);
                                }
                            }
                        }
                    }
                    if pts.len() >= 3 {
                        loops.push(pts);
                    }
                }
                if !loops.is_empty() {
                    let fill_rule = match h.style {
                        HatchStyleType::Ignore => FillRule::Winding,
                        _ => FillRule::EvenOdd,
                    };
                    if h.is_solid || h.gradient_color.enabled {
                        let fill_rgb = if h.gradient_color.enabled && !h.gradient_color.colors.is_empty() {
                            self.lut.resolve_fill(h.gradient_color.colors[0].color, &c.layer, self.layer_states, parent_rgb)
                        } else {
                            self.lut.resolve_fill(c.color, &c.layer, self.layer_states, parent_rgb)
                        };
                        self.fill_world_polys_rule(&loops, fill_rgb, alpha_u8, fill_rule);
                    } else if let Some(pat_segs) = generate_hatch_pattern_segments(
                        h,
                        (ocs_xmin, ocs_ymin, ocs_xmax, ocs_ymax),
                        px_scale,
                        2500,
                    ) {
                        let mut bpb = PathBuilder::new();
                        let mut any_b = false;
                        for pts in &loops {
                            if pts.len() < 3 {
                                continue;
                            }
                            let (x0, y0) = self.proj.to_px(pts[0].0, pts[0].1);
                            if !x0.is_finite() || !y0.is_finite() {
                                continue;
                            }
                            bpb.move_to(x0, y0);
                            for &(wx, wy) in &pts[1..pts.len().min(65536)] {
                                let (px, py) = self.proj.to_px(wx, wy);
                                if px.is_finite() && py.is_finite() {
                                    bpb.line_to(px, py);
                                }
                            }
                            bpb.close();
                            any_b = true;
                        }
                        if any_b {
                            if let Some(bpath) = bpb.finish() {
                                if let Some(mut hmask) = Mask::new(self.pixmap.width(), self.pixmap.height()) {
                                    hmask.fill_path(&bpath, fill_rule, true, Transform::identity());
                                    if let Some(ref outer) = self.clip_mask {
                                        for (m, &o) in hmask.data_mut().iter_mut().zip(outer.data().iter()) {
                                            *m = ((*m as u16 * o as u16) / 255) as u8;
                                        }
                                    }
                                    let mut lpb = PathBuilder::new();
                                    let mut any_l = false;
                                    for ((x0, y0), (x1, y1)) in pat_segs {
                                        let (ox0, oy0) = ocs_xy(h.normal.z, x0, y0);
                                        let (ox1, oy1) = ocs_xy(h.normal.z, x1, y1);
                                        let (wx0, wy0) = mat.apply(ox0, oy0);
                                        let (wx1, wy1) = mat.apply(ox1, oy1);
                                        let (px0, py0) = self.proj.to_px(wx0, wy0);
                                        let (px1, py1) = self.proj.to_px(wx1, wy1);
                                        if px0.is_finite() && py0.is_finite() && px1.is_finite() && py1.is_finite() {
                                            lpb.move_to(px0, py0);
                                            lpb.line_to(px1, py1);
                                            any_l = true;
                                        }
                                    }
                                    if any_l {
                                        if let Some(lpath) = lpb.finish() {
                                            let mut paint = Paint::default();
                                            paint.set_color(SkColor::from_rgba8(rgb.0, rgb.1, rgb.2, alpha_u8));
                                            paint.anti_alias = true;
                                            let st = Stroke {
                                                width: (self.stroke_w * 0.62).max(0.45),
                                                line_cap: LineCap::Butt,
                                                ..Stroke::default()
                                            };
                                            self.pixmap.stroke_path(&lpath, &paint, &st, Transform::identity(), Some(&hmask));
                                            self.drawn += 1;
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        self.fill_world_polys(&loops, rgb, 36);
                    }
                }
            }
            EntityType::Leader(ld) if ld.vertices.len() >= 2 => {
                let wpts: Vec<(f64, f64)> = ld
                    .vertices
                    .iter()
                    .map(|v| {
                        let (ox, oy) = ocs_xy(ld.normal.z, v.x, v.y);
                        mat.apply(ox, oy)
                    })
                    .collect();
                self.stroke_world_pts(&wpts, false, rgb, 1.0);
            }
            EntityType::MultiLeader(ml) => {
                for root in &ml.context.leader_roots {
                    let conn = mat.apply(root.connection_point.x, root.connection_point.y);
                    for line in &root.lines {
                        let mut wpts: Vec<(f64, f64)> = line.points.iter().map(|p| mat.apply(p.x, p.y)).collect();
                        if !wpts.is_empty() {
                            let last = wpts[wpts.len() - 1];
                            if (last.0 - conn.0).hypot(last.1 - conn.1) > 1e-6 {
                                wpts.push(conn);
                            }
                            if wpts.len() >= 2 {
                                self.stroke_world_pts(&wpts, false, rgb, 1.0);
                            }
                        }
                    }
                    let ld = root.landing_distance.abs();
                    if ld > 1e-6 {
                        let end = mat.apply(root.connection_point.x + root.direction.x * ld, root.connection_point.y + root.direction.y * ld);
                        self.stroke_world_pts(&[conn, end], false, rgb, 1.0);
                    }
                }
                let txt = strip_mtext_formatting(&ml.context.text_string);
                if !txt.is_empty() {
                    let (wx, wy) = mat.apply(ml.context.text_location.x, ml.context.text_location.y);
                    let eff_rot = effective_text_rot(ml.context.text_rotation, ml.context.text_normal.z, &mat);
                    self.draw_text_styled(&txt, wx, wy, ml.context.text_height * mat.scale_est(), eff_rot, 0.78, 0.0, 0.5, rgb);
                }
            }
            EntityType::Dimension(d) => {
                let base = d.base();
                if !base.block_name.is_empty() && self.doc.block_records.get(&base.block_name).is_some() {
                    self.draw_block(&base.block_name, mat, rgb, &lt_name, eff_layer, depth, stack);
                } else {
                    let ov = decode_cad_text_rs(&base.text).trim().to_string();
                    let m = d.measurement();
                    let shown = if m.is_finite() {
                        format_dim_override_text(&ov, m)
                    } else if !ov.is_empty() && ov != "<>" {
                        ov
                    } else {
                        String::new()
                    };
                    if !shown.is_empty() {
                        let (wx, wy) = mat.apply(base.text_middle_point.x, base.text_middle_point.y);
                        let eff_rot = effective_text_rot(base.text_rotation, base.normal.z, &mat);
                        self.draw_text_styled(&shown, wx, wy, 2.5 * mat.scale_est(), eff_rot, 0.8, 0.5, 0.5, rgb);
                    }
                }
            }
            EntityType::Table(tb) => {
                let has_blk = !tb.block_name.is_empty()
                    && self
                        .doc
                        .block_records
                        .get(&tb.block_name)
                        .map(|br| !br.entity_handles.is_empty())
                        .unwrap_or(false);
                if has_blk {
                    let tmat = mat.mul(&Mat2D::from_insert(tb.insertion_point.x, tb.insertion_point.y, 1.0, 1.0, 0.0));
                    self.draw_block(&tb.block_name, tmat, rgb, &lt_name, eff_layer, depth, stack);
                } else if let Some(layout) = MergedTableLayout::from_table(tb) {
                    for (x0, x1, y) in layout.horiz_segments() {
                        self.stroke_world_pts(&[mat.apply(x0, y), mat.apply(x1, y)], false, rgb, 0.85);
                    }
                    for (x, y0, y1) in layout.vert_segments() {
                        self.stroke_world_pts(&[mat.apply(x, y0), mat.apply(x, y1)], false, rgb, 0.85);
                    }
                    let base_ch = layout.base_text_height(tb);
                    for (ri, row) in tb.rows.iter().enumerate() {
                        for (ci, cell) in row.cells.iter().enumerate() {
                            let Some((rx0, ry_top, rx1, ry_bot)) = layout.anchor_rect(ri, ci) else {
                                continue;
                            };
                            let ctxt = resolve_table_cell_text(self.doc, cell);
                            if !ctxt.is_empty() {
                                let cw = (rx1 - rx0).abs().max(1.0);
                                let rh = (ry_top - ry_bot).abs().max(1.0);
                                let cx = 0.5 * (rx0 + rx1);
                                let cy = 0.5 * (ry_top + ry_bot);
                                let wf = 0.80f64;
                                let (eff_ch, wrapped) = fit_table_cell_lines(&ctxt, cw, rh, base_ch, wf);
                                let line_step = eff_ch * 1.24;
                                let n_l = wrapped.len() as f64;
                                for (li, line) in wrapped.iter().enumerate() {
                                    let dy = ((n_l - 1.0) * 0.5 - (li as f64)) * line_step;
                                    let (wx, wy) = mat.apply(cx, cy + dy);
                                    self.draw_text_styled(line, wx, wy, eff_ch * mat.scale_est(), 0.0, wf, 0.5, 0.5, rgb);
                                }
                            }
                        }
                    }
                }
            }
            EntityType::Text(t) => {
                let underlined = cad_text_has_underline(&t.value);
                let font_name = self.style_font_name(&t.style);
                let txt = decode_cad_text_with_font_rs(&t.value, font_name).trim().to_string();
                if !txt.is_empty() {
                    let v_align_default = match t.vertical_alignment {
                        TextVerticalAlignment::Top => 1.0f32,
                        TextVerticalAlignment::Middle => 0.5f32,
                        _ => 0.0f32,
                    };
                    let (base_wf, eff_h) = resolve_style_wf_h(self.text_styles, &t.style, Some(t.width_factor), t.height, 0.88);
                    let (wf, align_x, align_y) = match t.horizontal_alignment {
                        TextHorizontalAlignment::Center => (base_wf, 0.5f32, v_align_default),
                        TextHorizontalAlignment::Middle => (base_wf, 0.5f32, 0.5f32),
                        TextHorizontalAlignment::Right => (base_wf, 1.0f32, v_align_default),
                        TextHorizontalAlignment::Fit | TextHorizontalAlignment::Aligned => {
                            let p0 = t.insertion_point;
                            let p1 = t.alignment_point.unwrap_or(p0);
                            let span = (p1.x - p0.x).hypot(p1.y - p0.y);
                            let n_ch = txt.chars().count().max(1) as f64;
                            let fit_wf = if span > 1e-3 && eff_h > 1e-6 {
                                (span / (n_ch * eff_h * 0.92)).clamp(0.4, 1.4)
                            } else {
                                base_wf
                            };
                            (fit_wf, 0.0f32, v_align_default)
                        }
                        _ => (base_wf, 0.0f32, v_align_default),
                    };
                    let (ox, oy) = text_anchor_ocs(t);
                    let (wx, wy) = mat.apply(ox, oy);
                    let eff_rot = effective_text_rot(t.rotation, t.normal.z, &mat);
                    self.draw_text_with_style(
                        Some(&t.style),
                        &txt,
                        wx,
                        wy,
                        eff_h * mat.scale_est(),
                        eff_rot,
                        wf,
                        align_x,
                        align_y,
                        underlined,
                        rgb,
                    );
                }
            }
            EntityType::MText(m) => {
                let underlined = cad_text_has_underline(&m.value);
                let font_name = self.style_font_name(&m.style);
                let raw = decode_cad_text_with_font_rs(&m.value, font_name);
                let (base_wf, base_h) = resolve_style_wf_h(self.text_styles, &m.style, None, m.height, 0.78);
                let (h_eff, wf) = parse_mtext_leading_hw(&raw, base_h, base_wf);
                let mtext_rgb = if let Some(aci) = extract_mtext_inline_aci(&raw) {
                    let oc = match aci {
                        0 => Color::ByBlock,
                        256 => Color::ByLayer,
                        idx => Color::from_index(idx),
                    };
                    self.lut.resolve(oc, eff_layer, self.layer_states, parent_rgb)
                } else {
                    rgb
                };
                let mut lines: Vec<String> = Vec::new();
                for part in raw.replace("\\p", "\\P").split("\\P") {
                    let clean = strip_mtext_formatting_with_font(part, font_name);
                    if !clean.is_empty() {
                        lines.push(clean);
                    }
                }
                if lines.is_empty() {
                    return;
                }
                let lines: Vec<String> = lines.into_iter().take(48).collect();
                let (align_x, v_mode) = match m.attachment_point {
                    AttachmentPoint::TopLeft => (0.0f32, 0u8),
                    AttachmentPoint::TopCenter => (0.5f32, 0u8),
                    AttachmentPoint::TopRight => (1.0f32, 0u8),
                    AttachmentPoint::MiddleLeft => (0.0f32, 1u8),
                    AttachmentPoint::MiddleCenter => (0.5f32, 1u8),
                    AttachmentPoint::MiddleRight => (1.0f32, 1u8),
                    AttachmentPoint::BottomLeft => (0.0f32, 2u8),
                    AttachmentPoint::BottomCenter => (0.5f32, 2u8),
                    AttachmentPoint::BottomRight => (1.0f32, 2u8),
                };
                let h_world = h_eff * mat.scale_est();
                let line_step = h_eff * 1.32;
                let n_lines = lines.len() as f64;
                let cr = m.rotation.cos();
                let sr = m.rotation.sin();
                let eff_rot = effective_text_rot(m.rotation, m.normal.z, &mat);
                for (li, line) in lines.iter().enumerate() {
                    let local_dy = match v_mode {
                        0 => -((li as f64) + 0.5) * line_step,
                        1 => ((n_lines - 1.0) * 0.5 - (li as f64)) * line_step,
                        _ => ((n_lines - 1.0) - (li as f64) + 0.5) * line_step,
                    };
                    let lx = m.insertion_point.x - local_dy * sr;
                    let ly = m.insertion_point.y + local_dy * cr;
                    let (wx, wy) = mat.apply(lx, ly);
                    self.draw_text_with_style(
                        Some(&m.style),
                        line,
                        wx,
                        wy,
                        h_world,
                        eff_rot,
                        wf,
                        align_x,
                        0.5,
                        underlined,
                        mtext_rgb,
                    );
                }
            }
            EntityType::AttributeEntity(att) => self.draw_attribute(att, mat, parent_rgb, parent_layer),
            EntityType::Tolerance(tol) => {
                let txt = strip_mtext_formatting(&tol.text);
                if !txt.is_empty() {
                    let (wx, wy) = mat.apply(tol.insertion_point.x, tol.insertion_point.y);
                    let rot = effective_text_rot(
                        tol.direction.y.atan2(tol.direction.x),
                        tol.normal.z,
                        &mat,
                    );
                    self.draw_text_styled(&txt, wx, wy, 3.0 * mat.scale_est(), rot, 0.85, 0.0, 0.5, rgb);
                }
            }
            EntityType::Point(pt) => {
                let (wx, wy) = mat.apply(pt.location.x, pt.location.y);
                let d = 1.6 / self.proj.px_scale().max(1e-9);
                self.stroke_world_pts(&[(wx - d, wy), (wx + d, wy)], false, rgb, 0.75);
                self.stroke_world_pts(&[(wx, wy - d), (wx, wy + d)], false, rgb, 0.75);
            }
            EntityType::Mesh(_)
            | EntityType::PolyfaceMesh(_)
            | EntityType::PolygonMesh(_) => {
                let edges = collect_mesh_wireframe_edges(e);
                for (p0, p1) in edges {
                    self.stroke_world_pts_dashed(
                        &[mat.apply(p0.0, p0.1), mat.apply(p1.0, p1.1)],
                        false,
                        rgb,
                        lw_mul,
                        dash.clone(),
                    );
                }
            }
            EntityType::RasterImage(img) => {
                let w_px = img.size.x;
                let h_px = img.size.y;
                if w_px.is_finite() && h_px.is_finite() && w_px > 0.0 && h_px > 0.0 {
                    let ux = img.u_vector.x * w_px;
                    let uy = img.u_vector.y * w_px;
                    let vx = img.v_vector.x * h_px;
                    let vy = img.v_vector.y * h_px;
                    let p0 = mat.apply(img.insertion_point.x, img.insertion_point.y);
                    let p1 = mat.apply(img.insertion_point.x + ux, img.insertion_point.y + uy);
                    let p2 = mat.apply(img.insertion_point.x + ux + vx, img.insertion_point.y + uy + vy);
                    let p3 = mat.apply(img.insertion_point.x + vx, img.insertion_point.y + vy);
                    let border_rgb = (138, 152, 172);
                    let cross_rgb = (206, 214, 224);
                    let bdash = StrokeDash::new(vec![6.0, 4.0], 0.0);
                    self.stroke_world_pts_dashed(&[p0, p1, p2, p3], true, border_rgb, 1.0, bdash);
                    self.stroke_world_pts(&[p0, p2], false, cross_rgb, 0.7);
                    self.stroke_world_pts(&[p1, p3], false, cross_rgb, 0.7);
                }
            }
            EntityType::Extended(_) | EntityType::Unknown(_) => {
                if let Some(pf) = extract_proxy_fallback(e) {
                    if !pf.polylines.is_empty() || !pf.texts.is_empty() {
                        for poly in &pf.polylines {
                            if poly.len() >= 2 {
                                let wpts: Vec<(f64, f64)> =
                                    poly.iter().map(|&(x, y)| mat.apply(x, y)).collect();
                                self.stroke_world_pts_dashed(&wpts, false, rgb, lw_mul, dash.clone());
                            }
                        }
                        let eff_rot = effective_text_rot(0.0, 1.0, &mat);
                        for (tx, ty, th, txt) in &pf.texts {
                            let trimmed = txt.trim();
                            if !trimmed.is_empty() {
                                let (wx, wy) = mat.apply(*tx, *ty);
                                self.draw_text_styled(
                                    trimmed,
                                    wx,
                                    wy,
                                    th.abs().max(1.0) * mat.scale_est(),
                                    eff_rot,
                                    0.85,
                                    0.0,
                                    0.0,
                                    rgb,
                                );
                            }
                        }
                    } else if let Some(((x0, y0), (x1, y1))) = pf.bounds {
                        let corners = [
                            mat.apply(x0, y0),
                            mat.apply(x1, y0),
                            mat.apply(x1, y1),
                            mat.apply(x0, y1),
                        ];
                        self.stroke_world_pts_dashed(&corners, true, rgb, lw_mul, dash);
                    }
                }
            }
            EntityType::Wipeout(w) => {
                let verts = w.world_boundary_vertices();
                if verts.len() >= 3 {
                    let poly: Vec<(f64, f64)> = verts.iter().map(|v| mat.apply(v.x, v.y)).collect();
                    let bg_rgb = if self.lut.theme == ThemeMode::Dark { (0, 0, 0) } else { (255, 255, 255) };
                    self.fill_world_polys(&[poly], bg_rgb, 255);
                }
            }
            EntityType::Insert(ins) => {
                let old_mask = self.clip_mask.clone();
                if let Some((cx0, cy0, cx1, cy1)) =
                    resolve_insert_xclip_wcs_indexed(self.doc, self.xclip_map, ins)
                {
                    let corners = [
                        mat.apply(cx0, cy0),
                        mat.apply(cx1, cy0),
                        mat.apply(cx1, cy1),
                        mat.apply(cx0, cy1),
                    ];
                    if let Some(m) = self.build_quad_clip_mask(corners) {
                        self.clip_mask = Some(m);
                    }
                }
                let mir = if ins.normal.z < -0.999 { -1.0 } else { 1.0 };
                let cols = ins.column_count.max(1).min(100) as usize;
                let rows = ins.row_count.max(1).min(100) as usize;
                let cr = ins.rotation.cos();
                let sr = ins.rotation.sin();
                let eff_sx = mir * ins.x_scale();
                let eff_rot = mir * ins.rotation;
                for r in 0..rows {
                    for c in 0..cols {
                        let gx = (c as f64) * ins.column_spacing;
                        let gy = (r as f64) * ins.row_spacing;
                        let ox = mir * (ins.insert_point.x + gx * cr - gy * sr);
                        let oy = ins.insert_point.y + gx * sr + gy * cr;
                        let sub_mat = mat.mul(&Mat2D::from_insert(ox, oy, eff_sx, ins.y_scale(), eff_rot));
                        self.draw_block(&ins.block_name, sub_mat, rgb, &lt_name, eff_layer, depth, stack);
                    }
                }
                self.clip_mask = old_mask;
                for att in &ins.attributes {
                    self.draw_attribute(att, mat, rgb, eff_layer);
                }
            }
            _ => {}
        }
    }
}

fn encode_tile_bytes(pixmap: &Pixmap, format: &str) -> Result<Vec<u8>, String> {
    if format == "png" {
        pixmap
            .encode_png()
            .map_err(|e| format!("tile png encode failed: {e}"))
    } else {
        let w = pixmap.width() as u16;
        let h = pixmap.height() as u16;
        let src = pixmap.data();
        let mut rgb = Vec::with_capacity((w as usize) * (h as usize) * 3);
        for px in src.chunks_exact(4) {
            rgb.push(px[0]);
            rgb.push(px[1]);
            rgb.push(px[2]);
        }
        let mut buf = Vec::with_capacity(32768);
        Encoder::new(&mut buf, 84)
            .encode(&rgb, w, h, ColorType::Rgb)
            .map_err(|e| format!("tile jpeg encode failed: {e}"))?;
        Ok(buf)
    }
}

// ---------------------------------------------------------------------------
// 5. Public Outcome & Tile Pyramid Entry Point (`generate_tiles_rs`)
// ---------------------------------------------------------------------------

#[derive(Serialize, Clone, Debug)]
pub struct TileLabelEntry {
    pub z: u32,
    pub x: u32,
    pub y: u32,
    pub path: String,
    pub label_count: usize,
    pub labels: Vec<String>,
}

#[derive(Serialize, Clone, Debug)]
pub struct TilePyramidOutcome {
    pub ok: bool,
    pub out_dir: String,
    pub tilemap_path: String,
    pub index_html_path: String,
    pub mode: String,
    pub layout: String,
    pub theme: String,
    pub format: String,
    pub tile_size: u32,
    pub min_zoom: u32,
    pub max_zoom: u32,
    pub tile_count: usize,
    pub skipped_empty_tiles: usize,
    pub capped_by_max_tiles: bool,
    pub bounds: [f64; 4],
    pub cad_bbox: [f64; 4],
    pub wgs84_bbox: Option<[f64; 4]>,
    pub mercator_bbox: Option<[f64; 4]>,
    pub epsg: Option<u32>,
    pub geodata: Option<GeoDataInfo>,
    pub indexed_entities: usize,
    pub indexed_labels: usize,
    pub elapsed_ms: u64,
}

fn build_leaflet_html(outcome: &TilePyramidOutcome) -> String {
    let meta_json = serde_json::to_string(outcome).unwrap_or_else(|_| "{}".to_string());
    let title = format!("CAD Tile Pyramid ({}) — maiyulao-cad", outcome.mode);
    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1.0">
<title>{title}</title>
<link id="leaflet-css" rel="stylesheet" href="https://unpkg.com/leaflet@1.9.4/dist/leaflet.css" crossorigin="">
<style>
  html, body, #map {{ margin: 0; padding: 0; width: 100%; height: 100%; background: #14181f; font-family: system-ui, -apple-system, sans-serif; }}
  .hud {{ position: fixed; z-index: 1000; background: rgba(20, 24, 31, 0.88); color: #eef2f7; padding: 8px 12px; border-radius: 8px; font-size: 12px; border: 1px solid rgba(255,255,255,0.12); backdrop-filter: blur(6px); }}
  #hud-info {{ bottom: 12px; left: 12px; font-variant-numeric: tabular-nums; }}
  #hud-ctrl {{ top: 12px; right: 12px; display: flex; gap: 10px; align-items: center; }}
  #hud-ctrl button {{ background: #2b3545; color: #eef2f7; border: 1px solid #425066; border-radius: 5px; padding: 4px 9px; cursor: pointer; font-size: 12px; }}
  #hud-ctrl button:hover {{ background: #3b495f; }}
  .badge {{ background: #2563eb; color: #fff; padding: 2px 6px; border-radius: 4px; font-weight: 600; }}
  #offline-wrap {{ display: none; width: 100%; height: 100%; position: relative; background: #1b2029; color: #dce3ec; }}
  #offline-banner {{ position: fixed; top: 12px; left: 12px; z-index: 1001; background: #92400e; color: #fef3c7; padding: 8px 12px; border-radius: 6px; font-size: 12px; }}
  #offline-canvas {{ width: 100%; height: 100%; display: block; cursor: grab; }}
</style>
</head>
<body>
<div id="map"></div>
<div id="offline-wrap">
  <div id="offline-banner">Offline fallback canvas active (Leaflet CDN unreachable). Drag to pan, wheel/buttons to zoom.</div>
  <canvas id="offline-canvas"></canvas>
</div>
<div id="hud-ctrl" class="hud">
  <span class="badge" id="zoom-badge">Z {min_z}</span>
  <span id="extra-ctrl"></span>
</div>
<div id="hud-info" class="hud">Hover map for coordinates...</div>

<script>
const TILE_META = {meta_json};
(function() {{
  const zoomBadge = document.getElementById('zoom-badge');
  const hudInfo = document.getElementById('hud-info');
  const extraCtrl = document.getElementById('extra-ctrl');
  const ext = TILE_META.format || 'png';

  function initOfflineFallback() {{
    document.getElementById('map').style.display = 'none';
    const wrap = document.getElementById('offline-wrap');
    wrap.style.display = 'block';
    const cv = document.getElementById('offline-canvas');
    const ctx = cv.getContext('2d');
    let z = TILE_META.min_zoom;
    let panX = 0, panY = 0, dragging = false, lx = 0, ly = 0;
    const imgCache = new Map();

    extraCtrl.innerHTML = '<button id="z-minus">-</button><button id="z-plus">+</button>';
    document.getElementById('z-minus').onclick = () => {{ z = Math.max(TILE_META.min_zoom, z - 1); draw(); }};
    document.getElementById('z-plus').onclick = () => {{ z = Math.min(TILE_META.max_zoom, z + 1); draw(); }};

    function resize() {{ cv.width = window.innerWidth; cv.height = window.innerHeight; draw(); }}
    window.addEventListener('resize', resize);
    cv.addEventListener('mousedown', e => {{ dragging = true; lx = e.clientX; ly = e.clientY; }});
    window.addEventListener('mouseup', () => dragging = false);
    window.addEventListener('mousemove', e => {{
      if (dragging) {{ panX += e.clientX - lx; panY += e.clientY - ly; lx = e.clientX; ly = e.clientY; draw(); }}
    }});
    cv.addEventListener('wheel', e => {{
      e.preventDefault();
      z = Math.max(TILE_META.min_zoom, Math.min(TILE_META.max_zoom, z + (e.deltaY < 0 ? 1 : -1)));
      draw();
    }}, {{ passive: false }});

    function draw() {{
      zoomBadge.textContent = 'Z ' + z + ' (offline)';
      ctx.fillStyle = TILE_META.theme === 'dark' ? '#000' : '#fff';
      ctx.fillRect(0, 0, cv.width, cv.height);
      const ts = TILE_META.tile_size || 256;
      if (TILE_META.mode === 'local_deepzoom') {{
        const grid = Math.pow(2, z);
        const total = grid * ts;
        const ox = (cv.width - total) / 2 + panX;
        const oy = (cv.height - total) / 2 + panY;
        for (let tx = 0; tx < grid; tx++) {{
          for (let ty = 0; ty < grid; ty++) {{
            const url = './' + z + '/' + tx + '/' + ty + '.' + ext;
            if (!imgCache.has(url)) {{
              const im = new Image();
              im.onload = () => draw();
              im.onerror = () => imgCache.set(url, null);
              imgCache.set(url, im);
              im.src = url;
            }}
            const im = imgCache.get(url);
            if (im && im.complete && im.naturalWidth > 0) {{
              ctx.drawImage(im, ox + tx * ts, oy + ty * ts, ts, ts);
            }}
          }}
        }}
      }}
      hudInfo.textContent = 'Mode: ' + TILE_META.mode + ' | Tiles: ' + TILE_META.tile_count + ' | Zoom: ' + TILE_META.min_zoom + '..' + TILE_META.max_zoom;
    }}
    resize();
  }}

  function initLeaflet() {{
    if (typeof L === 'undefined') {{ initOfflineFallback(); return; }}
    const ts = TILE_META.tile_size || 256;
    if (TILE_META.mode === 'geo_xyz' && TILE_META.wgs84_bbox) {{
      const b = TILE_META.wgs84_bbox;
      const bounds = L.latLngBounds([b[1], b[0]], [b[3], b[2]]);
      const map = L.map('map', {{ minZoom: 1, maxZoom: Math.max(22, TILE_META.max_zoom + 2) }});

      const osm = L.tileLayer('https://tile.openstreetmap.org/{{z}}/{{x}}/{{y}}.png', {{
        maxZoom: 22, maxNativeZoom: 19, attribution: '&copy; OpenStreetMap'
      }});
      const gaodeRoad = L.tileLayer('https://webrd0{{s}}.is.autonavi.com/appmaptile?lang=zh_cn&size=1&scale=1&style=8&x={{x}}&y={{y}}&z={{z}}', {{
        subdomains: '1234', maxZoom: 22, maxNativeZoom: 18, attribution: '&copy; Gaode'
      }});
      const gaodeSat = L.tileLayer('https://webst0{{s}}.is.autonavi.com/appmaptile?style=6&x={{x}}&y={{y}}&z={{z}}', {{
        subdomains: '1234', maxZoom: 22, maxNativeZoom: 18, attribution: '&copy; Gaode Sat'
      }});
      const carto = L.tileLayer('https://{{s}}.basemaps.cartocdn.com/light_all/{{z}}/{{x}}/{{y}}{{r}}.png', {{
        subdomains: 'abcd', maxZoom: 22, maxNativeZoom: 19, attribution: '&copy; CARTO'
      }});
      osm.addTo(map);

      const cadLayer = L.tileLayer('./{{z}}/{{x}}/{{y}}.' + ext, {{
        tileSize: ts, minZoom: TILE_META.min_zoom, maxZoom: 22, maxNativeZoom: TILE_META.max_zoom,
        bounds: bounds, noWrap: true, opacity: 0.92, zIndex: 500
      }}).addTo(map);

      L.control.layers({{ 'OpenStreetMap': osm, 'Gaode Road': gaodeRoad, 'Gaode Satellite': gaodeSat, 'Carto Light': carto }}, {{ 'CAD Overlay': cadLayer }}).addTo(map);
      map.fitBounds(bounds);

      extraCtrl.innerHTML = 'Opacity <input id="op-slider" type="range" min="0" max="100" value="92" style="width:90px"> <span id="op-val">92%</span>';
      document.getElementById('op-slider').addEventListener('input', e => {{
        const v = Number(e.target.value);
        cadLayer.setOpacity(v / 100);
        document.getElementById('op-val').textContent = v + '%';
      }});

      const epsgLabel = TILE_META.epsg ? ('EPSG:' + TILE_META.epsg) : 'GeoRSS ENU';
      const updateHUD = (ll) => {{
        zoomBadge.textContent = 'Z ' + map.getZoom();
        const coord = ll ? ('Lon ' + ll.lng.toFixed(6) + ', Lat ' + ll.lat.toFixed(6)) : 'Hover map';
        hudInfo.textContent = coord + ' | ' + epsgLabel + ' | Tiles: ' + TILE_META.tile_count;
      }};
      map.on('mousemove', e => updateHUD(e.latlng));
      map.on('zoomend', () => updateHUD(null));
      updateHUD(null);
    }} else {{
      const b = TILE_META.cad_bbox;
      const maxZ = TILE_META.max_zoom;
      const worldSize = ts * Math.pow(2, maxZ);
      const map = L.map('map', {{ crs: L.CRS.Simple, minZoom: TILE_META.min_zoom, maxZoom: maxZ + 2 }});
      const sw = map.unproject([0, worldSize], maxZ);
      const ne = map.unproject([worldSize, 0], maxZ);
      const bounds = L.latLngBounds(sw, ne);
      L.tileLayer('./{{z}}/{{x}}/{{y}}.' + ext, {{
        tileSize: ts, minZoom: TILE_META.min_zoom, maxZoom: maxZ + 2, maxNativeZoom: maxZ,
        bounds: bounds, noWrap: true
      }}).addTo(map);
      map.fitBounds(bounds);

      let gridGroup = null;
      extraCtrl.innerHTML = '<button id="grid-btn">Grid: OFF</button>';
      document.getElementById('grid-btn').onclick = () => {{
        const btn = document.getElementById('grid-btn');
        if (gridGroup) {{ map.removeLayer(gridGroup); gridGroup = null; btn.textContent = 'Grid: OFF'; return; }}
        gridGroup = L.layerGroup();
        const divs = 4;
        for (let i = 0; i <= divs; i++) {{
          const p = (i / divs) * worldSize;
          gridGroup.addLayer(L.polyline([map.unproject([p, 0], maxZ), map.unproject([p, worldSize], maxZ)], {{ color: '#38bdf8', weight: 1, opacity: 0.45 }}));
          gridGroup.addLayer(L.polyline([map.unproject([0, p], maxZ), map.unproject([worldSize, p], maxZ)], {{ color: '#38bdf8', weight: 1, opacity: 0.45 }}));
        }}
        gridGroup.addTo(map);
        btn.textContent = 'Grid: ON';
      }};

      const span = b[2] - b[0];
      const updateHUD = (ll) => {{
        zoomBadge.textContent = 'Z ' + map.getZoom();
        if (ll) {{
          const pt = map.project(ll, maxZ);
          const wx = b[0] + (pt.x / worldSize) * span;
          const wy = b[3] - (pt.y / worldSize) * span;
          hudInfo.textContent = 'CAD X: ' + wx.toFixed(3) + ', Y: ' + wy.toFixed(3) + ' | Tiles: ' + TILE_META.tile_count;
        }} else {{
          hudInfo.textContent = 'Local DeepZoom | Tiles: ' + TILE_META.tile_count;
        }}
      }};
      map.on('mousemove', e => updateHUD(e.latlng));
      map.on('zoomend', () => updateHUD(null));
      updateHUD(null);
    }}
  }}

  const s = document.createElement('script');
  s.src = 'https://unpkg.com/leaflet@1.9.4/dist/leaflet.js';
  s.crossOrigin = '';
  s.onload = initLeaflet;
  s.onerror = initOfflineFallback;
  document.body.appendChild(s);
}})();
</script>
</body>
</html>
"#,
        min_z = outcome.min_zoom
    )
}

fn collect_text_label_points(
    raw_items: &[RawTileItem<'_>],
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
) -> Vec<(f64, f64, String)> {
    let mut out = Vec::new();
    for item in raw_items {
        let mat = &item.mat;
        match item.source {
            TileSource::Entity(EntityType::Text(t)) => {
                let clean: String = decode_cad_text_rs(&t.value)
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if clean.is_empty() {
                    continue;
                }
                let (ox, oy) = text_anchor_ocs(t);
                let (wx, wy) = mat.apply(ox, oy);
                let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
                if rx.is_finite() && ry.is_finite() {
                    out.push((rx, ry, clean));
                }
            }
            TileSource::Entity(EntityType::MText(m)) => {
                let clean: String = strip_mtext_formatting(&m.value)
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if clean.is_empty() {
                    continue;
                }
                let (ox, oy) = ocs_xy(m.normal.z, m.insertion_point.x, m.insertion_point.y);
                let (wx, wy) = mat.apply(ox, oy);
                let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
                if rx.is_finite() && ry.is_finite() {
                    out.push((rx, ry, clean));
                }
            }
            _ => {}
        }
    }
    out
}

fn build_tiles_index(
    label_points: &[(f64, f64, String)],
    label_rtree: &RTree<GeomWithData<[f64; 2], usize>>,
    generated_tiles: &[(u32, u32, u32, (f64, f64, f64, f64))],
    fmt: &str,
) -> Vec<TileLabelEntry> {
    let mut index: Vec<TileLabelEntry> = Vec::with_capacity(generated_tiles.len());
    for &(z, x, y, bounds) in generated_tiles {
        let env = AABB::from_corners([bounds.0, bounds.1], [bounds.2, bounds.3]);
        let mut seen: HashSet<&str> = HashSet::new();
        let mut unique_labels: Vec<String> = Vec::new();
        for node in label_rtree.locate_in_envelope_intersecting(env) {
            let txt = label_points[node.data].2.as_str();
            if seen.insert(txt) {
                unique_labels.push(txt.to_string());
            }
        }
        let label_count = unique_labels.len();
        unique_labels.truncate(12);
        index.push(TileLabelEntry {
            z,
            x,
            y,
            path: format!("{z}/{x}/{y}.{fmt}"),
            label_count,
            labels: unique_labels,
        });
    }
    index.sort_by_key(|e| (e.z, e.x, e.y));
    index
}

/// Generate a multi-zoom Slippy XYZ (`geo_xyz`) or Local Deep-Zoom (`local_deepzoom`) tile pyramid
/// using an `rstar` R*-Tree spatial index and `rayon` multi-core parallel rasterization.
#[allow(clippy::too_many_arguments)]
pub fn generate_tiles_rs(
    path_str: &str,
    out_dir: &str,
    layout_arg: &str,
    auto_rotate: bool,
    theme: &str,
    min_zoom: u32,
    max_zoom: u32,
    tile_size: u32,
    format: &str,
    epsg_override: Option<u32>,
    font_path: Option<&str>,
    ctb_path: Option<&str>,
) -> Result<TilePyramidOutcome, String> {
    generate_tiles_with_shx_rs(
        path_str,
        out_dir,
        layout_arg,
        auto_rotate,
        theme,
        min_zoom,
        max_zoom,
        tile_size,
        format,
        epsg_override,
        font_path,
        ctb_path,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn generate_tiles_with_shx_rs(
    path_str: &str,
    out_dir: &str,
    layout_arg: &str,
    auto_rotate: bool,
    theme: &str,
    min_zoom: u32,
    max_zoom: u32,
    tile_size: u32,
    format: &str,
    epsg_override: Option<u32>,
    font_path: Option<&str>,
    ctb_path: Option<&str>,
    shx_dir: Option<&str>,
) -> Result<TilePyramidOutcome, String> {
    let t0 = Instant::now();
    let fmt = match format.to_ascii_lowercase().as_str() {
        "png" => "png",
        "jpg" | "jpeg" => "jpg",
        other => return Err(format!("UnsupportedTileFormat: '{other}' (expected 'png' or 'jpg')")),
    };
    let tile_size = tile_size.clamp(128, 1024);
    let min_z = min_zoom.min(22);
    let max_z = max_zoom.max(min_z).min(22);

    let path = Path::new(path_str);
    let (doc, _probe, _hit) = load_cached_doc(path)?;
    let layer_states = build_layer_states(&doc);
    let (raw_layout, _br_h, ents, _layouts) = resolve_active_layout(&doc, layout_arg, &layer_states)?;

    let geodata = extract_geodata_rs(&doc, Some(path));
    let georss_pt = geodata
        .as_ref()
        .and_then(|_| {
            doc.objects.values().find_map(|o| match o {
                ObjectType::GeoData(g) => parse_georss_point(&g.geo_rss_tag),
                _ => None,
            })
        })
        .or_else(|| {
            scan_dxf_geodata_file(path).and_then(|r| parse_georss_point(&r.geo_rss_tag))
        });

    let blk_bboxes = compute_block_bboxes(&doc, &layer_states);
    let xclip_map = XClipMap::from_doc(&doc);

    // Compute unrotated raw CAD bbox first so geographic-degree detection works cleanly
    let mut raw_boxes = Vec::new();
    for &e in &ents {
        if !entity_is_visible(e, &layer_states) {
            continue;
        }
        if let Some(eb) = entity_bbox_rotated_indexed(
            &doc,
            e,
            &blk_bboxes,
            Some(&xclip_map),
            1.0,
            0.0,
            false,
        ) {
            raw_boxes.push(eb);
        }
    }
    let raw_cad_bbox = if let Some(sb) = compute_smart_bbox_rs(&raw_boxes) {
        (sb.xmin, sb.ymin, sb.xmax, sb.ymax)
    } else {
        (0.0, 0.0, 100.0, 100.0)
    };

    let mapper = CadGeoMapper::from_inputs(geodata.as_ref(), georss_pt, epsg_override, raw_cad_bbox)?;
    let is_geo = mapper.is_some();

    let ucs_deg = if !is_geo && auto_rotate {
        detect_ucs_deg(&doc, &raw_layout, &ents, &layer_states)
    } else {
        0.0
    };
    let do_rot = ucs_deg.abs() > 1.0;
    let rad = -ucs_deg.to_radians();
    let (cos_a, sin_a) = (rad.cos(), rad.sin());

    let theme_mode = match theme {
        "dark" => ThemeMode::Dark,
        "bw" => ThemeMode::Bw,
        _ => ThemeMode::Light,
    };
    let ctb_map: Option<CtbMap> = ctb_path.map(|cp| parse_ctb_file(Path::new(cp))).filter(|m| !m.is_empty());
    let lut = PaletteLut::new_with_ctb(theme_mode, ctb_map.as_ref());
    let default_rgb = match theme_mode {
        ThemeMode::Dark => (232, 236, 242),
        _ => (22, 27, 34),
    };

    // Build flattened entity list + rotated world AABBs (expanding top-level INSERT if <= 8 ents)
    let vis_ents: Vec<&EntityType> = ents
        .iter()
        .copied()
        .filter(|e| entity_is_visible(e, &layer_states))
        .collect();
    let expand_top_inserts = vis_ents.len() <= 8;

    let mut raw_items: Vec<RawTileItem<'_>> = Vec::with_capacity(vis_ents.len());
    let mut smart_boxes = Vec::with_capacity(vis_ents.len());
    let mut ps_viewports = Vec::new();

    for &e in &vis_ents {
        if let EntityType::Viewport(vpe) = e {
            if !raw_layout.eq_ignore_ascii_case("Model") && is_renderable_ps_viewport(vpe) {
                ps_viewports.push(vpe);
            }
            continue;
        }
        if expand_top_inserts {
            if let EntityType::Insert(ins) = e {
                if resolve_insert_xclip_wcs_indexed(&doc, &xclip_map, ins).is_none() {
                    let mut stack = Vec::new();
                    let before = raw_items.len();
                    expand_insert_to_items(
                        &doc,
                        ins,
                        &layer_states,
                        &blk_bboxes,
                        &xclip_map,
                        &lut,
                        Mat2D::identity(),
                        default_rgb,
                        "continuous",
                        "",
                        cos_a,
                        sin_a,
                        do_rot,
                        0,
                        &mut stack,
                        &mut raw_items,
                    );
                    for item in &raw_items[before..] {
                        smart_boxes.push(item.world_bbox);
                    }
                    continue;
                }
            }
        }
        if let Some(wb) = entity_bbox_rotated_indexed(
            &doc,
            e,
            &blk_bboxes,
            Some(&xclip_map),
            cos_a,
            sin_a,
            do_rot,
        ) {
            smart_boxes.push(wb);
            raw_items.push(RawTileItem {
                source: TileSource::Entity(e),
                mat: Mat2D::identity(),
                parent_rgb: default_rgb,
                parent_lt: "continuous",
                parent_layer: "",
                world_bbox: wb,
                is_text_like: is_text_like_entity(e),
                vp_clip_world: None,
                vp_frozen_idx: None,
            });
        }
    }

    // Also index PaperSpace VIEWPORT contents if sheet is PaperSpace-only
    let mut vp_frozen_sets: Vec<HashSet<String>> = Vec::new();
    if !raw_layout.eq_ignore_ascii_case("Model") && !ps_viewports.is_empty() {
        let layer_name_by_handle: HashMap<Handle, String> = doc
            .layers
            .iter()
            .map(|ly| (ly.handle, ly.name.to_ascii_lowercase()))
            .collect();
        if let Some(br) = doc.block_records.get("*Model_Space") {
            let msp_ents: Vec<&EntityType> = br
                .entity_handles
                .iter()
                .filter_map(|h| doc.get_entity(*h))
                .filter(|e| entity_is_visible(e, &layer_states))
                .collect();
            for vpe in &ps_viewports {
                let hw = vpe.width * 0.5;
                let hh = vpe.height * 0.5;
                let vp_clip = (vpe.center.x - hw, vpe.center.y - hh, vpe.center.x + hw, vpe.center.y + hh);
                let mut frozen = HashSet::new();
                for fh in &vpe.frozen_layers {
                    if let Some(lname) = layer_name_by_handle.get(fh) {
                        frozen.insert(lname.clone());
                    }
                }
                let frozen_idx = if frozen.is_empty() {
                    None
                } else {
                    let idx = vp_frozen_sets.len();
                    vp_frozen_sets.push(frozen);
                    Some(idx)
                };
                smart_boxes.push(vp_clip);
                let vp_mat = viewport_model_to_paper_mat(vpe);
                for &me in &msp_ents {
                    if let Some(fi) = frozen_idx {
                        if vp_frozen_sets[fi].contains(&me.common().layer.to_ascii_lowercase()) {
                            continue;
                        }
                    }
                    if let Some(raw_b) = entity_raw_bbox_2d(me).or_else(|| {
                        entity_bbox_rotated_indexed(
                            &doc,
                            me,
                            &blk_bboxes,
                            Some(&xclip_map),
                            1.0,
                            0.0,
                            false,
                        )
                    }) {
                        let corners = [
                            vp_mat.apply(raw_b.0, raw_b.1),
                            vp_mat.apply(raw_b.2, raw_b.1),
                            vp_mat.apply(raw_b.2, raw_b.3),
                            vp_mat.apply(raw_b.0, raw_b.3),
                        ];
                        let (mut xmin, mut ymin, mut xmax, mut ymax) =
                            (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
                        for (cx, cy) in corners {
                            let (rx, ry) = if do_rot { rot_xy(cx, cy, cos_a, sin_a) } else { (cx, cy) };
                            xmin = xmin.min(rx);
                            ymin = ymin.min(ry);
                            xmax = xmax.max(rx);
                            ymax = ymax.max(ry);
                        }
                        if is_finite_box((xmin, ymin, xmax, ymax))
                            && !(xmax < vp_clip.0 || xmin > vp_clip.2 || ymax < vp_clip.1 || ymin > vp_clip.3)
                        {
                            let clipped = (
                                xmin.max(vp_clip.0),
                                ymin.max(vp_clip.1),
                                xmax.min(vp_clip.2),
                                ymax.min(vp_clip.3),
                            );
                            raw_items.push(RawTileItem {
                                source: TileSource::Entity(me),
                                mat: vp_mat,
                                parent_rgb: default_rgb,
                                parent_lt: "continuous",
                                parent_layer: "",
                                world_bbox: clipped,
                                is_text_like: is_text_like_entity(me),
                                vp_clip_world: Some(vp_clip),
                                vp_frozen_idx: frozen_idx,
                            });
                        }
                    }
                }
            }
        }
    }

    let cad_sb = compute_smart_bbox_rs(&smart_boxes);
    let cad_box = if let Some(sb) = cad_sb {
        let max_d = sb.width.max(sb.height).max(1e-9);
        let pad_x = (sb.width * 0.02).max(max_d * 0.005);
        let pad_y = (sb.height * 0.02).max(max_d * 0.005);
        (sb.xmin - pad_x, sb.ymin - pad_y, sb.xmax + pad_x, sb.ymax + pad_y)
    } else {
        raw_cad_bbox
    };

    // Collect visible TEXT/MTEXT labels in rotated CAD coords once and build spatial RTree
    let label_points = collect_text_label_points(&raw_items, do_rot, cos_a, sin_a);
    let label_rtree_nodes: Vec<GeomWithData<[f64; 2], usize>> = label_points
        .iter()
        .enumerate()
        .filter_map(|(i, (rx, ry, _))| {
            let pt = if let Some(ref m) = mapper {
                let (mx, my) = m.cad_to_mercator(*rx, *ry);
                [mx, my]
            } else {
                [*rx, *ry]
            };
            if pt[0].is_finite() && pt[1].is_finite() {
                Some(GeomWithData::new(pt, i))
            } else {
                None
            }
        })
        .collect();
    let label_rtree = RTree::bulk_load(label_rtree_nodes);

    // Build R*-Tree in target tile query space (Mercator for geo_xyz, square CAD world for local_deepzoom)
    let mut tile_items: Vec<TileItem<'_>> = Vec::with_capacity(raw_items.len());
    let mut rtree_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = Vec::with_capacity(raw_items.len());

    let cad_span_max = (cad_box.2 - cad_box.0).abs().max((cad_box.3 - cad_box.1).abs()).max(1e-6);
    for item in raw_items {
        let mut ib = if let Some(ref m) = mapper {
            m.bbox_cad_to_mercator(item.world_bbox)
        } else {
            item.world_bbox
        };
        if !is_finite_box(ib) {
            continue;
        }
        if item.is_text_like {
            let tpad = if mapper.is_some() {
                ((ib.2 - ib.0).abs().max((ib.3 - ib.1).abs()) * 0.25).max(5.0)
            } else {
                cad_span_max * 0.004
            };
            ib = (ib.0 - tpad, ib.1 - tpad, ib.2 + tpad, ib.3 + tpad);
        }
        let idx = tile_items.len();
        rtree_items.push(GeomWithData::new(Rectangle::from_corners([ib.0, ib.1], [ib.2, ib.3]), idx));
        tile_items.push(TileItem {
            source: item.source,
            mat: item.mat,
            parent_rgb: item.parent_rgb,
            parent_lt: item.parent_lt,
            parent_layer: item.parent_layer,
            vp_clip_world: item.vp_clip_world,
            vp_frozen_idx: item.vp_frozen_idx,
        });
    }
    let rtree = RTree::bulk_load(rtree_items);

    // Enumerate intersecting tile candidates across min_z..=max_z
    let (mode_str, bounds_out, cad_out_box, wgs84_out, mercator_out, candidates) =
        if let Some(ref m) = mapper {
            let mbox = m.bbox_cad_to_mercator(cad_box);
            let (lon_min, lat_min) = mercator_to_lonlat(mbox.0, mbox.1);
            let (lon_max, lat_max) = mercator_to_lonlat(mbox.2, mbox.3);
            let mut cands = Vec::new();
            for z in min_z..=max_z {
                let (tx0, ty0) = wgs84_to_tile_xy(lon_min, lat_max, z);
                let (tx1, ty1) = wgs84_to_tile_xy(lon_max, lat_min, z);
                let nx = (tx1.saturating_sub(tx0) + 1) as u64;
                let ny = (ty1.saturating_sub(ty0) + 1) as u64;
                if nx * ny > 250_000 {
                    break;
                }
                for tx in tx0..=tx1 {
                    for ty in ty0..=ty1 {
                        cands.push((z, tx, ty, tile_bounds_mercator(z, tx, ty)));
                    }
                }
            }
            (
                "geo_xyz".to_string(),
                [lon_min, lat_min, lon_max, lat_max],
                [cad_box.0, cad_box.1, cad_box.2, cad_box.3],
                Some([lon_min, lat_min, lon_max, lat_max]),
                Some([mbox.0, mbox.1, mbox.2, mbox.3]),
                cands,
            )
        } else {
            let cx = 0.5 * (cad_box.0 + cad_box.2);
            let cy = 0.5 * (cad_box.1 + cad_box.3);
            let sq_span = (cad_box.2 - cad_box.0).abs().max((cad_box.3 - cad_box.1).abs()).max(1e-6);
            let sq_xmin = cx - 0.5 * sq_span;
            let sq_ymin = cy - 0.5 * sq_span;
            let sq_xmax = sq_xmin + sq_span;
            let sq_ymax = sq_ymin + sq_span;
            let mut cands = Vec::new();
            for z in min_z..=max_z {
                let grid = 1u32 << z.min(14);
                let tile_span = sq_span / (grid as f64);
                if (grid as u64) * (grid as u64) > 250_000 {
                    break;
                }
                for tx in 0..grid {
                    for ty in 0..grid {
                        let bx0 = sq_xmin + (tx as f64) * tile_span;
                        let bx1 = bx0 + tile_span;
                        let by1 = sq_ymax - (ty as f64) * tile_span;
                        let by0 = by1 - tile_span;
                        cands.push((z, tx, ty, (bx0, by0, bx1, by1)));
                    }
                }
            }
            (
                "local_deepzoom".to_string(),
                [sq_xmin, sq_ymin, sq_xmax, sq_ymax],
                [sq_xmin, sq_ymin, sq_xmax, sq_ymax],
                None,
                None,
                cands,
            )
        };

    let (jobs, skipped_empty_tiles, capped_by_max_tiles) =
        cull_tiles_with_rtree(&rtree, candidates, 0.06, MAX_TILES_HARD_CAP);

    let out_root = Path::new(out_dir);
    fs::create_dir_all(out_root).map_err(|e| format!("mkdir {out_dir} failed: {e}"))?;

    // Pre-create {out_dir}/{z}/{tx} directories to eliminate concurrent mkdir syscall contention
    let mut dirs = HashSet::new();
    for job in &jobs {
        dirs.insert((job.z, job.tx));
    }
    for (z, tx) in dirs {
        fs::create_dir_all(out_root.join(z.to_string()).join(tx.to_string()))
            .map_err(|e| format!("mkdir tile dir failed: {e}"))?;
    }

    let text_styles = build_text_style_map(&doc);
    let text_style_fonts = build_text_style_font_map(&doc);
    let shx_registry = cached_shx_registry(shx_dir.filter(|s| !s.trim().is_empty()).map(Path::new));
    let (linetypes, lt_by_handle) = build_linetype_tables(&doc);
    let global_lt_scale = doc.header.linetype_scale.abs().max(1e-4);
    let font = load_tile_font(font_path);
    let transparent_bg = is_geo && fmt == "png";

    let results: Vec<Result<Option<(u32, u32, u32, (f64, f64, f64, f64))>, String>> = jobs
        .par_iter()
        .map_init(
            || HashMap::with_capacity(256),
            |glyph_cache, job| {
                let mut pixmap = Pixmap::new(tile_size, tile_size)
                    .ok_or_else(|| "Failed to allocate tile Pixmap".to_string())?;
                if !transparent_bg {
                    let bg = if theme_mode == ThemeMode::Dark {
                        SkColor::from_rgba8(0, 0, 0, 255)
                    } else {
                        SkColor::from_rgba8(255, 255, 255, 255)
                    };
                    pixmap.fill(bg);
                }

                let proj = if let Some(ref m) = mapper {
                    let (mx0, my0, mx1, my1) = job.bounds;
                    let m_span = (mx1 - mx0).abs().max(1e-6);
                    let m_scale = (tile_size as f64) / m_span;
                    // Compute local Jacobian at tile center for accurate px_per_unit & north-up text rotation
                    let (clon, clat) = mercator_to_lonlat(0.5 * (mx0 + mx1), 0.5 * (my0 + my1));
                    let (cwx, cwy) = match m.mode {
                        GeoMappingMode::DirectCrs { epsg } => {
                            wgs84_to_crs_with_ref(clon, clat, epsg, Some(raw_cad_bbox.0)).unwrap_or((clon, clat))
                        }
                        GeoMappingMode::GeoDataCrs {
                            epsg,
                            design,
                            reference,
                            ux,
                            uy,
                            scale,
                            is_geo_deg,
                        } => {
                            let (de, dn) = if is_geo_deg {
                                (
                                    (clon - reference[0]) * 111_319.49 * reference[1].to_radians().cos().abs().max(0.01),
                                    (clat - reference[1]) * 111_319.49,
                                )
                            } else {
                                let (cx, cy) = wgs84_to_crs_with_ref(clon, clat, epsg, Some(reference[0]))
                                    .unwrap_or((clon, clat));
                                (cx - reference[0], cy - reference[1])
                            };
                            (
                                design[0] + (de * uy + dn * ux) / scale,
                                design[1] + (-de * ux + dn * uy) / scale,
                            )
                        }
                        GeoMappingMode::GeoRssEnu {
                            design,
                            lon0,
                            lat0,
                            ux,
                            uy,
                            scale,
                        } => {
                            let dn = (clat - lat0) * 111_319.49;
                            let de = (clon - lon0) * 111_319.49 * lat0.to_radians().cos().abs().max(0.01);
                            (
                                design[0] + (de * uy + dn * ux) / scale,
                                design[1] + (-de * ux + dn * uy) / scale,
                            )
                        }
                    };
                    let eps = (m_span / 100.0).min(10.0).max(1e-6);
                    let (mxc, myc) = m.cad_to_mercator(cwx, cwy);
                    let (mxx, myx) = m.cad_to_mercator(cwx + eps, cwy);
                    let dmx = (mxx - mxc) / eps;
                    let dmy = (myx - myc) / eps;
                    let px_per_unit = (dmx.hypot(dmy) * m_scale).max(1e-9);
                    let geo_rot_rad = dmy.atan2(dmx);

                    TileProj::GeoMercator {
                        mapper: m,
                        mx_min: mx0,
                        my_max: my1,
                        m_scale,
                        px_per_unit,
                        geo_rot_rad,
                        width: tile_size,
                        height: tile_size,
                    }
                } else {
                    let (bx0, _by0, bx1, by1) = job.bounds;
                    let scale = (tile_size as f64) / (bx1 - bx0).abs().max(1e-9);
                    TileProj::LocalDeepZoom {
                        xmin: bx0,
                        ymax: by1,
                        scale,
                        do_rot,
                        cos_a,
                        sin_a,
                        width: tile_size,
                        height: tile_size,
                    }
                };

                let mut ctx = TileCtx {
                    doc: &doc,
                    layer_states: &layer_states,
                    text_styles: &text_styles,
                    text_style_fonts: &text_style_fonts,
                    shx_registry: &shx_registry,
                    xclip_map: &xclip_map,
                    vp_frozen_layers: None,
                    linetypes: &linetypes,
                    lt_by_handle: &lt_by_handle,
                    global_lt_scale,
                    proj: &proj,
                    lut: &lut,
                    pixmap,
                    clip_mask: None,
                    font: font.as_ref(),
                    glyph_cache,
                    stroke_w: 1.0,
                    subpixel_cull: tile_items.len() > 60_000,
                    drawn: 0,
                };
                let mut stack = Vec::new();
                for &idx in &job.indices {
                    let item = &tile_items[idx];
                    ctx.vp_frozen_layers = item.vp_frozen_idx.and_then(|fi| vp_frozen_sets.get(fi));
                    let old_mask = ctx.clip_mask.clone();
                    if let Some((vx0, vy0, vx1, vy1)) = item.vp_clip_world {
                        if let Some(m) = ctx.build_quad_clip_mask([
                            (vx0, vy0),
                            (vx1, vy0),
                            (vx1, vy1),
                            (vx0, vy1),
                        ]) {
                            ctx.clip_mask = Some(m);
                        }
                    }
                    match item.source {
                        TileSource::Entity(e) => {
                            ctx.draw_entity(
                                e,
                                item.mat,
                                item.parent_rgb,
                                item.parent_lt,
                                item.parent_layer,
                                0,
                                &mut stack,
                            );
                        }
                        TileSource::Attribute(att) => {
                            ctx.draw_attribute(att, item.mat, item.parent_rgb, item.parent_layer);
                        }
                    }
                    ctx.clip_mask = old_mask;
                    ctx.vp_frozen_layers = None;
                }

                if ctx.drawn == 0
                    || (transparent_bg && !ctx.pixmap.data().chunks_exact(4).any(|px| px[3] > 0))
                {
                    return Ok(None);
                }
                let bytes = encode_tile_bytes(&ctx.pixmap, fmt)?;
                let tile_path = out_root
                    .join(job.z.to_string())
                    .join(job.tx.to_string())
                    .join(format!("{}.{fmt}", job.ty));
                fs::write(&tile_path, &bytes).map_err(|e| format!("write tile {} failed: {e}", tile_path.display()))?;
                Ok(Some((job.z, job.tx, job.ty, job.bounds)))
            },
        )
        .collect();

    let mut generated_tiles = Vec::new();
    let mut skipped_after_render = 0usize;
    for r in results {
        if let Some(tile_meta) = r? {
            generated_tiles.push(tile_meta);
        } else {
            skipped_after_render += 1;
        }
    }
    let tile_count = generated_tiles.len();
    let tiles_index = build_tiles_index(&label_points, &label_rtree, &generated_tiles, fmt);

    let tilemap_path = out_root.join("tilemap.json");
    let index_html_path = out_root.join("index.html");
    let elapsed_ms = t0.elapsed().as_millis() as u64;

    let outcome = TilePyramidOutcome {
        ok: true,
        out_dir: out_dir.to_string(),
        tilemap_path: tilemap_path.to_string_lossy().into_owned(),
        index_html_path: index_html_path.to_string_lossy().into_owned(),
        mode: mode_str,
        layout: decode_cad_text_rs(&raw_layout),
        theme: theme.to_string(),
        format: fmt.to_string(),
        tile_size,
        min_zoom: min_z,
        max_zoom: max_z,
        tile_count,
        skipped_empty_tiles: skipped_empty_tiles + skipped_after_render,
        capped_by_max_tiles,
        bounds: bounds_out,
        cad_bbox: cad_out_box,
        wgs84_bbox: wgs84_out,
        mercator_bbox: mercator_out,
        epsg: mapper.as_ref().and_then(|m| m.epsg),
        geodata,
        indexed_entities: tile_items.len(),
        indexed_labels: label_points.len(),
        elapsed_ms,
    };

    let mut tilemap_val = serde_json::to_value(&outcome)
        .map_err(|e| format!("serialize tilemap.json failed: {e}"))?;
    if let Some(obj) = tilemap_val.as_object_mut() {
        obj.insert(
            "tiles_index".to_string(),
            serde_json::to_value(&tiles_index)
                .map_err(|e| format!("serialize tiles_index failed: {e}"))?,
        );
    }
    let json_text = serde_json::to_string_pretty(&tilemap_val)
        .map_err(|e| format!("serialize tilemap.json failed: {e}"))?;
    fs::write(&tilemap_path, json_text).map_err(|e| format!("write tilemap.json failed: {e}"))?;
    fs::write(&index_html_path, build_leaflet_html(&outcome))
        .map_err(|e| format!("write index.html failed: {e}"))?;

    Ok(outcome)
}

// ---------------------------------------------------------------------------
// 6. Comprehensive Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn test_lonlat_mercator_roundtrip() {
        let samples = [
            (0.0, 0.0),
            (116.397128, 39.916527),  // Beijing
            (114.057868, 22.543099),  // Shenzhen
            (-0.1256, 51.4983),       // London
            (24.7453, 59.4370),       // Tallinn
            (-122.4194, 37.7749),     // San Francisco
        ];
        for (lon, lat) in samples {
            let (mx, my) = lonlat_to_mercator(lon, lat);
            let (rlon, rlat) = mercator_to_lonlat(mx, my);
            assert!((rlon - lon).abs() < 1e-9, "lon mismatch: {rlon} vs {lon}");
            assert!((rlat - lat).abs() < 1e-9, "lat mismatch: {rlat} vs {lat}");
        }
        let (mx0, my0) = lonlat_to_mercator(180.0, 0.0);
        assert!((mx0 - EARTH_HALF_CIRC_M).abs() < 1e-6);
        assert!(my0.abs() < 1e-6);
    }

    #[test]
    fn test_tile_bounds_mercator_and_slippy_xy() {
        let b0 = tile_bounds_mercator(0, 0, 0);
        assert!((b0.0 + EARTH_HALF_CIRC_M).abs() < 1e-3);
        assert!((b0.2 - EARTH_HALF_CIRC_M).abs() < 1e-3);
        assert!((b0.1 + EARTH_HALF_CIRC_M).abs() < 1e-3);
        assert!((b0.3 - EARTH_HALF_CIRC_M).abs() < 1e-3);

        // Z=1 NW (0,0) and SE (1,1) quadrants
        let nw = tile_bounds_mercator(1, 0, 0);
        assert!(nw.0 < 0.0 && nw.2.abs() < 1e-3 && nw.1.abs() < 1e-3 && nw.3 > 0.0);
        let se = tile_bounds_mercator(1, 1, 1);
        assert!(se.0.abs() < 1e-3 && se.2 > 0.0 && se.1 < 0.0 && se.3.abs() < 1e-3);

        // Shenzhen at z=14 must fall inside its own tile bounds
        let (lon, lat) = (114.057868, 22.543099);
        let (tx, ty) = wgs84_to_tile_xy(lon, lat, 14);
        let (mx, my) = lonlat_to_mercator(lon, lat);
        let tb = tile_bounds_mercator(14, tx, ty);
        assert!(mx >= tb.0 && mx <= tb.2 && my >= tb.1 && my <= tb.3);
    }

    #[test]
    fn test_cgcs2000_3deg_zone_and_national_grids_inverse() {
        // EPSG:4547 = CGCS2000 3-degree Gauss-Kruger CM 114E (FE = 500,000)
        let (lon, lat) = crs_to_wgs84(500_000.0, 2_493_000.0, 4547).unwrap();
        assert!((lon - 114.0).abs() < 1e-7);
        assert!((lat - 22.536).abs() < 0.01);
        let (rx, ry) = wgs84_to_crs(lon, lat, 4547).unwrap();
        assert!((rx - 500_000.0).abs() < 1e-3);
        assert!((ry - 2_493_000.0).abs() < 1e-3);

        // EPSG:4526 = CGCS2000 3-degree GK zone 38 (FE = 38,500,000)
        let (lon2, lat2) = crs_to_wgs84(38_550_000.0, 2_500_000.0, 4526).unwrap();
        assert!(lon2 > 114.4 && lon2 < 114.6);
        assert!(lat2 > 22.5 && lat2 < 22.7);
        let (rx2, ry2) = wgs84_to_crs_with_ref(lon2, lat2, 4526, Some(38_550_000.0)).unwrap();
        assert!((rx2 - 38_550_000.0).abs() < 1e-2);
        assert!((ry2 - 2_500_000.0).abs() < 1e-2);

        // EPSG:27700 = British National Grid (Houses of Parliament: 530207.57, 179366.79)
        let (uk_lon, uk_lat) = crs_to_wgs84(530_207.5677, 179_366.7896, 27700).unwrap();
        assert!((uk_lon - (-0.1256)).abs() < 0.002, "uk_lon={uk_lon}");
        assert!((uk_lat - 51.4983).abs() < 0.002, "uk_lat={uk_lat}");

        // EPSG:3301 = Estonia L-EST97 (Tallinn: ~542000, ~6589000)
        let (ee_lon, ee_lat) = crs_to_wgs84(542_000.0, 6_589_000.0, 3301).unwrap();
        assert!((ee_lon - 24.74).abs() < 0.05, "ee_lon={ee_lon}");
        assert!((ee_lat - 59.43).abs() < 0.05, "ee_lat={ee_lat}");
        let (eex, eey) = wgs84_to_crs(ee_lon, ee_lat, 3301).unwrap();
        assert!((eex - 542_000.0).abs() < 0.1);
        assert!((eey - 6_589_000.0).abs() < 0.1);
    }

    #[test]
    fn test_geodata_xml_epsg_parsing_and_raw_dxf_scan() {
        // MapGuide XML with Datum (6277) + Ellipsoid (7001) + CoordinateSystem (27700)
        let mapguide_xml = r#"
        <Dictionary>
          <ProjectedCoordinateSystem id="OSGB1936.NationalGrid">
            <Name>OSGB1936.NationalGrid</Name>
          </ProjectedCoordinateSystem>
          <Alias id="27700" type="CoordinateSystem">
            <ObjectId>OSGB1936.NationalGrid</ObjectId>
            <Namespace>EPSG Code</Namespace>
          </Alias>
          <Alias id="6277" type="Datum">
            <ObjectId>OSGB1936</ObjectId>
            <Namespace>EPSG Code</Namespace>
          </Alias>
          <Alias id="7001" type="Ellipsoid">
            <ObjectId>AIRY30</ObjectId>
            <Namespace>EPSG Code</Namespace>
          </Alias>
        </Dictionary>"#;
        let (epsg, name, is_deg) = parse_crs_from_definition(mapguide_xml);
        assert_eq!(epsg, Some(27700));
        assert_eq!(name.as_deref(), Some("OSGB1936.NationalGrid"));
        assert!(!is_deg);

        // AuthorityCode + EPSG:xxxx
        let auth_xml = "<ProjectedCRS id=\"CGCS2000_GK_CM114E\"><AuthorityCode>4547</AuthorityCode></ProjectedCRS>";
        assert_eq!(parse_crs_from_definition(auth_xml).0, Some(4547));

        let wkt = r#"PROJCS["CGCS2000 / 3-degree Gauss-Kruger CM 120E",GEOGCS["China Geodetic Coordinate System 2000",DATUM["China_2000",SPHEROID["CGCS2000",6378137,298.257222101]],AUTHORITY["EPSG","4490"]],PROJECTION["Transverse_Mercator"],AUTHORITY["EPSG","4549"]]"#;
        assert_eq!(parse_crs_from_definition(wkt).0, Some(4549));

        // Datum-only XML must NOT falsely return Datum EPSG 6326 as CoordinateSystem EPSG
        let datum_only = r#"<Dictionary><ProjectedCoordinateSystem id="WORLD-LM-CONIC"></ProjectedCoordinateSystem><Alias id="6326" type="Datum"><Namespace>EPSG Code</Namespace></Alias></Dictionary>"#;
        assert_eq!(parse_crs_from_definition(datum_only).0, None);

        // Raw DXF GEODATA group code scan
        let dxf = "  0\nSECTION\n  2\nOBJECTS\n  0\nGEODATA\n 70\n1\n 10\n100.5\n 20\n200.5\n 30\n0.0\n 11\n500000.0\n 21\n2500000.0\n 31\n0.0\n 40\n1.0\n 12\n0.0\n 22\n1.0\n301\n<ProjectedCRS id=\"CGCS2000\">EPSG:4547</ProjectedCRS>\n302\n<georss:point>22.6 114.0</georss:point>\n  0\nENDSEC\n";
        let raw = scan_dxf_geodata_reader(Cursor::new(dxf)).unwrap();
        let info = build_geodata_info(raw, "dxf_raw_scan");
        assert_eq!(info.epsg, Some(4547));
        assert_eq!(info.design_point, [100.5, 200.5, 0.0]);
        assert_eq!(info.reference_point, [500_000.0, 2_500_000.0, 0.0]);
        assert_eq!(info.scale_factor, 1.0);

        // Auto-detect geographic degree bbox (cgcs2000_multipolygon.dxf style)
        assert!(detect_geographic_deg_bbox((121.666, 29.942, 121.715, 29.981)));
        assert!(!detect_geographic_deg_bbox((0.0, 0.0, 5000.0, 3000.0)));
        assert!(!detect_geographic_deg_bbox((0.0, 0.0, 1.0, 1.0)));
    }

    #[test]
    fn test_rtree_empty_tile_culling() {
        // Place 2 entities strictly in the NW and SE corners of a 100x100 square
        let items = vec![
            GeomWithData::new(Rectangle::from_corners([5.0, 85.0], [15.0, 95.0]), 0usize),
            GeomWithData::new(Rectangle::from_corners([85.0, 5.0], [95.0, 15.0]), 1usize),
        ];
        let tree = RTree::bulk_load(items);

        // 4x4 grid (25x25 tiles) over [0..100, 0..100]
        let mut cands = Vec::new();
        for tx in 0..4u32 {
            for ty in 0..4u32 {
                let x0 = (tx as f64) * 25.0;
                let x1 = x0 + 25.0;
                let y1 = 100.0 - (ty as f64) * 25.0;
                let y0 = y1 - 25.0;
                cands.push((2u32, tx, ty, (x0, y0, x1, y1)));
            }
        }
        let (jobs, skipped, capped) = cull_tiles_with_rtree(&tree, cands, 0.05, 4096);
        assert!(!capped);
        assert_eq!(jobs.len(), 2);
        assert_eq!(skipped, 14);
        assert_eq!((jobs[0].tx, jobs[0].ty, jobs[0].indices.as_slice()), (0, 0, &[0usize][..]));
        assert_eq!((jobs[1].tx, jobs[1].ty, jobs[1].indices.as_slice()), (3, 3, &[1usize][..]));
    }

    #[test]
    fn test_transparent_tile_empty_pixel_guard() {
        let mut empty_pm = Pixmap::new(16, 16).unwrap();
        assert!(!empty_pm.data().chunks_exact(4).any(|px| px[3] > 0));
        empty_pm.fill(SkColor::from_rgba8(255, 0, 0, 128));
        assert!(empty_pm.data().chunks_exact(4).any(|px| px[3] > 0));
    }

    #[test]
    fn test_build_tiles_index_dedup_and_cap() {
        let mut pts = Vec::new();
        for i in 0..15 {
            pts.push((10.0, 90.0, format!("L_{i:02}")));
        }
        // Duplicate label in same quadrant
        pts.push((12.0, 88.0, "L_00".to_string()));
        pts.push((85.0, 15.0, "SOUTH_EAST".to_string()));

        let nodes: Vec<GeomWithData<[f64; 2], usize>> = pts
            .iter()
            .enumerate()
            .map(|(i, (x, y, _))| GeomWithData::new([*x, *y], i))
            .collect();
        let tree = RTree::bulk_load(nodes);
        let tiles = vec![
            (1u32, 0u32, 0u32, (0.0, 50.0, 50.0, 100.0)),
            (1u32, 1u32, 1u32, (50.0, 0.0, 100.0, 50.0)),
        ];
        let idx = build_tiles_index(&pts, &tree, &tiles, "png");
        assert_eq!(idx.len(), 2);
        assert_eq!(idx[0].path, "1/0/0.png");
        assert_eq!(idx[0].label_count, 15);
        assert_eq!(idx[0].labels.len(), 12);
        assert_eq!(idx[1].path, "1/1/1.png");
        assert_eq!(idx[1].label_count, 1);
        assert_eq!(idx[1].labels, vec!["SOUTH_EAST".to_string()]);
    }
}
