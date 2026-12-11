//! Pure-Rust GeoData extractor, coordinate projection engine, R*-tree spatial indexer,
//! `rayon` multi-core Slippy/Deep-Zoom tile pyramid generator & Leaflet previewer.
//!
//! Powered directly by the single lossless `RichSceneIR` frontend (`rich_ir::normalize`) —
//! zero duplicated CAD entity walkers; tiles automatically inherit `SORTENTSTABLE` draw order,
//! recursive XREFs, nested XCLIP, non-rectangular VPCLIP, complex linetypes, `explode()`,
//! SHX fonts, and real attached `RasterImage`s.

use crate::ctb::{parse_ctb_file, CtbMap};
use crate::render::{
    cached_shx_registry, load_cached_doc, resolve_linetype_dash, PaletteLut, ThemeMode,
};
use crate::rich_ir::{
    build_rich_scene_ir_prepared, PreparedLayout, RichBuildOptions, RichFillRule, RichPrimitive,
    RichSceneIR, StyleEntry,
};
use crate::shx_font::ShxFontRegistry;
use crate::{is_finite_box, rot_xy};
use acadrust::objects::ObjectType;
use acadrust::CadDocument;
use fontdue::{Font, Metrics};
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
use std::sync::Arc;
use std::time::Instant;
use tiny_skia::{
    BlendMode, Color as SkColor, FillRule, FilterQuality, LineCap, LineJoin, Mask, Paint,
    PathBuilder, Pixmap, PixmapPaint, PixmapRef, Stroke, StrokeDash, Transform,
};

const EARTH_RADIUS_M: f64 = 6_378_137.0;
const EARTH_HALF_CIRC_M: f64 = PI * EARTH_RADIUS_M;
const MAX_MERCATOR_LAT: f64 = 85.0511287798066;
const MAX_TILES_HARD_CAP: usize = 4096;

/// Reuse the unified `render::FONT_CACHE` instead of holding a duplicate ~20 MB CJK font cache.
fn load_tile_font(font_path: Option<&str>) -> Option<Arc<Font>> {
    crate::render::load_font(font_path)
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
                if version != 1
                    || val.contains('<')
                    || fields.definition.contains('<')
                    || fields.definition.is_empty()
                {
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
    for obj in crate::iter_objects_deterministic(doc) {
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

#[derive(Clone, Copy, Debug, Serialize)]
pub struct GcpPoint {
    pub cad_x: f64,
    pub cad_y: f64,
    pub lon: f64,
    pub lat: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct GcpFitInfo {
    pub count: usize,
    pub rms_m: f64,
    pub scale_m_per_unit: f64,
    pub rotation_deg: f64,
}

/// Parse a Ground Control Point argument `"cad_x,cad_y,lon,lat"`.
pub fn parse_gcp_arg(raw: &str) -> Result<GcpPoint, String> {
    let parts: Vec<&str> = raw
        .split(|c: char| c == ',' || c == ';' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .collect();
    if parts.len() != 4 {
        return Err(format!(
            "InvalidGCP: expected 'cad_x,cad_y,lon,lat' (4 numbers), got '{raw}'"
        ));
    }
    let vals: Result<Vec<f64>, _> = parts.iter().map(|s| s.parse::<f64>()).collect();
    let v = vals.map_err(|_| format!("InvalidGCP: non-numeric coordinate in '{raw}'"))?;
    if !v.iter().all(|x| x.is_finite()) {
        return Err(format!("InvalidGCP: non-finite coordinate in '{raw}'"));
    }
    let (cad_x, cad_y, lon, lat) = (v[0], v[1], v[2], v[3]);
    if !(-180.0..=180.0).contains(&lon) || !(-85.0511..=85.0511).contains(&lat) {
        return Err(format!(
            "InvalidGCP: lon/lat out of Web Mercator bounds ({lon}, {lat})"
        ));
    }
    Ok(GcpPoint {
        cad_x,
        cad_y,
        lon,
        lat,
    })
}

/// Solve 4-parameter Helmert similarity transform from CAD `(x, y)` to Web Mercator `(mx, my)`:
/// `mx = a * x - b * y + tx`, `my = b * x + a * y + ty`.
fn fit_gcp_mercator(gcps: &[GcpPoint]) -> Result<(GeoMappingMode, GcpFitInfo), String> {
    if gcps.len() < 2 {
        return Err(format!(
            "InsufficientGCP: at least 2 --gcp control points are required (got {})",
            gcps.len()
        ));
    }
    let n = gcps.len() as f64;
    let mercs: Vec<(f64, f64)> = gcps
        .iter()
        .map(|g| lonlat_to_mercator(g.lon, g.lat))
        .collect();
    let (mut pmx, mut pmy, mut qmx, mut qmy, mut lat_sum) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for (g, &(mx, my)) in gcps.iter().zip(mercs.iter()) {
        pmx += g.cad_x;
        pmy += g.cad_y;
        qmx += mx;
        qmy += my;
        lat_sum += g.lat;
    }
    pmx /= n;
    pmy /= n;
    qmx /= n;
    qmy /= n;
    let cos_lat = (lat_sum / n).to_radians().cos().abs().max(0.01);

    let mut den = 0.0;
    let mut num_a = 0.0;
    let mut num_b = 0.0;
    for (g, &(mx, my)) in gcps.iter().zip(mercs.iter()) {
        let dpx = g.cad_x - pmx;
        let dpy = g.cad_y - pmy;
        let dqx = mx - qmx;
        let dqy = my - qmy;
        den += dpx * dpx + dpy * dpy;
        num_a += dpx * dqx + dpy * dqy;
        num_b += dpx * dqy - dpy * dqx;
    }
    if den <= 1e-12 {
        return Err("DegenerateGCP: control points have identical CAD coordinates".to_string());
    }
    let a = num_a / den;
    let b = num_b / den;
    let scale_merc = a.hypot(b);
    if !scale_merc.is_finite() || scale_merc <= 1e-9 {
        return Err("DegenerateGCP: control points have zero geographic span".to_string());
    }
    let tx = qmx - (a * pmx - b * pmy);
    let ty = qmy - (b * pmx + a * pmy);

    let mut sq_err = 0.0;
    for (g, &(mx, my)) in gcps.iter().zip(mercs.iter()) {
        let px = a * g.cad_x - b * g.cad_y + tx;
        let py = b * g.cad_x + a * g.cad_y + ty;
        let dx = px - mx;
        let dy = py - my;
        sq_err += dx * dx + dy * dy;
    }
    let rms_m = (sq_err / n).sqrt() * cos_lat;
    let scale_m_per_unit = scale_merc * cos_lat;
    let rot_deg = b.atan2(a).to_degrees();
    let r4 = |v: f64| (v * 10000.0).round() / 10000.0;
    let r6 = |v: f64| (v * 1_000_000.0).round() / 1_000_000.0;
    Ok((
        GeoMappingMode::GcpMercator { a, b, tx, ty },
        GcpFitInfo {
            count: gcps.len(),
            rms_m: r4(rms_m),
            scale_m_per_unit: r6(scale_m_per_unit),
            rotation_deg: r4(rot_deg),
        },
    ))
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
    /// User-provided Ground Control Points (4-parameter Helmert similarity fit into Web Mercator)
    GcpMercator {
        a: f64,
        b: f64,
        tx: f64,
        ty: f64,
    },
}

#[derive(Clone, Debug)]
struct CadGeoMapper {
    mode: GeoMappingMode,
    epsg: Option<u32>,
    gcp_fit: Option<GcpFitInfo>,
}

impl CadGeoMapper {
    fn from_inputs(
        geodata: Option<&GeoDataInfo>,
        georss_fallback: Option<(f64, f64)>,
        epsg_override: Option<u32>,
        raw_cad_bbox: (f64, f64, f64, f64),
        gcps: &[GcpPoint],
        insunits: i16,
    ) -> Result<Option<Self>, String> {
        if !gcps.is_empty() {
            let (mode, fit) = fit_gcp_mercator(gcps)?;
            return Ok(Some(Self {
                mode,
                epsg: Some(3857),
                gcp_fit: Some(fit),
            }));
        }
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
                        gcp_fit: None,
                    }));
                }
            }
            return Ok(Some(Self {
                mode: GeoMappingMode::DirectCrs { epsg: ep },
                epsg: Some(ep),
                gcp_fit: None,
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
                        gcp_fit: None,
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
                    gcp_fit: None,
                }));
            }
        }

        // Only guess geographic degrees (EPSG:4490) when `$INSUNITS` is unitless (0) or unknown;
        // explicit physical length units (1..=20, e.g. meters/mm/inches/feet) MUST stay local_deepzoom.
        let has_explicit_length_units = (1..=20).contains(&insunits);
        if !has_explicit_length_units && detect_geographic_deg_bbox(raw_cad_bbox) {
            return Ok(Some(Self {
                mode: GeoMappingMode::DirectCrs { epsg: 4490 },
                epsg: Some(4490),
                gcp_fit: None,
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
            GeoMappingMode::GcpMercator { a, b, tx, ty } => {
                let mx = a * wx - b * wy + tx;
                let my = b * wx + a * wy + ty;
                mercator_to_lonlat(mx, my)
            }
        }
    }

    #[inline]
    fn cad_to_mercator(&self, wx: f64, wy: f64) -> (f64, f64) {
        if let GeoMappingMode::GcpMercator { a, b, tx, ty } = self.mode {
            return (a * wx - b * wy + tx, b * wx + a * wy + ty);
        }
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
// 3. R*-Tree Spatial Tile Culling
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub(crate) struct TileJob {
    z: u32,
    tx: u32,
    ty: u32,
    bounds: (f64, f64, f64, f64),
    indices: Vec<usize>,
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
    fn to_px_f64(&self, wx: f64, wy: f64) -> (f64, f64) {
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
                ((rx - xmin) * scale, (ymax - ry) * scale)
            }
            TileProj::GeoMercator {
                mapper,
                mx_min,
                my_max,
                m_scale,
                ..
            } => {
                let (mx, my) = mapper.cad_to_mercator(wx, wy);
                ((mx - mx_min) * m_scale, (my_max - my) * m_scale)
            }
        }
    }

    #[inline]
    fn clip_rect(&self) -> [f64; 4] {
        let (tw, th) = self.dims();
        [-256.0, -256.0, tw as f64 + 256.0, th as f64 + 256.0]
    }

    #[inline]
    fn to_px(&self, wx: f64, wy: f64) -> (f32, f32) {
        let (px, py) = self.to_px_f64(wx, wy);
        (
            px.clamp(-100_000.0, 100_000.0) as f32,
            py.clamp(-100_000.0, 100_000.0) as f32,
        )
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


struct TileEmitter<'a, 'b> {
    ir: &'a RichSceneIR,
    shx_registry: &'a Arc<ShxFontRegistry>,
    proj: &'a TileProj<'a>,
    lut: &'a PaletteLut,
    pixmap: Pixmap,
    clip_cache: HashMap<u32, Option<Mask>>,
    font: Option<&'a Arc<Font>>,
    glyph_cache: &'b mut HashMap<(char, u16), (Metrics, Vec<u8>)>,
    stroke_w: f32,
    transparent_bg: bool,
    drawn: usize,
}

impl<'a, 'b> TileEmitter<'a, 'b> {
    fn clip_mask_for(&mut self, clip_id: Option<u32>) -> Option<Mask> {
        let id = clip_id?;
        if let Some(cached) = self.clip_cache.get(&id) {
            return cached.clone();
        }
        let Some(reg) = self.ir.clips.get(id as usize) else {
            self.clip_cache.insert(id, None);
            return None;
        };
        let parent_mask = self.clip_mask_for(reg.parent_clip);
        let built = if reg.polygon_world.len() >= 3 {
            let (tw, th) = self.proj.dims();
            let raw: Vec<(f64, f64)> = reg
                .polygon_world
                .iter()
                .map(|pt| self.proj.to_px_f64(pt[0], pt[1]))
                .collect();
            let clipped = crate::render::clip_polygon_f64(&raw, self.proj.clip_rect());
            if clipped.len() >= 3 {
                let mut pb = PathBuilder::new();
                pb.move_to(clipped[0].0 as f32, clipped[0].1 as f32);
                for &(px, py) in &clipped[1..] {
                    pb.line_to(px as f32, py as f32);
                }
                pb.close();
                if let (Some(cpath), Some(mut mask)) = (pb.finish(), Mask::new(tw, th)) {
                    mask.fill_path(&cpath, FillRule::Winding, true, Transform::identity());
                    if reg.inverted {
                        mask.invert();
                    }
                    if let Some(ref outer) = parent_mask {
                        for (m, &o) in mask.data_mut().iter_mut().zip(outer.data().iter()) {
                            *m = ((*m as u16 * o as u16) / 255) as u8;
                        }
                    }
                    Some(mask)
                } else {
                    parent_mask
                }
            } else if reg.inverted {
                // Inverted hole completely misses this tile -> entire tile remains visible (subject to parent).
                parent_mask
            } else {
                // Positive clip polygon completely misses this tile -> empty (all-zero) mask prevents leakage.
                Mask::new(tw, th)
            }
        } else {
            parent_mask
        };
        self.clip_cache.insert(id, built.clone());
        built
    }

    fn resolve_dash(
        &self,
        style: &StyleEntry,
        force_solid: bool,
        explicit_dash_px: Option<[f32; 2]>,
    ) -> Option<StrokeDash> {
        if let Some([a, b]) = explicit_dash_px {
            return StrokeDash::new(vec![a, b], 0.0);
        }
        if force_solid {
            return None;
        }
        let eff_scale = style.world_lt_scale() * self.proj.px_scale();
        resolve_linetype_dash(&self.ir.linetypes, style.linetype_name.as_str(), eff_scale, 1.0)
            .and_then(|arr| StrokeDash::new(arr, 0.0))
    }

    #[allow(clippy::too_many_arguments)]
    fn stroke_world_pts(
        &mut self,
        pts: &[[f64; 2]],
        closed: bool,
        rgb: (u8, u8, u8),
        alpha: u8,
        width_mul: f32,
        dash: Option<StrokeDash>,
        clip_mask: Option<&Mask>,
    ) {
        if pts.len() < 2 {
            return;
        }
        let clip_rect = self.proj.clip_rect();
        crate::fidelity_ext::for_each_polyline_chunk(pts, closed, 4096, |chunk, chunk_closed| {
            let raw: Vec<(f64, f64)> = chunk
                .iter()
                .map(|p| self.proj.to_px_f64(p[0], p[1]))
                .filter(|&(x, y)| x.is_finite() && y.is_finite())
                .collect();
            let (runs, keep_closed) =
                crate::render::clip_polyline_f64(&raw, chunk_closed, clip_rect);
            if runs.is_empty() {
                return;
            }
            let mut pb = PathBuilder::new();
            let mut moved = false;
            for run in &runs {
                if run.len() < 2 {
                    continue;
                }
                pb.move_to(run[0].0 as f32, run[0].1 as f32);
                moved = true;
                for &(px, py) in &run[1..] {
                    pb.line_to(px as f32, py as f32);
                }
                if keep_closed {
                    pb.close();
                }
            }
            if !moved {
                return;
            }
            if let Some(path) = pb.finish() {
                let mut paint = Paint::default();
                paint.set_color(SkColor::from_rgba8(rgb.0, rgb.1, rgb.2, alpha));
                paint.anti_alias = true;
                let stroke = Stroke {
                    width: (self.stroke_w * width_mul).max(0.65),
                    line_cap: if dash.is_some() {
                        LineCap::Butt
                    } else {
                        LineCap::Round
                    },
                    line_join: LineJoin::Round,
                    dash: dash.clone(),
                    ..Stroke::default()
                };
                self.pixmap
                    .stroke_path(&path, &paint, &stroke, Transform::identity(), clip_mask);
                self.drawn += 1;
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn stroke_segments(
        &mut self,
        segments: &[([f64; 2], [f64; 2])],
        hatch_clip: Option<&(Vec<Vec<[f64; 2]>>, RichFillRule)>,
        rgb: (u8, u8, u8),
        alpha: u8,
        width_mul: f32,
        dash: Option<StrokeDash>,
        outer_mask: Option<&Mask>,
    ) {
        if segments.is_empty() {
            return;
        }
        let clip_rect = self.proj.clip_rect();
        let local_hatch_mask: Option<Mask> = if let Some((loops, rule)) = hatch_clip {
            let (tw, th) = self.proj.dims();
            let mut bpb = PathBuilder::new();
            let mut any_b = false;
            for ring in loops {
                if ring.len() < 3 {
                    continue;
                }
                let raw: Vec<(f64, f64)> = ring
                    .iter()
                    .take(65536)
                    .map(|p| self.proj.to_px_f64(p[0], p[1]))
                    .collect();
                let clipped = crate::render::clip_polygon_f64(&raw, clip_rect);
                if clipped.len() < 3 {
                    continue;
                }
                bpb.move_to(clipped[0].0 as f32, clipped[0].1 as f32);
                for &(px, py) in &clipped[1..] {
                    bpb.line_to(px as f32, py as f32);
                }
                bpb.close();
                any_b = true;
            }
            if !any_b {
                return;
            }
            let Some(bpath) = bpb.finish() else {
                return;
            };
            let Some(mut hmask) = Mask::new(tw, th) else {
                return;
            };
            let sk_rule = match rule {
                RichFillRule::EvenOdd => FillRule::EvenOdd,
                RichFillRule::Winding => FillRule::Winding,
            };
            hmask.fill_path(&bpath, sk_rule, true, Transform::identity());
            if let Some(outer) = outer_mask {
                for (m, &o) in hmask.data_mut().iter_mut().zip(outer.data().iter()) {
                    *m = ((*m as u16 * o as u16) / 255) as u8;
                }
            }
            Some(hmask)
        } else {
            None
        };

        let mut paint = Paint::default();
        paint.set_color(SkColor::from_rgba8(rgb.0, rgb.1, rgb.2, alpha));
        paint.anti_alias = true;
        let is_hatch = hatch_clip.is_some();
        let stroke = Stroke {
            width: if is_hatch {
                (self.stroke_w * width_mul).max(0.45)
            } else {
                (self.stroke_w * width_mul).max(0.65)
            },
            line_cap: if is_hatch || dash.is_some() {
                LineCap::Butt
            } else {
                LineCap::Round
            },
            line_join: LineJoin::Round,
            dash,
            ..Stroke::default()
        };
        let eff_mask = local_hatch_mask.as_ref().or(outer_mask);
        for chunk in segments.chunks(4096) {
            let mut pb = PathBuilder::new();
            let mut any = false;
            for &(a, b) in chunk {
                let p0 = self.proj.to_px_f64(a[0], a[1]);
                let p1 = self.proj.to_px_f64(b[0], b[1]);
                if let Some((c0, c1)) = crate::render::clip_segment_f64(p0, p1, clip_rect) {
                    pb.move_to(c0.0 as f32, c0.1 as f32);
                    pb.line_to(c1.0 as f32, c1.1 as f32);
                    any = true;
                }
            }
            if any {
                if let Some(path) = pb.finish() {
                    self.pixmap
                        .stroke_path(&path, &paint, &stroke, Transform::identity(), eff_mask);
                    self.drawn += 1;
                }
            }
        }
    }

    fn fill_contours(
        &mut self,
        contours: &[Vec<[f64; 2]>],
        rgb: (u8, u8, u8),
        alpha: u8,
        rule: RichFillRule,
        clip_mask: Option<&Mask>,
    ) {
        let clip_rect = self.proj.clip_rect();
        let mut pb = PathBuilder::new();
        let mut any = false;
        for ring in contours {
            if ring.len() < 3 {
                continue;
            }
            let raw: Vec<(f64, f64)> = ring
                .iter()
                .take(65536)
                .map(|p| self.proj.to_px_f64(p[0], p[1]))
                .collect();
            let clipped = crate::render::clip_polygon_f64(&raw, clip_rect);
            if clipped.len() < 3 {
                continue;
            }
            pb.move_to(clipped[0].0 as f32, clipped[0].1 as f32);
            for &(px, py) in &clipped[1..] {
                pb.line_to(px as f32, py as f32);
            }
            pb.close();
            any = true;
        }
        if !any {
            return;
        }
        if let Some(path) = pb.finish() {
            let mut paint = Paint::default();
            paint.set_color(SkColor::from_rgba8(rgb.0, rgb.1, rgb.2, alpha));
            paint.anti_alias = true;
            let sk_rule = match rule {
                RichFillRule::EvenOdd => FillRule::EvenOdd,
                RichFillRule::Winding => FillRule::Winding,
            };
            self.pixmap
                .fill_path(&path, &paint, sk_rule, Transform::identity(), clip_mask);
            self.drawn += 1;
        }
    }

    fn draw_raster_quad(
        &mut self,
        spec: &crate::rich_ir::raster_vpclip::RasterQuadSpec,
        decoded: &crate::rich_ir::raster_vpclip::DecodedRasterImage,
        outer_mask: Option<&Mask>,
    ) {
        let Some(src_ref) =
            PixmapRef::from_bytes(&decoded.rgba_premul, decoded.width, decoded.height)
        else {
            return;
        };
        let img_w = decoded.width.max(1) as f64;
        let img_h = decoded.height.max(1) as f64;
        let spec_w = spec.pixel_size[0].max(1) as f64;
        let spec_h = spec.pixel_size[1].max(1) as f64;
        let sx = spec_w / img_w;
        let sy = spec_h / img_h;
        let u_wx = spec.u_vec[0] * sx;
        let u_wy = spec.u_vec[1] * sx;
        let v_wx = spec.v_vec[0] * sy;
        let v_wy = spec.v_vec[1] * sy;

        let tl_wx = spec.origin[0] + v_wx * img_h;
        let tl_wy = spec.origin[1] + v_wy * img_h;
        let tr_wx = tl_wx + u_wx * img_w;
        let tr_wy = tl_wy + u_wy * img_w;
        let bl_wx = spec.origin[0];
        let bl_wy = spec.origin[1];

        let (tl_px, tl_py) = self.proj.to_px(tl_wx, tl_wy);
        let (tr_px, tr_py) = self.proj.to_px(tr_wx, tr_wy);
        let (bl_px, bl_py) = self.proj.to_px(bl_wx, bl_wy);

        let a = (tr_px - tl_px) / (img_w as f32);
        let ky = (tr_py - tl_py) / (img_w as f32);
        let kx = (bl_px - tl_px) / (img_h as f32);
        let d = (bl_py - tl_py) / (img_h as f32);
        if !(a.is_finite() && ky.is_finite() && kx.is_finite() && d.is_finite()) {
            return;
        }
        let xform = Transform::from_row(a, ky, kx, d, tl_px, tl_py);
        let paint = PixmapPaint {
            opacity: (spec.alpha as f32) / 255.0,
            blend_mode: BlendMode::SourceOver,
            quality: FilterQuality::Bilinear,
        };

        let local_mask: Option<Mask> = if let Some(ref poly) = spec.clip_polygon {
            if poly.len() >= 3 {
                let (tw, th) = self.proj.dims();
                let mut pb = PathBuilder::new();
                let (x0, y0) = self.proj.to_px(poly[0][0], poly[0][1]);
                pb.move_to(x0, y0);
                for p in &poly[1..] {
                    let (px, py) = self.proj.to_px(p[0], p[1]);
                    pb.line_to(px, py);
                }
                pb.close();
                if let (Some(cpath), Some(mut m)) = (pb.finish(), Mask::new(tw, th)) {
                    m.fill_path(&cpath, FillRule::Winding, true, Transform::identity());
                    if spec.clip_inverted {
                        m.invert();
                    }
                    if let Some(outer) = outer_mask {
                        for (a_b, &b_b) in m.data_mut().iter_mut().zip(outer.data().iter()) {
                            *a_b = ((*a_b as u16 * b_b as u16) / 255) as u8;
                        }
                    }
                    Some(m)
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        let eff_mask = local_mask.as_ref().or(outer_mask);
        self.pixmap.draw_pixmap(0, 0, src_ref, &paint, xform, eff_mask);
        self.drawn += 1;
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
        clip_mask: Option<&Mask>,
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
        if base_x < -400.0
            || base_x > (w as f32) + 400.0
            || base_y < -200.0
            || base_y > (h as f32) + 200.0
        {
            return;
        }

        let eff_rot = -(rot_rad + self.proj.rot_offset_rad());
        let rotated = eff_rot.abs() > 0.02;
        let cos_r = eff_rot.cos() as f32;
        let sin_r = eff_rot.sin() as f32;

        let chars: Vec<char> = text
            .chars()
            .take(512)
            .take_while(|&c| c != '\r' && c != '\n')
            .collect();
        if chars.is_empty() {
            return;
        }
        let mut is_multi_sp = vec![false; chars.len()];
        let mut idx = 0usize;
        while idx < chars.len() {
            if chars[idx] == ' ' {
                let st = idx;
                while idx < chars.len() && chars[idx] == ' ' {
                    idx += 1;
                }
                if idx - st >= 2 {
                    for slot in &mut is_multi_sp[st..idx] {
                        *slot = true;
                    }
                }
            } else {
                idx += 1;
            }
        }
        let mut total_w = 0.0f32;
        let cad_adv = |i: usize, ch: char, adv: f32| -> f32 {
            let scaled = adv * wf;
            if ch == ' ' && is_multi_sp.get(i).copied().unwrap_or(false) {
                scaled.max((quant_h as f32) * 0.56 * wf)
            } else {
                scaled
            }
        };
        for (i, &ch) in chars.iter().enumerate() {
            let (m, _) = self
                .glyph_cache
                .entry((ch, quant_h))
                .or_insert_with(|| font.rasterize(ch, quant_h as f32));
            total_w += cad_adv(i, ch, m.advance_width);
        }

        let mut pen_x = -total_w * align_x;
        let y_shift = px_h * 0.85 * align_y;
        let mut drawn_any = false;
        let clip_data = clip_mask.map(|m| m.data());
        let data = self.pixmap.data_mut();

        for (i, ch) in chars.into_iter().enumerate() {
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
                            (
                                base_x + lx * cos_r - ly * sin_r,
                                base_y + lx * sin_r + ly * cos_r,
                            )
                        } else {
                            (base_x + lx, base_y + ly)
                        };
                        let ix = sx.round() as i32;
                        let iy = sy.round() as i32;
                        if ix >= 0 && ix < w && iy >= 0 && iy < h {
                            let p_idx = (iy as usize) * (w as usize) + (ix as usize);
                            let eff_cov = if let Some(cd) = clip_data {
                                (cov as u32 * cd[p_idx] as u32) / 255
                            } else {
                                cov as u32
                            };
                            if eff_cov < 12 {
                                continue;
                            }
                            // Porter-Duff SourceOver in premultiplied RGBA (transparent & opaque safe)
                            let idx = p_idx * 4;
                            let sa = eff_cov;
                            let inv = 255 - sa;
                            let sr = (rgb.0 as u32 * sa) / 255;
                            let sg = (rgb.1 as u32 * sa) / 255;
                            let sb = (rgb.2 as u32 * sa) / 255;
                            data[idx] = (sr + (data[idx] as u32 * inv) / 255).min(255) as u8;
                            data[idx + 1] =
                                (sg + (data[idx + 1] as u32 * inv) / 255).min(255) as u8;
                            data[idx + 2] =
                                (sb + (data[idx + 2] as u32 * inv) / 255).min(255) as u8;
                            data[idx + 3] =
                                (sa + (data[idx + 3] as u32 * inv) / 255).min(255) as u8;
                            drawn_any = true;
                        }
                    }
                }
            }
            pen_x += cad_adv(i, ch, metrics.advance_width);
        }

        if underlined && total_w > 1.5 {
            let ux0 = -total_w * align_x;
            let ux1 = ux0 + total_w;
            let uy = y_shift + (px_h * 0.14).max(1.2);
            let (sx0, sy0) = if rotated {
                (
                    base_x + ux0 * cos_r - uy * sin_r,
                    base_y + ux0 * sin_r + uy * cos_r,
                )
            } else {
                (base_x + ux0, base_y + uy)
            };
            let (sx1, sy1) = if rotated {
                (
                    base_x + ux1 * cos_r - uy * sin_r,
                    base_y + ux1 * sin_r + uy * cos_r,
                )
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
                    .stroke_path(&p, &paint, &st, Transform::identity(), clip_mask);
            }
        }
        if drawn_any {
            self.drawn += 1;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text_with_shx(
        &mut self,
        primary_font: &str,
        big_font: &str,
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
        clip_mask: Option<&Mask>,
    ) {
        if text.is_empty() {
            return;
        }
        let h_abs = height_world.abs();
        if !primary_font.is_empty() || !big_font.is_empty() {
            let px_h = h_abs * self.proj.px_scale();
            if px_h >= 2.2 {
                if let Some((polylines, total_w)) = self.shx_registry.layout_shx_text(
                    text,
                    primary_font,
                    big_font,
                    h_abs,
                    width_factor,
                ) {
                    let dx = -total_w * (align_x as f64);
                    let dy = -h_abs * (align_y as f64);
                    let cr = rot_rad.cos();
                    let sr = rot_rad.sin();
                    let mut any = false;
                    for poly in &polylines {
                        if poly.len() < 2 {
                            continue;
                        }
                        let wpts: Vec<[f64; 2]> = poly
                            .iter()
                            .map(|&(lx, ly)| {
                                let rx = lx + dx;
                                let ry = ly + dy;
                                [wx + rx * cr - ry * sr, wy + rx * sr + ry * cr]
                            })
                            .collect();
                        self.stroke_world_pts(&wpts, false, rgb, 255, 0.85, None, clip_mask);
                        any = true;
                    }
                    if underlined && total_w > 1e-6 {
                        let uy = dy - h_abs * 0.12;
                        let p0 = [wx + dx * cr - uy * sr, wy + dx * sr + uy * cr];
                        let p1 = [
                            wx + (dx + total_w) * cr - uy * sr,
                            wy + (dx + total_w) * sr + uy * cr,
                        ];
                        self.stroke_world_pts(&[p0, p1], false, rgb, 255, 0.85, None, clip_mask);
                        any = true;
                    }
                    if any {
                        self.drawn += 1;
                        return;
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
            clip_mask,
        );
    }

    fn emit_primitive(&mut self, prim: &RichPrimitive) {
        let Some(style) = self.ir.styles.get(prim.style_id()) else {
            return;
        };
        let base_lw = self.lut.effective_lw_mul(style);
        let clip_mask = self.clip_mask_for(prim.clip_id());
        let mask_ref = clip_mask.as_ref();

        match prim {
            RichPrimitive::StrokePolyline {
                pts,
                closed,
                width_mul,
                constant_width_world,
                force_solid,
                explicit_dash_px,
                ..
            } => {
                let rgb = self.lut.resolve_resolved(style.color);
                let eff_mul = if *constant_width_world > 1e-6 {
                    let cw_px = (*constant_width_world * self.proj.px_scale()) as f32;
                    (cw_px / self.stroke_w.max(0.2)).clamp(base_lw * *width_mul, 6.0)
                } else {
                    base_lw * *width_mul
                };
                let dash = self.resolve_dash(style, *force_solid, *explicit_dash_px);
                self.stroke_world_pts(pts, *closed, rgb, style.alpha, eff_mul, dash, mask_ref);
            }
            RichPrimitive::Circle {
                center,
                radius,
                width_mul,
                force_solid,
                ..
            } => {
                let r = radius.abs();
                let r_px = r * self.proj.px_scale();
                if r_px < 0.25 {
                    return;
                }
                let steps = ((r_px * TAU / 3.0).ceil() as usize).clamp(12, 72);
                let mut pts = Vec::with_capacity(steps);
                for s in 0..steps {
                    let a = TAU * (s as f64) / (steps as f64);
                    pts.push([center[0] + r * a.cos(), center[1] + r * a.sin()]);
                }
                let rgb = self.lut.resolve_resolved(style.color);
                let dash = self.resolve_dash(style, *force_solid, None);
                self.stroke_world_pts(
                    &pts,
                    true,
                    rgb,
                    style.alpha,
                    base_lw * *width_mul,
                    dash,
                    mask_ref,
                );
            }
            RichPrimitive::StrokeSegments {
                segments,
                width_mul,
                force_solid,
                hatch_clip_loops,
                ..
            } => {
                let rgb = self.lut.resolve_resolved(style.color);
                let dash = self.resolve_dash(style, *force_solid, None);
                let eff_mul = if hatch_clip_loops.is_some() {
                    *width_mul
                } else {
                    base_lw * *width_mul
                };
                self.stroke_segments(
                    segments,
                    hatch_clip_loops.as_ref(),
                    rgb,
                    style.alpha,
                    eff_mul,
                    dash,
                    mask_ref,
                );
            }
            RichPrimitive::FilledContours {
                contours,
                fill_rule,
                use_fill_palette,
                alpha_override,
                ..
            } => {
                let rgb = if *use_fill_palette {
                    self.lut.resolve_fill_resolved(style.color)
                } else {
                    self.lut.resolve_resolved(style.color)
                };
                let alpha = alpha_override.unwrap_or(style.alpha);
                self.fill_contours(contours, rgb, alpha, *fill_rule, mask_ref);
            }
            RichPrimitive::WipeoutMask { polygon, .. } => {
                if !self.transparent_bg {
                    let bg_rgb = if self.lut.theme == ThemeMode::Dark {
                        (0, 0, 0)
                    } else {
                        (255, 255, 255)
                    };
                    self.fill_contours(
                        std::slice::from_ref(polygon),
                        bg_rgb,
                        255,
                        RichFillRule::EvenOdd,
                        mask_ref,
                    );
                }
            }
            RichPrimitive::RasterQuad { spec, decoded, .. } => {
                self.draw_raster_quad(spec, decoded, mask_ref);
            }
            RichPrimitive::PointMarker { pos, .. } => {
                let rgb = self.lut.resolve_resolved(style.color);
                let d = 1.6 / self.proj.px_scale().max(1e-9);
                self.stroke_world_pts(
                    &[[pos[0] - d, pos[1]], [pos[0] + d, pos[1]]],
                    false,
                    rgb,
                    style.alpha,
                    0.75,
                    None,
                    mask_ref,
                );
                self.stroke_world_pts(
                    &[[pos[0], pos[1] - d], [pos[0], pos[1] + d]],
                    false,
                    rgb,
                    style.alpha,
                    0.75,
                    None,
                    mask_ref,
                );
            }
            RichPrimitive::PositionedText {
                text,
                anchor_world,
                height_world,
                width_factor,
                rotation_rad,
                align_x,
                align_y,
                underlined,
                primary_font,
                big_font,
                ..
            } => {
                let rgb = self.lut.resolve_resolved(style.color);
                self.draw_text_with_shx(
                    primary_font,
                    big_font,
                    text,
                    anchor_world[0],
                    anchor_world[1],
                    *height_world,
                    *rotation_rad,
                    *width_factor,
                    *align_x,
                    *align_y,
                    *underlined,
                    rgb,
                    mask_ref,
                );
            }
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gcp_fit: Option<GcpFitInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub geojson_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feature_count: Option<usize>,
}

fn escape_html_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn escape_script_json(s: &str) -> String {
    s.replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

fn build_leaflet_html(outcome: &TilePyramidOutcome) -> String {
    let meta_json_raw = serde_json::to_string(outcome).unwrap_or_else(|_| "{}".to_string());
    let meta_json = escape_script_json(&meta_json_raw);
    let title = escape_html_text(&format!("CAD Tile Pyramid ({}) — maiyulao-cad", outcome.mode));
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

      const epsgLabel = TILE_META.gcp_fit
        ? ('GCP 4-param (n=' + TILE_META.gcp_fit.count + ', RMS ' + TILE_META.gcp_fit.rms_m.toFixed(2) + 'm)')
        : (TILE_META.epsg ? ('EPSG:' + TILE_META.epsg) : 'GeoRSS ENU');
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

fn collect_text_label_points_from_ir(
    ir: &RichSceneIR,
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
) -> Vec<(f64, f64, String)> {
    let mut out = Vec::new();
    let mut seen_groups: HashSet<u32> = HashSet::new();
    for prim in &ir.primitives {
        if let RichPrimitive::PositionedText {
            text,
            anchor_world,
            is_label,
            label_group,
            group_full_text,
            group_anchor_world,
            ..
        } = prim
        {
            if !*is_label {
                continue;
            }
            if let Some(gid) = *label_group {
                if !seen_groups.insert(gid) {
                    continue;
                }
            }
            let src = group_full_text.as_deref().unwrap_or(text.as_str());
            let clean: String = src.split_whitespace().collect::<Vec<_>>().join(" ");
            if clean.is_empty() {
                continue;
            }
            let a = group_anchor_world.unwrap_or(*anchor_world);
            let (rx, ry) = if do_rot {
                rot_xy(a[0], a[1], cos_a, sin_a)
            } else {
                (a[0], a[1])
            };
            if rx.is_finite() && ry.is_finite() {
                out.push((rx, ry, clean));
            }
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
/// using an `rstar` R*-Tree spatial index over `RichSceneIR` and `rayon` multi-core parallel rasterization.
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

fn export_ir_to_geojson(
    ir: &RichSceneIR,
    mapper: Option<&CadGeoMapper>,
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
    out_path: &Path,
) -> Result<usize, String> {
    const MAX_GEOJSON_FEATURES: usize = 100_000;
    let r7 = |v: f64| (v * 10_000_000.0).round() / 10_000_000.0;
    let r4 = |v: f64| (v * 10_000.0).round() / 10_000.0;
    let to_xy = |x: f64, y: f64| -> Option<[f64; 2]> {
        let (rx, ry) = if do_rot {
            rot_xy(x, y, cos_a, sin_a)
        } else {
            (x, y)
        };
        let (ox, oy) = if let Some(m) = mapper {
            let (lon, lat) = m.cad_to_wgs84(rx, ry);
            (r7(lon), r7(lat))
        } else {
            (r4(rx), r4(ry))
        };
        if ox.is_finite() && oy.is_finite() {
            Some([ox, oy])
        } else {
            None
        }
    };

    let layer_of = |sid: crate::rich_ir::StyleId| -> &str {
        ir.styles
            .get(sid)
            .map(|s| s.layer_name.as_str())
            .unwrap_or("0")
    };
    let mut features: Vec<serde_json::Value> = Vec::with_capacity(ir.primitives.len().min(4096));
    let mut seen_label_groups: HashSet<u32> = HashSet::new();

    for prim in &ir.primitives {
        if features.len() >= MAX_GEOJSON_FEATURES {
            break;
        }
        match prim {
            RichPrimitive::StrokePolyline {
                pts,
                closed,
                style,
                ..
            } => {
                let layer = layer_of(*style);
                let mut coords: Vec<[f64; 2]> =
                    pts.iter().filter_map(|p| to_xy(p[0], p[1])).collect();
                if coords.len() < 2 {
                    continue;
                }
                if *closed && coords.len() >= 3 {
                    if let Some(&first) = coords.first() {
                        if coords.last() != Some(&first) {
                            coords.push(first);
                        }
                    }
                    features.push(serde_json::json!({
                        "type": "Feature",
                        "geometry": { "type": "Polygon", "coordinates": [coords] },
                        "properties": { "layer": layer, "etype": "LWPOLYLINE", "closed": true }
                    }));
                } else {
                    features.push(serde_json::json!({
                        "type": "Feature",
                        "geometry": { "type": "LineString", "coordinates": coords },
                        "properties": { "layer": layer, "etype": "POLYLINE", "closed": false }
                    }));
                }
            }
            RichPrimitive::Circle {
                center,
                radius,
                style,
                ..
            } => {
                let layer = layer_of(*style);
                if !radius.is_finite() || *radius <= 1e-9 {
                    continue;
                }
                let mut ring: Vec<[f64; 2]> = Vec::with_capacity(33);
                for i in 0..=32 {
                    let ang = std::f64::consts::TAU * (i as f64) / 32.0;
                    if let Some(pt) =
                        to_xy(center[0] + radius * ang.cos(), center[1] + radius * ang.sin())
                    {
                        ring.push(pt);
                    }
                }
                if ring.len() >= 4 {
                    if let Some(&first) = ring.first() {
                        if ring.last() != Some(&first) {
                            ring.push(first);
                        }
                    }
                    features.push(serde_json::json!({
                        "type": "Feature",
                        "geometry": { "type": "Polygon", "coordinates": [ring] },
                        "properties": { "layer": layer, "etype": "CIRCLE", "radius": r4(*radius) }
                    }));
                }
            }
            RichPrimitive::StrokeSegments {
                segments, style, ..
            } => {
                let layer = layer_of(*style);
                let mut lines: Vec<Vec<[f64; 2]>> = Vec::with_capacity(segments.len().min(512));
                for &(p0, p1) in segments.iter().take(2048) {
                    if let (Some(a), Some(b)) = (to_xy(p0[0], p0[1]), to_xy(p1[0], p1[1])) {
                        lines.push(vec![a, b]);
                    }
                }
                if !lines.is_empty() {
                    features.push(serde_json::json!({
                        "type": "Feature",
                        "geometry": { "type": "MultiLineString", "coordinates": lines },
                        "properties": { "layer": layer, "etype": "SEGMENTS" }
                    }));
                }
            }
            RichPrimitive::FilledContours {
                contours, style, ..
            } => {
                let layer = layer_of(*style);
                let mut rings: Vec<Vec<[f64; 2]>> = Vec::new();
                for c in contours {
                    let mut ring: Vec<[f64; 2]> =
                        c.iter().filter_map(|p| to_xy(p[0], p[1])).collect();
                    if ring.len() >= 3 {
                        if let Some(&first) = ring.first() {
                            if ring.last() != Some(&first) {
                                ring.push(first);
                            }
                        }
                        rings.push(ring);
                    }
                }
                if !rings.is_empty() {
                    features.push(serde_json::json!({
                        "type": "Feature",
                        "geometry": { "type": "Polygon", "coordinates": rings },
                        "properties": { "layer": layer, "etype": "HATCH" }
                    }));
                }
            }
            RichPrimitive::PositionedText {
                text,
                anchor_world,
                style,
                is_label,
                label_group,
                group_full_text,
                group_anchor_world,
                ..
            } => {
                let layer = layer_of(*style);
                if !*is_label {
                    continue;
                }
                if let Some(gid) = *label_group {
                    if !seen_label_groups.insert(gid) {
                        continue;
                    }
                }
                let txt = group_full_text
                    .as_deref()
                    .unwrap_or(text.as_str())
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if txt.is_empty() {
                    continue;
                }
                let a = group_anchor_world.unwrap_or(*anchor_world);
                if let Some(pt) = to_xy(a[0], a[1]) {
                    features.push(serde_json::json!({
                        "type": "Feature",
                        "geometry": { "type": "Point", "coordinates": pt },
                        "properties": { "layer": layer, "etype": "TEXT", "text": txt }
                    }));
                }
            }
            RichPrimitive::PointMarker { pos, style, .. } => {
                let layer = layer_of(*style);
                if let Some(pt) = to_xy(pos[0], pos[1]) {
                    features.push(serde_json::json!({
                        "type": "Feature",
                        "geometry": { "type": "Point", "coordinates": pt },
                        "properties": { "layer": layer, "etype": "POINT" }
                    }));
                }
            }
            _ => {}
        }
    }

    let count = features.len();
    let fc = serde_json::json!({
        "type": "FeatureCollection",
        "crs_mode": if mapper.is_some() { "WGS84" } else { "CAD_LOCAL" },
        "feature_count": count,
        "features": features,
    });
    let text = serde_json::to_string(&fc)
        .map_err(|e| format!("serialize features.geojson failed: {e}"))?;
    fs::write(out_path, text)
        .map_err(|e| format!("write {} failed: {e}", out_path.display()))?;
    Ok(count)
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
    generate_tiles_with_opts_rs(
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
        shx_dir,
        &[],
    )
}

#[allow(clippy::too_many_arguments)]
pub fn generate_tiles_with_opts_rs(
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
    gcps: &[GcpPoint],
) -> Result<TilePyramidOutcome, String> {
    generate_tiles_with_opts_and_layers_rs(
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
        shx_dir,
        gcps,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn generate_tiles_with_opts_and_layers_rs(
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
    gcps: &[GcpPoint],
    layers: Option<&[String]>,
) -> Result<TilePyramidOutcome, String> {
    let t0 = Instant::now();
    let fmt = match format.to_ascii_lowercase().as_str() {
        "png" => "png",
        "jpg" | "jpeg" => "jpg",
        "geojson" => "geojson",
        other => {
            return Err(format!(
                "UnsupportedTileFormat: '{other}' (expected 'png', 'jpg', or 'geojson')"
            ))
        }
    };
    let tile_size = tile_size.clamp(128, 1024);
    let min_z = min_zoom.min(22);
    let max_z = max_zoom.max(min_z).min(22);

    let path = Path::new(path_str);
    let (doc, _probe, _hit) = load_cached_doc(path)?;

    let geodata = extract_geodata_rs(&doc, Some(path));
    let georss_pt = geodata
        .as_ref()
        .and_then(|_| {
            crate::iter_objects_deterministic(&doc).into_iter().find_map(|o| match o {
                ObjectType::GeoData(g) => parse_georss_point(&g.geo_rss_tag),
                _ => None,
            })
        })
        .or_else(|| scan_dxf_geodata_file(path).and_then(|r| parse_georss_point(&r.geo_rss_tag)));

    // Unrotated prepared layout first so geographic-degree detection works cleanly
    let raw_prepared = PreparedLayout::prepare(&doc, path, layout_arg, false, true)?;
    let raw_cad_bbox = raw_prepared.smart_bbox.unwrap_or((0.0, 0.0, 100.0, 100.0));

    let mapper = CadGeoMapper::from_inputs(
        geodata.as_ref(),
        georss_pt,
        epsg_override,
        raw_cad_bbox,
        gcps,
        doc.header.insertion_units,
    )?;
    let is_geo = mapper.is_some();

    let prepared = if !is_geo && auto_rotate {
        PreparedLayout::prepare(&doc, path, layout_arg, true, true)?
    } else {
        raw_prepared
    };
    let do_rot = prepared.ucs_deg.abs() > 1.0;
    let rad = -prepared.ucs_deg.to_radians();
    let (cos_a, sin_a) = (rad.cos(), rad.sin());

    let cad_box = if let Some((xmin, ymin, xmax, ymax)) = prepared.smart_bbox {
        let bw = (xmax - xmin).abs();
        let bh = (ymax - ymin).abs();
        let max_d = bw.max(bh).max(1e-9);
        let pad_x = (bw * 0.02).max(max_d * 0.005);
        let pad_y = (bh * 0.02).max(max_d * 0.005);
        (xmin - pad_x, ymin - pad_y, xmax + pad_x, ymax + pad_y)
    } else {
        raw_cad_bbox
    };
    let cad_span_max = (cad_box.2 - cad_box.0)
        .abs()
        .max((cad_box.3 - cad_box.1).abs())
        .max(1e-6);

    // Build RichSceneIR ONCE at deep-zoom tessellation resolution; shared read-only across rayon workers
    let max_zoom_px_per_unit =
        ((tile_size as f64) * ((1u32 << max_z.min(10)) as f64) / cad_span_max).max(1e-6);
    let layer_filter = layers.and_then(|ls| {
        let s: HashSet<String> = ls
            .iter()
            .map(|l| l.trim().to_ascii_lowercase())
            .filter(|l| !l.is_empty())
            .collect();
        if s.is_empty() { None } else { Some(s) }
    });
    let opts = RichBuildOptions {
        px_per_unit: max_zoom_px_per_unit,
        cull_bbox: None,
        view_span_world: cad_span_max * 2.0,
        allow_subpixel_cull: false,
        allow_mega_guard: false,
        text_only: false,
        expand_complex_linetypes: fmt != "geojson",
        generate_hatch_patterns: fmt != "geojson",
        decode_rasters: fmt != "geojson",
        shx_dir: shx_dir.map(String::from),
        layer_filter,
    };
    let ir = build_rich_scene_ir_prepared(&doc, path, &prepared, &opts);

    if fmt == "geojson" {
        let out_root = Path::new(out_dir);
        fs::create_dir_all(out_root).map_err(|e| format!("mkdir {out_dir} failed: {e}"))?;
        let gj_path = out_root.join("features.geojson");
        let feature_count =
            export_ir_to_geojson(&ir, mapper.as_ref(), do_rot, cos_a, sin_a, &gj_path)?;
        let (bounds_out, wgs84_out, mercator_out) = if let Some(ref m) = mapper {
            let mbox = m.bbox_cad_to_mercator(cad_box);
            let (lon_min, lat_min) = mercator_to_lonlat(mbox.0, mbox.1);
            let (lon_max, lat_max) = mercator_to_lonlat(mbox.2, mbox.3);
            (
                [lon_min, lat_min, lon_max, lat_max],
                Some([lon_min, lat_min, lon_max, lat_max]),
                Some([mbox.0, mbox.1, mbox.2, mbox.3]),
            )
        } else {
            ([cad_box.0, cad_box.1, cad_box.2, cad_box.3], None, None)
        };
        let tilemap_path = out_root.join("tilemap.json");
        let index_html_path = out_root.join("index.html");
        let outcome = TilePyramidOutcome {
            ok: true,
            out_dir: out_dir.to_string(),
            tilemap_path: tilemap_path.to_string_lossy().into_owned(),
            index_html_path: index_html_path.to_string_lossy().into_owned(),
            mode: "geojson".to_string(),
            layout: ir.active_layout.clone(),
            theme: theme.to_string(),
            format: "geojson".to_string(),
            tile_size,
            min_zoom: min_z,
            max_zoom: max_z,
            tile_count: 0,
            skipped_empty_tiles: 0,
            capped_by_max_tiles: false,
            bounds: bounds_out,
            cad_bbox: [cad_box.0, cad_box.1, cad_box.2, cad_box.3],
            wgs84_bbox: wgs84_out,
            mercator_bbox: mercator_out,
            epsg: mapper.as_ref().and_then(|m| m.epsg),
            geodata,
            indexed_entities: ir.primitives.len(),
            indexed_labels: 0,
            elapsed_ms: t0.elapsed().as_millis() as u64,
            gcp_fit: mapper.as_ref().and_then(|m| m.gcp_fit.clone()),
            geojson_path: Some(gj_path.to_string_lossy().into_owned()),
            feature_count: Some(feature_count),
        };
        let json_text = serde_json::to_string_pretty(&outcome)
            .map_err(|e| format!("serialize tilemap.json failed: {e}"))?;
        fs::write(&tilemap_path, json_text)
            .map_err(|e| format!("write tilemap.json failed: {e}"))?;
        return Ok(outcome);
    }

    let theme_mode = ThemeMode::parse(theme);
    let ctb_map: Option<CtbMap> = ctb_path
        .map(|cp| parse_ctb_file(Path::new(cp)))
        .filter(|m| !m.is_empty());
    let lut = PaletteLut::new_with_ctb(theme_mode, ctb_map.as_ref());

    // Collect visible text labels from RichSceneIR and build spatial RTree
    let label_points = collect_text_label_points_from_ir(&ir, do_rot, cos_a, sin_a);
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

    // Precompute world clip bboxes so clipped primitives don't inflate empty tiles
    let clip_bboxes: Vec<Option<[f64; 4]>> = ir.clips.iter().map(|c| c.world_bbox()).collect();

    // Build R*-Tree directly over `ir.primitives` indices (preserves draw order after sort)
    let mut rtree_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> =
        Vec::with_capacity(ir.primitives.len());
    for (idx, prim) in ir.primitives.iter().enumerate() {
        let Some(mut wb) = prim.world_bbox() else {
            continue;
        };
        if let Some(cid) = prim.clip_id() {
            let is_inverted = ir
                .clips
                .get(cid as usize)
                .map(|c| c.inverted)
                .unwrap_or(false);
            if !is_inverted {
                if let Some(Some(cb)) = clip_bboxes.get(cid as usize) {
                    wb[0] = wb[0].max(cb[0]);
                    wb[1] = wb[1].max(cb[1]);
                    wb[2] = wb[2].min(cb[2]);
                    wb[3] = wb[3].min(cb[3]);
                    if wb[2] < wb[0] || wb[3] < wb[1] {
                        continue;
                    }
                }
            }
        }
        let rot_b = if do_rot {
            let corners = [
                (wb[0], wb[1]),
                (wb[2], wb[1]),
                (wb[2], wb[3]),
                (wb[0], wb[3]),
            ];
            let (mut x0, mut y0, mut x1, mut y1) =
                (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
            for (cx, cy) in corners {
                let (rx, ry) = rot_xy(cx, cy, cos_a, sin_a);
                x0 = x0.min(rx);
                y0 = y0.min(ry);
                x1 = x1.max(rx);
                y1 = y1.max(ry);
            }
            (x0, y0, x1, y1)
        } else {
            (wb[0], wb[1], wb[2], wb[3])
        };
        let mut ib = if let Some(ref m) = mapper {
            m.bbox_cad_to_mercator(rot_b)
        } else {
            rot_b
        };
        if !is_finite_box(ib) {
            continue;
        }
        if matches!(prim, RichPrimitive::PositionedText { .. }) {
            let tpad = if mapper.is_some() {
                ((ib.2 - ib.0).abs().max((ib.3 - ib.1).abs()) * 0.25).max(1e-6)
            } else {
                cad_span_max * 0.004
            };
            ib = (ib.0 - tpad, ib.1 - tpad, ib.2 + tpad, ib.3 + tpad);
        }
        rtree_items.push(GeomWithData::new(
            Rectangle::from_corners([ib.0, ib.1], [ib.2, ib.3]),
            idx,
        ));
    }
    let indexed_entities = rtree_items.len();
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
            let sq_span = cad_span_max;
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

    let mut dirs = HashSet::new();
    for job in &jobs {
        dirs.insert((job.z, job.tx));
    }
    for (z, tx) in dirs {
        fs::create_dir_all(out_root.join(z.to_string()).join(tx.to_string()))
            .map_err(|e| format!("mkdir tile dir failed: {e}"))?;
    }

    let shx_registry = cached_shx_registry(shx_dir.filter(|s| !s.trim().is_empty()).map(Path::new));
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
                    let (clon, clat) = mercator_to_lonlat(0.5 * (mx0 + mx1), 0.5 * (my0 + my1));
                    let (cwx, cwy) = match m.mode {
                        GeoMappingMode::DirectCrs { epsg } => {
                            wgs84_to_crs_with_ref(clon, clat, epsg, Some(raw_cad_bbox.0))
                                .unwrap_or((clon, clat))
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
                                    (clon - reference[0])
                                        * 111_319.49
                                        * reference[1].to_radians().cos().abs().max(0.01),
                                    (clat - reference[1]) * 111_319.49,
                                )
                            } else {
                                let (cx, cy) =
                                    wgs84_to_crs_with_ref(clon, clat, epsg, Some(reference[0]))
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
                            let de = (clon - lon0)
                                * 111_319.49
                                * lat0.to_radians().cos().abs().max(0.01);
                            (
                                design[0] + (de * uy + dn * ux) / scale,
                                design[1] + (-de * ux + dn * uy) / scale,
                            )
                        }
                        GeoMappingMode::GcpMercator { a, b, tx, ty } => {
                            let det = (a * a + b * b).max(1e-18);
                            let dx = 0.5 * (mx0 + mx1) - tx;
                            let dy = 0.5 * (my0 + my1) - ty;
                            ((a * dx + b * dy) / det, (-b * dx + a * dy) / det)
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

                let mut emitter = TileEmitter {
                    ir: &ir,
                    shx_registry: &shx_registry,
                    proj: &proj,
                    lut: &lut,
                    pixmap,
                    clip_cache: HashMap::new(),
                    font: font.as_ref(),
                    glyph_cache,
                    stroke_w: 1.0,
                    transparent_bg,
                    drawn: 0,
                };
                for &idx in &job.indices {
                    if let Some(prim) = ir.primitives.get(idx) {
                        emitter.emit_primitive(prim);
                    }
                }

                if emitter.drawn == 0
                    || (transparent_bg && !emitter.pixmap.data().chunks_exact(4).any(|px| px[3] > 0))
                {
                    return Ok(None);
                }
                let bytes = encode_tile_bytes(&emitter.pixmap, fmt)?;
                let tile_path = out_root
                    .join(job.z.to_string())
                    .join(job.tx.to_string())
                    .join(format!("{}.{fmt}", job.ty));
                fs::write(&tile_path, &bytes)
                    .map_err(|e| format!("write tile {} failed: {e}", tile_path.display()))?;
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
        layout: ir.active_layout.clone(),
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
        indexed_entities,
        indexed_labels: label_points.len(),
        elapsed_ms,
        gcp_fit: mapper.as_ref().and_then(|m| m.gcp_fit.clone()),
        geojson_path: None,
        feature_count: None,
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

    #[test]
    fn test_gcp_four_param_fit_and_geojson_export() {
        use acadrust::entities::{Circle, Line, LwPolyline, Text};
        use acadrust::{CadDocument, DxfWriter, EntityType, Vector2, Vector3};

        // Ground truth: site in Shenzhen (114.057868, 22.543099), CAD in meters rotated 30 deg CCW
        let (mx0, my0) = lonlat_to_mercator(114.057868, 22.543099);
        let theta = 30.0_f64.to_radians();
        let cos_lat = 22.543099_f64.to_radians().cos();
        let scale_merc = 1.0 / cos_lat; // 1 CAD unit = 1 ground meter
        let cad_to_ll = |x: f64, y: f64| {
            let rx = (x * theta.cos() - y * theta.sin()) * scale_merc;
            let ry = (x * theta.sin() + y * theta.cos()) * scale_merc;
            mercator_to_lonlat(mx0 + rx, my0 + ry)
        };

        let mut gcps = Vec::new();
        for &(cx, cy) in &[(0.0, 0.0), (100.0, 0.0), (100.0, 60.0), (0.0, 60.0)] {
            let (lon, lat) = cad_to_ll(cx, cy);
            let parsed = parse_gcp_arg(&format!("{cx},{cy},{lon:.8},{lat:.8}")).unwrap();
            gcps.push(parsed);
        }

        let mapper = CadGeoMapper::from_inputs(None, None, None, (0.0, 0.0, 100.0, 60.0), &gcps, 0)
            .unwrap()
            .unwrap();
        let fit = mapper.gcp_fit.as_ref().unwrap();
        assert_eq!(fit.count, 4);
        assert!(fit.rms_m < 0.02, "rms_m={}", fit.rms_m);
        assert!((fit.scale_m_per_unit - 1.0).abs() < 0.01, "scale={}", fit.scale_m_per_unit);
        assert!((fit.rotation_deg - 30.0).abs() < 0.05, "rot={}", fit.rotation_deg);

        // Verify an unseen interior point (50, 30) maps to exact WGS84
        let (exp_lon, exp_lat) = cad_to_ll(50.0, 30.0);
        let (got_lon, got_lat) = mapper.cad_to_wgs84(50.0, 30.0);
        assert!((got_lon - exp_lon).abs() < 1e-6);
        assert!((got_lat - exp_lat).abs() < 1e-6);

        // Build a small DXF and test both GCP tile pyramid + GeoJSON export end-to-end
        let tmp_dxf = std::env::temp_dir().join(format!("cadpeek_gcp_test_{}.dxf", std::process::id()));
        let tmp_out = std::env::temp_dir().join(format!("cadpeek_gcp_gj_{}", std::process::id()));
        let mut doc = CadDocument::new();
        let mut poly = LwPolyline::new();
        poly.close();
        for (x, y) in [(0.0, 0.0), (100.0, 0.0), (100.0, 60.0), (0.0, 60.0)] {
            poly.add_point(Vector2::new(x, y));
        }
        doc.add_entity(EntityType::LwPolyline(poly)).unwrap();
        doc.add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 100.0, 60.0, 0.0)))
            .unwrap();
        doc.add_entity(EntityType::Circle(Circle::from_coords(50.0, 30.0, 0.0, 5.0)))
            .unwrap();
        doc.add_entity(EntityType::Text(
            Text::with_value("BUILDING-A".to_string(), Vector3::new(50.0, 30.0, 0.0))
                .with_height(2.0),
        ))
        .unwrap();
        DxfWriter::new(&doc).write_to_file(&tmp_dxf).unwrap();

        let gj_res = generate_tiles_with_opts_rs(
            tmp_dxf.to_str().unwrap(),
            tmp_out.to_str().unwrap(),
            "Model",
            false,
            "color",
            16,
            17,
            256,
            "geojson",
            None,
            None,
            None,
            None,
            &gcps,
        )
        .unwrap();
        assert_eq!(gj_res.mode, "geojson");
        assert!(gj_res.wgs84_bbox.is_some());
        assert!(gj_res.feature_count.unwrap_or(0) >= 4);
        let gj_text = fs::read_to_string(gj_res.geojson_path.as_ref().unwrap()).unwrap();
        let gj_val: serde_json::Value = serde_json::from_str(&gj_text).unwrap();
        assert_eq!(gj_val["type"], "FeatureCollection");
        assert_eq!(gj_val["crs_mode"], "WGS84");
        assert!(gj_val["features"].as_array().unwrap().len() >= 4);

        let _ = fs::remove_file(&tmp_dxf);
        let _ = fs::remove_dir_all(&tmp_out);
    }
}
