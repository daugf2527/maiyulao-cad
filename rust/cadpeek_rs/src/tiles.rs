//! Pure-Rust GeoData extractor, coordinate projection engine, R*-tree spatial indexer,
//! `rayon` multi-core Slippy/Deep-Zoom tile pyramid generator & Leaflet previewer.
//!
//! Powered directly by the single lossless `RichSceneIR` frontend (`rich_ir::normalize`) —
//! zero duplicated CAD entity walkers; tiles automatically inherit `SORTENTSTABLE` draw order,
//! recursive XREFs, nested XCLIP, non-rectangular VPCLIP, complex linetypes, `explode()`,
//! SHX fonts, and real attached `RasterImage`s.

use crate::ctb::CtbMap;
use crate::render::{
    load_cached_doc, PaletteLut, PixelProjector, RasterCanvas, ThemeMode,
};
use crate::rich_ir::{
    build_rich_scene_ir_prepared_with_font, PreparedLayout, RichBuildOptions, RichPrimitive, RichSceneIR,
};
use crate::{is_finite_box, rot_xy};
use clip_view::{ClipView, Shape, Visible};
use acadrust::objects::ObjectType;
use acadrust::CadDocument;
use crate::lazy_font::LazyFont as Font;
use rayon::prelude::*;
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;
use tiny_skia::{Color as SkColor, Pixmap};

mod clip_view;
mod wkt_lex;

const EARTH_RADIUS_M: f64 = 6_378_137.0;
const EARTH_HALF_CIRC_M: f64 = PI * EARTH_RADIUS_M;
const MAX_MERCATOR_LAT: f64 = 85.0511287798066;
const MAX_TILES_HARD_CAP: usize = 4096;
/// Deepest zoom a tile export emits; `min_zoom`/`max_zoom` are clamped to it and a previous
/// export's manifest is trusted only up to it (#1293).
const MAX_EXPORT_ZOOM: u32 = 22;
const MAX_TILE_CLIP_MASKS: usize = 16;
const MAX_TILE_GLYPH_CACHE_BYTES: usize = 4 * 1024 * 1024;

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
    handle_hex: String,
    version: i32,
    coordinate_type: i16,
    design_point: [f64; 3],
    reference_point: [f64; 3],
    north_direction: [f64; 2],
    has_explicit_north: bool,
    scale_factor: f64,
    has_explicit_scale: bool,
    vertical_scale_factor: f64,
    definition: String,
    wkt_304: String,
    datum_303: String,
    geo_rss_tag: String,
}

fn lookup_csmap_crs_key(raw_key: &str) -> (Option<u32>, bool) {
    let key = raw_key.trim();
    if key.is_empty() {
        return (None, false);
    }
    let upper = key.to_ascii_uppercase();
    match upper.as_str() {
        "LL84" | "WGS84" | "WGS 84" | "GCS_WGS_1984" | "EPSG:4326" => return (Some(4326), true),
        "LL-CGCS2000" | "CGCS2000.LL" | "CGCS2000" | "GCS_CHINA_GEODETIC_COORDINATE_SYSTEM_2000"
        | "EPSG:4490" => return (Some(4490), true),
        "LL83" | "NAD83" | "GCS_NORTH_AMERICAN_1983" | "EPSG:4269" => return (Some(4269), true),
        "ETRS89" | "LL-ETRF89" | "EPSG:4258" => return (Some(4258), true),
        "WGS84.PSEUDOMERCATOR" | "GOOGLE-MERCATOR" | "WEB-MERCATOR" | "POPULAR VISUALISATION CRS / MERCATOR"
        | "WGS 84 / PSEUDO-MERCATOR" | "EPSG:3857" => return (Some(3857), false),
        "OSGB1936.NATIONALGRID" | "BRITISHNATGRID" | "OSGB 1936 / BRITISH NATIONAL GRID"
        | "EPSG:27700" => return (Some(27700), false),
        "ESTONIA97" | "EST97" | "EST97 / ESTONIAN NATIONAL GRID" | "EPSG:3301" => {
            return (Some(3301), false)
        }
        "RGF93.LAMBERT-93" | "LAMBERT93" | "RGF93 / LAMBERT-93" | "EPSG:2154" => {
            return (Some(2154), false)
        }
        "ETRS89.LAEA" | "ETRS89 / LAEA EUROPE" | "EPSG:3035" => return (Some(3035), false),
        _ => {}
    }
    // CS-Map UTM84-<zone>N/S or WGS84.UTM-<zone>N/S
    for prefix in ["UTM84-", "WGS84.UTM-", "UTM-WGS84-"] {
        if let Some(rest) = upper.strip_prefix(prefix) {
            if let Some(z_str) = rest.strip_suffix('N') {
                if let Ok(zone) = z_str.parse::<u32>() {
                    if (1..=60).contains(&zone) {
                        return (Some(32600 + zone), false);
                    }
                }
            } else if let Some(z_str) = rest.strip_suffix('S') {
                if let Ok(zone) = z_str.parse::<u32>() {
                    if (1..=60).contains(&zone) {
                        return (Some(32700 + zone), false);
                    }
                }
            }
        }
    }
    // CS-Map CGCS2000 3-degree Gauss-Kruger zone / central meridian keys
    if let Some(z_str) = upper.strip_prefix("CGCS2000.GAUSSKRUGER-3D-") {
        if let Ok(zone) = z_str.parse::<u32>() {
            if (25..=45).contains(&zone) {
                return (Some(4513 + (zone - 25)), false);
            }
        }
    }
    if let Some(cm_str) = upper
        .strip_prefix("CGCS2000.GAUSSKRUGER-CM-")
        .and_then(|s| s.strip_suffix('E'))
    {
        if let Ok(cm) = cm_str.parse::<u32>() {
            if (75..=135).contains(&cm) && (cm - 75) % 3 == 0 {
                return (Some(4534 + (cm - 75) / 3), false);
            }
        }
    }
    (None, false)
}

fn geodata_units_to_meters(units_code: i32) -> Option<f64> {
    if !(0..=i16::MAX as i32).contains(&units_code) {
        return None;
    }
    cad_plugin_api::rule_pack::insertion_unit(units_code as i16)
        .map(|(_, _, len_to_m)| len_to_m)
        .filter(|s| s.is_finite() && *s > 0.0)
}

#[inline]
fn normalize_north_vec(nx: f64, ny: f64) -> Option<[f64; 2]> {
    if !nx.is_finite() || !ny.is_finite() {
        return None;
    }
    let len = nx.hypot(ny);
    if len <= 1e-9 || !len.is_finite() {
        return None;
    }
    Some([nx / len, ny / len])
}

/// Extract EPSG code, CRS name, and geographic-degree flag from MapGuide XML or WKT string.
pub fn parse_crs_from_definition(raw_def: &str) -> (Option<u32>, Option<String>, bool) {
    let def = raw_def.replace("^J", "\n");
    let trimmed = def.trim();
    if trimmed.is_empty() {
        return (None, None, false);
    }

    let mut crs_name: Option<String> = None;
    let mut epsg: Option<u32> = None;
    let mut saw_geo_tag = false;
    let mut saw_proj_tag = false;

    // 1. Structured XML parsing via `quick_xml` for MapGuide / GML CRS definitions
    if trimmed.contains('<') {
        use quick_xml::events::Event;
        let mut reader = quick_xml::Reader::from_str(trimmed);
        reader.config_mut().trim_text(true);
        let mut fallback_name: Option<String> = None;
        let mut in_name = false;
        let mut in_authority_code = false;
        let mut in_crs_element = false;
        let mut crs_epsg_fallback: Option<u32> = None;
        loop {
            let event = reader.read_event();
            let is_empty = matches!(&event, Ok(Event::Empty(_)));
            match event {
                Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                    let local_name = e.local_name();
                    let local: &str = local_name.as_ref();
                    if local.eq_ignore_ascii_case("ProjectedCoordinateSystem")
                        || local.eq_ignore_ascii_case("ProjectedCRS")
                    {
                        saw_proj_tag = true;
                        in_crs_element = true;
                        if crs_name.is_none() {
                            for attr in e.attributes().flatten() {
                                if attr.key.as_ref().eq_ignore_ascii_case("id") {
                                    if let Ok(v) = attr.normalized_value(quick_xml::XmlVersion::default()) {
                                        let s = v.trim();
                                        if !s.is_empty() {
                                            crs_name = Some(s.to_string());
                                        }
                                    }
                                }
                            }
                        }
                    } else if local.eq_ignore_ascii_case("GeographicCoordinateSystem")
                        || local.eq_ignore_ascii_case("GeographicCRS")
                    {
                        saw_geo_tag = true;
                        in_crs_element = true;
                        if crs_name.is_none() {
                            for attr in e.attributes().flatten() {
                                if attr.key.as_ref().eq_ignore_ascii_case("id") {
                                    if let Ok(v) = attr.normalized_value(quick_xml::XmlVersion::default()) {
                                        let s = v.trim();
                                        if !s.is_empty() {
                                            crs_name = Some(s.to_string());
                                        }
                                    }
                                }
                            }
                        }
                    } else if local.eq_ignore_ascii_case("Alias") && epsg.is_none() {
                        let mut alias_id: Option<u32> = None;
                        let mut is_cs_type = false;
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref().eq_ignore_ascii_case("id") {
                                if let Ok(v) = attr.normalized_value(quick_xml::XmlVersion::default()) {
                                    let s = v.trim();
                                    if (4..=5).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit()) {
                                        alias_id = s.parse::<u32>().ok();
                                    }
                                }
                            } else if attr.key.as_ref().eq_ignore_ascii_case("type") {
                                if let Ok(v) = attr.normalized_value(quick_xml::XmlVersion::default()) {
                                    if v.trim().eq_ignore_ascii_case("CoordinateSystem") {
                                        is_cs_type = true;
                                    }
                                }
                            }
                        }
                        if is_cs_type {
                            if let Some(code) = alias_id {
                                epsg = Some(code);
                            }
                        }
                    } else if local.eq_ignore_ascii_case("Name") {
                        in_name = true;
                    } else if local.eq_ignore_ascii_case("AuthorityCode") {
                        in_authority_code = true;
                    }
                    // Empty XML elements have no matching End event. Reset the
                    // parser state immediately so later siblings cannot be
                    // mistaken for text inside the empty element.
                    if is_empty {
                        if local.eq_ignore_ascii_case("Name") {
                            in_name = false;
                        } else if local.eq_ignore_ascii_case("AuthorityCode") {
                            in_authority_code = false;
                        } else if local.eq_ignore_ascii_case("ProjectedCoordinateSystem")
                            || local.eq_ignore_ascii_case("ProjectedCRS")
                            || local.eq_ignore_ascii_case("GeographicCoordinateSystem")
                            || local.eq_ignore_ascii_case("GeographicCRS")
                        {
                            in_crs_element = false;
                        }
                    }
                }
                Ok(Event::Text(ref e)) => {
                    let txt = e.xml10_content();
                    let s = txt.trim();
                    if in_name && fallback_name.is_none() && !s.is_empty() {
                        fallback_name = Some(s.to_string());
                    }
                    if in_authority_code && epsg.is_none() {
                        if (4..=5).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit()) {
                            epsg = s.parse::<u32>().ok();
                        }
                    }
                    if in_crs_element && crs_epsg_fallback.is_none() {
                        // Extract 4-5 digit EPSG code inside CRS element text (e.g., urn:ogc:def:crs:EPSG::3857)
                        let bytes = s.as_bytes();
                        let mut i = 0;
                        while i < bytes.len() {
                            if bytes[i].is_ascii_digit() {
                                let start = i;
                                while i < bytes.len() && bytes[i].is_ascii_digit() {
                                    i += 1;
                                }
                                if (4..=5).contains(&(i - start)) {
                                    if let Ok(code) = s[start..i].parse::<u32>() {
                                        crs_epsg_fallback = Some(code);
                                        break;
                                    }
                                }
                            } else {
                                i += 1;
                            }
                        }
                    }
                }
                Ok(Event::End(ref e)) => {
                    let local_name = e.local_name();
                    let local: &str = local_name.as_ref();
                    if local.eq_ignore_ascii_case("Name") {
                        in_name = false;
                    } else if local.eq_ignore_ascii_case("AuthorityCode") {
                        in_authority_code = false;
                    } else if local.eq_ignore_ascii_case("ProjectedCoordinateSystem")
                        || local.eq_ignore_ascii_case("ProjectedCRS")
                        || local.eq_ignore_ascii_case("GeographicCoordinateSystem")
                        || local.eq_ignore_ascii_case("GeographicCRS")
                    {
                        in_crs_element = false;
                    }
                }
                Ok(Event::Eof) | Err(_) => break,
                _ => {}
            }
        }
        if crs_name.is_none() {
            crs_name = fallback_name;
        }
        if epsg.is_none() {
            epsg = crs_epsg_fallback;
        }
    }

    // 2. WKT1 (`PROJCS`/`GEOGCS`) and WKT2 (`PROJCRS`/`GEOGCRS`) CRS Name fallback
    if crs_name.is_none() {
        crs_name = wkt_lex::crs_name(trimmed)
            .map(|name| name.trim().to_string())
            .filter(|s| !s.is_empty());
    }

    // WKT1 outer AUTHORITY["EPSG","xxxx"] and WKT2 ID["EPSG",xxxx] (last match is top-level CRS authority)
    if epsg.is_none() {
        epsg = wkt_lex::last_epsg_authority(trimmed);
    }

    // Generic EPSG[^0-9]*([0-9]{4,5}) (bounded <=16 non-digit chars so MapGuide <Namespace>EPSG Code</Namespace> never bleeds into Datum/Ellipsoid)
    if epsg.is_none() {
        epsg = wkt_lex::generic_epsg(trimmed);
    }

    // 3. Bare CS-Map / short CRS identifier (common in R2007/R2009 GEODATA v1 group code 301)
    let is_bare_key = !trimmed.contains('<')
        && !trimmed.contains('[')
        && !trimmed.contains('\n')
        && trimmed.len() <= 80;
    if is_bare_key && crs_name.is_none() {
        crs_name = Some(trimmed.to_string());
    }
    let mut csmap_geo_deg = false;
    if epsg.is_none() {
        if let Some(name) = crs_name.as_deref() {
            let (mapped_epsg, mapped_deg) = lookup_csmap_crs_key(name);
            if mapped_epsg.is_some() {
                epsg = mapped_epsg;
                csmap_geo_deg = mapped_deg;
            }
        }
    }

    let upper_head: String = trimmed.chars().take(64).collect::<String>().to_ascii_uppercase();
    let is_wkt_geo = (upper_head.starts_with("GEOGCS[") || upper_head.starts_with("GEOGCRS["))
        && !trimmed.to_ascii_uppercase().contains("PROJCS[")
        && !trimmed.to_ascii_uppercase().contains("PROJCRS[");

    let is_geo_deg = matches!(epsg, Some(4326 | 4490 | 4269 | 4258 | 4610 | 4214))
        || csmap_geo_deg
        || (saw_geo_tag && !saw_proj_tag)
        || is_wkt_geo;

    (epsg, crs_name, is_geo_deg)
}

/// Resolve CRS metadata across `AcDbGeoData` v1 (`301` key + `304` WKT + `303` datum),
/// v2 (`303+301` MapGuide XML), and v3 (`303+301` XML / WKT1 / WKT2) without dropping `304`.
fn resolve_geodata_crs(
    def_301: &str,
    wkt_304: &str,
    datum_303: &str,
) -> (Option<u32>, Option<String>, bool, String) {
    let d301 = def_301.trim();
    let d304 = wkt_304.trim();
    let d303 = datum_303.trim();

    let (e301, n301, g301) = parse_crs_from_definition(d301);
    let (e304, n304, g304) = parse_crs_from_definition(d304);
    let (e303, n303, g303) = if d301.is_empty() && d304.is_empty() {
        parse_crs_from_definition(d303)
    } else {
        (None, None, false)
    };

    let epsg = e301.or(e304).or(e303);
    // If 301 was only an unresolved custom key while 304 had a rich WKT CRS name + EPSG,
    // prefer the structured name when 301 had no EPSG; otherwise preserve 301's canonical ID.
    let crs_name = if e301.is_none() && e304.is_some() && n304.is_some() {
        n304.or(n301)
    } else {
        n301.or(n304).or(n303)
    };
    let is_geo_deg = if e301.is_some() {
        g301
    } else if e304.is_some() {
        g304
    } else {
        g301 || g304 || g303
    };
    let canonical_def = if !d301.is_empty() && !d304.is_empty() && !d301.contains('<') && !d301.contains('[') {
        d304.to_string()
    } else if !d301.is_empty() {
        def_301.to_string()
    } else if !d304.is_empty() {
        wkt_304.to_string()
    } else {
        datum_303.to_string()
    };

    (epsg, crs_name, is_geo_deg, canonical_def)
}

/// Extract a candidate raw WKT1/WKT2 CRS string from `AcDbGeoData` fields (`301`/`304`/`303`).
fn extract_wkt_candidate(def_301: &str, wkt_304: &str, datum_303: &str) -> Option<String> {
    for raw in [def_301, wkt_304, datum_303] {
        let cleaned = raw.replace("^J", "\n");
        let trimmed = cleaned.trim();
        if !trimmed.is_empty() && !trimmed.contains('<') && trimmed.contains('[') {
            return Some(trimmed.to_string());
        }
    }
    None
}

fn parse_georss_point(tag: &str) -> Option<(f64, f64)> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_str(tag);
    reader.config_mut().trim_text(true);
    let mut in_point = false;
    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                if e.name().as_ref().eq_ignore_ascii_case("georss:point") {
                    in_point = true;
                }
            }
            Ok(Event::Text(ref e)) if in_point => {
                let txt = e.xml10_content();
                let mut parts = txt.split_whitespace();
                let lat: f64 = parts.next()?.parse().ok()?;
                let lon: f64 = parts.next()?.parse().ok()?;
                if lat.is_finite()
                    && lon.is_finite()
                    && (-90.0..=90.0).contains(&lat)
                    && (-180.0..=180.0).contains(&lon)
                {
                    return Some((lon, lat));
                }
                return None;
            }
            Ok(Event::End(ref e)) if e.name().as_ref().eq_ignore_ascii_case("georss:point") => {
                in_point = false;
            }
            Ok(Event::Eof) | Err(_) => return None,
            _ => {}
        }
    }
}

fn normalize_geographic_ref_point(
    mut ref_pt: [f64; 3],
    is_geo_deg: bool,
    georss_pt: Option<(f64, f64)>,
) -> [f64; 3] {
    if !is_geo_deg {
        return ref_pt;
    }
    let (rx, ry) = (ref_pt[0], ref_pt[1]);
    if !rx.is_finite() || !ry.is_finite() {
        return ref_pt;
    }
    // Unambiguous (lat, lon) swap when |y| > 90 and |x| <= 90 (e.g. R2009 v1 geographic lat/lon order)
    if ry.abs() > 90.0 && ry.abs() <= 180.0 && rx.abs() <= 90.0 {
        ref_pt[0] = ry;
        ref_pt[1] = rx;
        return ref_pt;
    }
    // Cross-check against <georss:point>lat lon</georss:point> when both axes lie in [-90, 90]
    if let Some((gr_lon, gr_lat)) = georss_pt {
        let d_direct = (rx - gr_lon).hypot(ry - gr_lat);
        let d_swapped = (ry - gr_lon).hypot(rx - gr_lat);
        if d_swapped < 0.05 && d_swapped + 0.5 < d_direct {
            ref_pt[0] = ry;
            ref_pt[1] = rx;
        }
    }
    ref_pt
}

struct ParsedGeoData {
    info: GeoDataInfo,
    georss_pt: Option<(f64, f64)>,
    canonical_def: String,
}

fn parse_geodata(raw: &RawGeoFields, source: &'static str) -> ParsedGeoData {
    let (epsg, crs_name, mut is_geographic_deg, canonical_def) =
        resolve_geodata_crs(&raw.definition, &raw.wkt_304, &raw.datum_303);
    if raw.coordinate_type == 3 {
        is_geographic_deg = true;
    }
    let clean_snippet = {
        let collapsed: String = canonical_def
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
    let north = normalize_north_vec(raw.north_direction[0], raw.north_direction[1])
        .unwrap_or([0.0, 1.0]);
    let scale = if raw.scale_factor.is_finite() && raw.scale_factor > 0.0 {
        raw.scale_factor
    } else {
        1.0
    };
    let georss_pt = parse_georss_point(&raw.geo_rss_tag);
    let reference_point =
        normalize_geographic_ref_point(raw.reference_point, is_geographic_deg, georss_pt);
    let info = GeoDataInfo {
        epsg,
        crs_name,
        crs_xml_snippet: clean_snippet,
        design_point: raw.design_point,
        reference_point,
        north_direction: north,
        scale_factor: scale,
        is_geographic_deg,
        source,
    };
    ParsedGeoData { info, georss_pt, canonical_def }
}

fn scan_dxf_geodata_reader<R: BufRead>(mut reader: R) -> Option<RawGeoFields> {
    let mut code_buf = Vec::with_capacity(64);
    let mut val_buf = Vec::with_capacity(256);
    let mut in_geodata = false;
    let mut found = false;
    let mut version: i32 = 2;
    let mut in_mesh_section = false;
    let mut in_civil_section = false;
    let mut north_x: Option<f64> = None;
    let mut north_y: Option<f64> = None;
    let mut north_angle_deg_52: Option<f64> = None;
    let mut civil_north_deg_54: Option<f64> = None;
    let mut civil_north_rad_140: Option<f64> = None;
    let mut scale_40: Option<f64> = None;
    let mut scale_46: Option<f64> = None;
    let mut units_91: Option<i32> = None;
    let mut chunks_301: Vec<String> = Vec::new();
    let mut chunks_303: Vec<String> = Vec::new();
    let mut ordered_301_303: Vec<String> = Vec::new();
    let mut fields = RawGeoFields {
        version: 2,
        north_direction: [0.0, 1.0],
        scale_factor: 1.0,
        vertical_scale_factor: 1.0,
        ..Default::default()
    };

    loop {
        code_buf.clear();
        if reader.read_until(b'\n', &mut code_buf).unwrap_or(0) == 0 {
            break;
        }
        val_buf.clear();
        if reader.read_until(b'\n', &mut val_buf).unwrap_or(0) == 0 {
            break;
        }
        let code = std::str::from_utf8(&code_buf).unwrap_or("").trim();
        let val_cow = String::from_utf8_lossy(&val_buf);
        let val = val_cow.trim_end_matches(&['\r', '\n'][..]);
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
            "5" if fields.handle_hex.is_empty() => fields.handle_hex = vtrim.to_ascii_uppercase(),
            "3" if vtrim == "CIVIL3D_DATA_BEGIN" => in_civil_section = true,
            "4" if vtrim == "CIVIL3D_DATA_END" => in_civil_section = false,
            "93" if !in_civil_section => in_mesh_section = true,
            "96" => in_mesh_section = true,
            "90" => version = vtrim.parse().unwrap_or(version),
            "70" => fields.coordinate_type = vtrim.parse().unwrap_or(fields.coordinate_type),
            "10" => fields.design_point[0] = vtrim.parse().unwrap_or(fields.design_point[0]),
            "20" => fields.design_point[1] = vtrim.parse().unwrap_or(fields.design_point[1]),
            "30" => fields.design_point[2] = vtrim.parse().unwrap_or(fields.design_point[2]),
            "11" => fields.reference_point[0] = vtrim.parse().unwrap_or(fields.reference_point[0]),
            "21" => fields.reference_point[1] = vtrim.parse().unwrap_or(fields.reference_point[1]),
            "31" => fields.reference_point[2] = vtrim.parse().unwrap_or(fields.reference_point[2]),
            // In R2009 GEODATA v1, codes 12/22 after code 93 are source mesh points, NOT north_direction!
            "12" if !in_mesh_section && !in_civil_section => {
                if let Ok(v) = vtrim.parse::<f64>() {
                    north_x = Some(v);
                }
            }
            "22" if !in_mesh_section && !in_civil_section => {
                if let Ok(v) = vtrim.parse::<f64>() {
                    north_y = Some(v);
                }
            }
            "52" if !in_civil_section => {
                if let Ok(v) = vtrim.parse::<f64>() {
                    north_angle_deg_52 = Some(v);
                }
            }
            "54" if in_civil_section => {
                if let Ok(v) = vtrim.parse::<f64>() {
                    civil_north_deg_54 = Some(v);
                }
            }
            "140" if in_civil_section => {
                if let Ok(v) = vtrim.parse::<f64>() {
                    civil_north_rad_140 = Some(v);
                }
            }
            "40" => {
                if let Ok(v) = vtrim.parse::<f64>() {
                    scale_40 = Some(v);
                }
            }
            "46" => {
                if let Ok(v) = vtrim.parse::<f64>() {
                    scale_46 = Some(v);
                }
            }
            "41" => {
                if let Ok(v) = vtrim.parse::<f64>() {
                    if v.is_finite() && v > 0.0 {
                        fields.vertical_scale_factor = v;
                    }
                }
            }
            "91" => {
                if let Ok(v) = vtrim.parse::<i32>() {
                    units_91 = Some(v);
                }
            }
            "301" => {
                chunks_301.push(val.to_string());
                ordered_301_303.push(val.to_string());
            }
            "303" => {
                chunks_303.push(val.to_string());
                ordered_301_303.push(val.to_string());
            }
            "304" => fields.wkt_304.push_str(val),
            "302" => fields.geo_rss_tag = vtrim.to_string(),
            _ => {}
        }
    }

    if !found {
        return None;
    }

    fields.version = version;
    if version == 1 {
        let joined_301 = chunks_301.concat();
        let joined_303 = chunks_303.concat();
        // If 303 contains XML chunks (non-standard v1 writer), merge as XML; otherwise keep v1 301/303/304 separate
        if joined_301.contains('<') || joined_303.contains('<') {
            fields.definition = ordered_301_303.concat();
        } else {
            fields.definition = joined_301;
            fields.datum_303 = joined_303;
        }
    } else {
        fields.definition = ordered_301_303.concat();
    }

    // Resolve north_direction across v1/v2/v3 without post-93 mesh clobbering
    if let Some(nv) = north_x.zip(north_y).and_then(|(x, y)| normalize_north_vec(x, y)) {
        fields.north_direction = nv;
        fields.has_explicit_north = true;
    } else if let Some(deg) = north_angle_deg_52 {
        if deg.is_finite() {
            let rad = deg.to_radians();
            fields.north_direction = [rad.sin(), rad.cos()];
            fields.has_explicit_north = true;
        }
    } else if let Some(rad) = civil_north_rad_140.filter(|r| r.is_finite() && r.abs() > 1e-12) {
        fields.north_direction = [rad.sin(), rad.cos()];
        fields.has_explicit_north = true;
    } else if let Some(deg) = civil_north_deg_54.filter(|d| d.is_finite()) {
        let rad = deg.to_radians();
        fields.north_direction = [rad.sin(), rad.cos()];
        fields.has_explicit_north = true;
    }

    // Resolve horizontal unit scale across v2+ code 40, v1 legacy code 46, and code 91 InsUnits
    if let Some(s) = scale_40.filter(|s| s.is_finite() && *s > 0.0) {
        fields.scale_factor = s;
        fields.has_explicit_scale = true;
    } else if let Some(s) = scale_46.filter(|s| s.is_finite() && *s > 0.0) {
        fields.scale_factor = s;
        fields.has_explicit_scale = true;
    } else if let Some(s) = units_91.and_then(geodata_units_to_meters) {
        fields.scale_factor = s;
        fields.has_explicit_scale = true;
    }

    Some(fields)
}

fn scan_dxf_geodata_file(path: &Path) -> Option<RawGeoFields> {
    use std::io::{Seek, SeekFrom};
    let mut f = File::open(path).ok()?;
    let mut head = [0u8; 6];
    let n = f.read(&mut head).ok()?;
    // Skip binary DWG files (AC10xx)
    if n >= 4 && &head[..4] == b"AC10" {
        return None;
    }
    f.seek(SeekFrom::Start(0)).ok()?;
    scan_dxf_geodata_reader(BufReader::with_capacity(64 * 1024, f))
}

fn raw_fields_from_geodata_obj(
    g: &acadrust::objects::GeoData,
    v1_dxf_override: Option<&RawGeoFields>,
) -> RawGeoFields {
    let mut north = if let Some(raw) = v1_dxf_override.filter(|_| g.version <= 1) {
        raw.north_direction
    } else {
        let len = g.north_direction.x.hypot(g.north_direction.y);
        let looks_mesh_clobbered = g.version <= 1 && (!len.is_finite() || (len - 1.0).abs() > 0.05);
        if !looks_mesh_clobbered {
            if let Some(nv) = normalize_north_vec(g.north_direction.x, g.north_direction.y) {
                nv
            } else if g.civil_data_present && g.civil_north_angle_radians.is_finite() && g.civil_north_angle_radians.abs() > 1e-12 {
                [g.civil_north_angle_radians.sin(), g.civil_north_angle_radians.cos()]
            } else if g.civil_data_present && g.civil_north_angle_degrees.is_finite() {
                let rad = g.civil_north_angle_degrees.to_radians();
                [rad.sin(), rad.cos()]
            } else {
                [0.0, 1.0]
            }
        } else if g.civil_data_present && g.civil_north_angle_radians.is_finite() && g.civil_north_angle_radians.abs() > 1e-12 {
            [g.civil_north_angle_radians.sin(), g.civil_north_angle_radians.cos()]
        } else if g.civil_data_present && g.civil_north_angle_degrees.is_finite() {
            let rad = g.civil_north_angle_degrees.to_radians();
            [rad.sin(), rad.cos()]
        } else {
            normalize_north_vec(g.north_direction.x, g.north_direction.y).unwrap_or([0.0, 1.0])
        }
    };
    north = normalize_north_vec(north[0], north[1]).unwrap_or([0.0, 1.0]);

    let scale_factor = if let Some(raw) = v1_dxf_override.filter(|r| g.version <= 1 && r.has_explicit_scale) {
        raw.scale_factor
    } else if g.horizontal_unit_scale.is_finite() && g.horizontal_unit_scale > 0.0 {
        // If v1 had horizontal_unit_scale left at default 1.0 while horizontal_units specifies non-meter units
        // and no raw DXF code 40 was present, check whether v1_dxf_override was absent: in DWG v1 code 40 is always read explicitly.
        g.horizontal_unit_scale
    } else {
        geodata_units_to_meters(g.horizontal_units).unwrap_or(1.0)
    };

    RawGeoFields {
        handle_hex: format!("{:X}", g.handle.value()),
        version: g.version,
        coordinate_type: g.coordinate_type,
        design_point: [g.design_point.x, g.design_point.y, g.design_point.z],
        reference_point: [g.reference_point.x, g.reference_point.y, g.reference_point.z],
        north_direction: north,
        has_explicit_north: true,
        scale_factor,
        has_explicit_scale: true,
        vertical_scale_factor: if g.vertical_unit_scale.is_finite() && g.vertical_unit_scale > 0.0 {
            g.vertical_unit_scale
        } else {
            scale_factor
        },
        definition: g.coordinate_system_definition.clone(),
        wkt_304: g.coordinate_system_wkt.clone(),
        datum_303: g.coordinate_system_datum.clone(),
        geo_rss_tag: g.geo_rss_tag.clone(),
    }
}

struct ExtractedGeoData {
    info: GeoDataInfo,
    georss_pt: Option<(f64, f64)>,
    wkt_definition: Option<String>,
}

fn extract_geodata_with_georss(
    doc: &CadDocument,
    raw_path: Option<&Path>,
) -> Option<ExtractedGeoData> {
    let mut best_obj: Option<(&acadrust::objects::GeoData, usize)> = None;
    for obj in crate::iter_objects_deterministic(doc) {
        if let ObjectType::GeoData(g) = obj {
            let score = (!g.coordinate_system_definition.is_empty()) as usize * 4
                + (!g.coordinate_system_wkt.is_empty()) as usize * 2
                + (!g.coordinate_system_datum.is_empty()) as usize
                + (!g.geo_rss_tag.is_empty()) as usize
                + ((g.reference_point.x != 0.0 || g.reference_point.y != 0.0) as usize);
            if best_obj.map(|(_, s)| score > s).unwrap_or(true) {
                best_obj = Some((g, score));
            }
        }
    }

    let extract = |raw: RawGeoFields, source| {
        let ParsedGeoData { info, georss_pt, .. } = parse_geodata(&raw, source);
        ExtractedGeoData {
            info,
            georss_pt,
            wkt_definition: extract_wkt_candidate(&raw.definition, &raw.wkt_304, &raw.datum_303),
        }
    };
    if let Some((g, score)) = best_obj {
        let has_any_def = !g.coordinate_system_definition.is_empty()
            || !g.coordinate_system_wkt.is_empty()
            || !g.coordinate_system_datum.is_empty();
        if score > 0 || has_any_def {
            let v1_dxf = if g.version <= 1 {
                raw_path.and_then(scan_dxf_geodata_file)
            } else {
                None
            };
            let raw = raw_fields_from_geodata_obj(g, v1_dxf.as_ref());
            return Some(extract(raw, "acadrust_geodata"));
        }
    }
    raw_path.and_then(scan_dxf_geodata_file).map(|raw| extract(raw, "dxf_raw_scan"))
}

/// Normalize `underlays_and_gis.geodata` summaries across `AcDbGeoData` v1/v2/v3
/// (bridging `301`/`303`/`304`, WKT1/WKT2/CS-Map EPSG lookup, v1 mesh-safe unit `north_direction`,
/// and `40`/`46`/`91` unit scale fallbacks) so `inspect` agrees 100% with `tiles`.
pub(crate) fn normalize_underlays_geodata(
    doc: &CadDocument,
    raw_path: Option<&Path>,
    report: &mut cad_enablers::UnderlaysAndGisReport,
) -> bool {
    let mut geo_objs: Vec<(acadrust::Handle, &acadrust::objects::GeoData)> = doc
        .objects
        .iter()
        .filter_map(|(h, obj)| match obj {
            ObjectType::GeoData(g) => Some((*h, g.as_ref())),
            _ => None,
        })
        .collect();
    geo_objs.sort_by_key(|(h, _)| h.value());

    let needs_v1_scan = geo_objs.is_empty() || geo_objs.iter().any(|(_, g)| g.version <= 1);
    let raw_dxf_scan = if needs_v1_scan {
        raw_path.and_then(scan_dxf_geodata_file)
    } else {
        None
    };

    if report.geodata.is_empty() {
        if let Some(raw) = raw_dxf_scan {
            let ParsedGeoData { info, canonical_def, .. } = parse_geodata(&raw, "dxf_raw_scan");
            let coord_type_name = match raw.coordinate_type {
                1 => "local_grid",
                2 => "projected_grid",
                3 => "geographic",
                _ => "unknown",
            };
            let north_angle_deg = info.north_direction[0]
                .atan2(info.north_direction[1])
                .to_degrees()
                .rem_euclid(360.0);
            let datum_id = (!raw.datum_303.trim().is_empty())
                .then(|| raw.datum_303.trim().to_string());
            report.geodata.push(cad_enablers::GeoDataSummary {
                handle: if raw.handle_hex.is_empty() {
                    "0".to_string()
                } else {
                    raw.handle_hex
                },
                version: raw.version,
                coordinate_type: raw.coordinate_type,
                coordinate_type_name: coord_type_name.to_string(),
                design_point: info.design_point,
                reference_point: info.reference_point,
                north_direction: info.north_direction,
                north_angle_deg,
                horizontal_unit_scale: info.scale_factor,
                vertical_unit_scale: raw.vertical_scale_factor,
                coordinate_system_definition: canonical_def,
                epsg_code: info.epsg,
                crs_id: info.crs_name.clone(),
                crs_name: info.crs_name,
                datum_id,
                projection: None,
                crs_units: None,
            });
        }
        return !report.geodata.is_empty();
    }

    for (idx, item) in report.geodata.iter_mut().enumerate() {
        let Some((_, g)) = geo_objs.get(idx).copied() else {
            continue;
        };
        let raw = raw_fields_from_geodata_obj(g, raw_dxf_scan.as_ref());
        let ParsedGeoData { info, canonical_def, .. } = parse_geodata(&raw, "acadrust_geodata");
        let north_angle_deg = info.north_direction[0]
            .atan2(info.north_direction[1])
            .to_degrees()
            .rem_euclid(360.0);
        item.reference_point = info.reference_point;
        item.north_direction = info.north_direction;
        item.north_angle_deg = north_angle_deg;
        item.horizontal_unit_scale = info.scale_factor;
        if !canonical_def.trim().is_empty() {
            item.coordinate_system_definition = canonical_def;
        }
        if let Some(ep) = info.epsg {
            item.epsg_code = Some(ep);
        }
        if item
            .crs_name
            .as_deref()
            .map_or(true, |s| s.trim().is_empty())
        {
            if let Some(ref name) = info.crs_name {
                item.crs_name = Some(name.clone());
            }
        }
        if item.crs_id.as_deref().map_or(true, |s| s.trim().is_empty()) {
            let cid = if !g.coordinate_system_definition.trim().is_empty()
                && !g.coordinate_system_definition.contains('<')
                && !g.coordinate_system_definition.contains('[')
            {
                Some(g.coordinate_system_definition.trim().to_string())
            } else {
                info.crs_name.clone()
            };
            if let Some(cid) = cid {
                item.crs_id = Some(cid);
            }
        }
        if item
            .datum_id
            .as_deref()
            .map_or(true, |s| s.trim().is_empty())
            && !g.coordinate_system_datum.trim().is_empty()
        {
            item.datum_id = Some(g.coordinate_system_datum.trim().to_string());
        }
    }
    !report.geodata.is_empty()
}

/// Extract explicit `AcDbGeoData` projection metadata for ISO 32000-2 PDF `/Measure /Subtype /GEO`.
/// Returns `None` when the drawing has no explicit `AcDbGeoData` (never guesses from degree bbox).
pub(crate) fn resolve_explicit_pdf_geodata(
    doc: &CadDocument,
    raw_path: Option<&Path>,
    world_corners: [[f64; 2]; 4],
) -> Option<(Option<u32>, String, [[f64; 2]; 4])> {
    const WGS84_WKT: &str = "GEOGCS[\"WGS 84\",DATUM[\"WGS_1984\",SPHEROID[\"WGS 84\",6378137,298.257223563]],PRIMEM[\"Greenwich\",0],UNIT[\"degree\",0.0174532925199433]]";
    let ext = extract_geodata_with_georss(doc, raw_path)?;
    let tf = CadGeoMapper::from_inputs(&GeoMapperInputs {
        raw_cad_bbox: (0.0, 0.0, 1.0, 1.0),
        geodata: Some(&ext.info),
        wkt_definition: ext.wkt_definition.as_deref(),
        georss_fallback: ext.georss_pt,
        epsg_override: None,
        gcps: &[],
        insunits: doc.header.insertion_units,
    })
    .ok()??;
    let mut gpts = [[0.0_f64; 2]; 4];
    for (i, &[wx, wy]) in world_corners.iter().enumerate() {
        let (lon, lat) = tf.cad_to_wgs84(wx, wy);
        if !lon.is_finite() || !lat.is_finite() || !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
            return None;
        }
        gpts[i] = [lat, lon];
    }
    Some((ext.info.epsg, WGS84_WKT.to_owned(), gpts))
}

/// Extract `AcDbGeoData` metadata natively from `CadDocument` (`ObjectType::GeoData`),
/// falling back to a direct ASCII DXF group-code scan on `raw_path` when needed.
pub fn extract_geodata_rs(doc: &CadDocument, raw_path: Option<&Path>) -> Option<GeoDataInfo> {
    extract_geodata_with_georss(doc, raw_path).map(|g| g.info)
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

/// RFC 7946 WGS84 output (`crs_mode: "WGS84"`) must stay within `lon ∈ [-180, 180]` and
/// `lat ∈ [-90, 90]`; anything else is projected metres leaking through as "degrees" (#1773).
#[inline]
fn is_valid_lonlat(lon: f64, lat: f64) -> bool {
    const EPS: f64 = 1e-9;
    lon.is_finite() && lat.is_finite() && lon.abs() <= 180.0 + EPS && lat.abs() <= 90.0 + EPS
}

/// Union of two `(xmin, ymin, xmax, ymax)` boxes; an empty `(inf, inf, -inf, -inf)` side is a no-op.
#[inline]
fn bbox_union(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> (f64, f64, f64, f64) {
    (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3))
}

fn wgs84_proj() -> Option<&'static proj4rs::Proj> {
    static WGS84: std::sync::OnceLock<Option<proj4rs::Proj>> = std::sync::OnceLock::new();
    WGS84
        .get_or_init(|| {
            proj4rs::Proj::from_proj_string("+proj=longlat +datum=WGS84 +no_defs").ok()
        })
        .as_ref()
}

#[inline]
fn gk_fe_with_zone(zone: u32, sample_easting: Option<f64>) -> f64 {
    match sample_easting {
        Some(x) if x < 1_000_000.0 => 500_000.0,
        _ => f64::from(zone) * 1_000_000.0 + 500_000.0,
    }
}

#[inline]
fn gk_fe_no_zone(sample_easting: Option<f64>) -> f64 {
    match sample_easting {
        Some(x) if x >= 10_000_000.0 => (x / 1_000_000.0).floor() * 1_000_000.0 + 500_000.0,
        _ => 500_000.0,
    }
}

#[inline]
fn format_gk_proj4(ellps: &str, lon0: f64, fe: f64) -> String {
    format!(
        "+proj=tmerc +lat_0=0 +lon_0={lon0} +k=1 +x_0={fe} +y_0=0 +ellps={ellps} +units=m +no_defs"
    )
}

/// Generate a standard PROJ4 definition string for supported EPSG codes.
///
/// Uses `sample_easting` to tolerate drawings that declare a zone-prefixed Gauss-Kruger EPSG
/// while storing local eastings without the 2-digit zone prefix (or vice versa).
pub fn epsg_to_proj4(epsg: u32, sample_easting: Option<f64>) -> Option<String> {
    match epsg {
        // Geographic CRS (degrees)
        4326 => Some("+proj=longlat +datum=WGS84 +no_defs".to_string()),
        4490 | 4258 => Some("+proj=longlat +ellps=GRS80 +no_defs".to_string()),
        4269 => Some("+proj=longlat +datum=NAD83 +no_defs".to_string()),
        4610 => Some("+proj=longlat +ellps=IAU76 +no_defs".to_string()),
        4214 => Some("+proj=longlat +ellps=krass +no_defs".to_string()),
        // Web Mercator
        3857 | 900913 => Some("+proj=webmerc +datum=WGS84 +units=m +no_defs".to_string()),
        // CGCS2000 3-degree Gauss-Kruger: 4513..=4533 (zone 25..45) & 4534..=4554 (CM 75E..135E)
        4513..=4533 => {
            let zone = epsg - 4513 + 25;
            Some(format_gk_proj4("GRS80", f64::from(zone) * 3.0, gk_fe_with_zone(zone, sample_easting)))
        }
        4534..=4554 => {
            let lon0 = 75.0 + f64::from(epsg - 4534) * 3.0;
            Some(format_gk_proj4("GRS80", lon0, gk_fe_no_zone(sample_easting)))
        }
        // CGCS2000 6-degree Gauss-Kruger: 4491..=4501 (zone 13..23) & 4502..=4512 (CM 75E..135E)
        4491..=4501 => {
            let zone = epsg - 4491 + 13;
            Some(format_gk_proj4("GRS80", f64::from(zone) * 6.0 - 3.0, gk_fe_with_zone(zone, sample_easting)))
        }
        4502..=4512 => {
            let lon0 = 75.0 + f64::from(epsg - 4502) * 6.0;
            Some(format_gk_proj4("GRS80", lon0, gk_fe_no_zone(sample_easting)))
        }
        // Beijing 1954 3-degree GK: 2401..=2421 (zone 25..45) & 2422..=2442 (CM 75E..135E)
        2401..=2421 => {
            let zone = epsg - 2401 + 25;
            Some(format_gk_proj4("krass", f64::from(zone) * 3.0, gk_fe_with_zone(zone, sample_easting)))
        }
        2422..=2442 => {
            let lon0 = 75.0 + f64::from(epsg - 2422) * 3.0;
            Some(format_gk_proj4("krass", lon0, gk_fe_no_zone(sample_easting)))
        }
        // Beijing 1954 6-degree GK: 21413..=21423 (zone 13..23) & 21473..=21483 (CM 75E..135E)
        21413..=21423 => {
            let zone = epsg - 21413 + 13;
            Some(format_gk_proj4("krass", f64::from(zone) * 6.0 - 3.0, gk_fe_with_zone(zone, sample_easting)))
        }
        21473..=21483 => {
            let lon0 = 75.0 + f64::from(epsg - 21473) * 6.0;
            Some(format_gk_proj4("krass", lon0, gk_fe_no_zone(sample_easting)))
        }
        // Xi'an 1980 3-degree GK: 2349..=2369 (zone 25..45) & 2370..=2390 (CM 75E..135E)
        2349..=2369 => {
            let zone = epsg - 2349 + 25;
            Some(format_gk_proj4("IAU76", f64::from(zone) * 3.0, gk_fe_with_zone(zone, sample_easting)))
        }
        2370..=2390 => {
            let lon0 = 75.0 + f64::from(epsg - 2370) * 3.0;
            Some(format_gk_proj4("IAU76", lon0, gk_fe_no_zone(sample_easting)))
        }
        // Xi'an 1980 6-degree GK: 2327..=2337 (zone 13..23) & 2338..=2348 (CM 75E..135E)
        2327..=2337 => {
            let zone = epsg - 2327 + 13;
            Some(format_gk_proj4("IAU76", f64::from(zone) * 6.0 - 3.0, gk_fe_with_zone(zone, sample_easting)))
        }
        2338..=2348 => {
            let lon0 = 75.0 + f64::from(epsg - 2338) * 6.0;
            Some(format_gk_proj4("IAU76", lon0, gk_fe_no_zone(sample_easting)))
        }
        // WGS84 UTM North (32601..=32660) & South (32701..=32760)
        32601..=32660 => Some(format!(
            "+proj=utm +zone={} +datum=WGS84 +units=m +no_defs",
            epsg - 32600
        )),
        32701..=32760 => Some(format!(
            "+proj=utm +zone={} +south +datum=WGS84 +units=m +no_defs",
            epsg - 32700
        )),
        // ETRS89 UTM (25828..=25838) & NAD83 UTM (26901..=26923)
        25828..=25838 => Some(format!(
            "+proj=utm +zone={} +ellps=GRS80 +units=m +no_defs",
            epsg - 25800
        )),
        26901..=26923 => Some(format!(
            "+proj=utm +zone={} +datum=NAD83 +units=m +no_defs",
            epsg - 26900
        )),
        // UK OSGB36 / British National Grid (exact 7-parameter Helmert to WGS84)
        27700 => Some(
            "+proj=tmerc +lat_0=49 +lon_0=-2 +k=0.9996012717 +x_0=400000 +y_0=-100000 \
             +ellps=airy +towgs84=446.448,-125.157,542.06,0.15,0.247,0.842,-20.489 +units=m +no_defs"
                .to_string(),
        ),
        // Estonia L-EST97
        3301 => Some(
            "+proj=lcc +lat_1=59.33333333333334 +lat_2=58 +lat_0=57.51755393055556 +lon_0=24 \
             +x_0=500000 +y_0=6375000 +ellps=GRS80 +units=m +no_defs"
                .to_string(),
        ),
        // France RGF93 / Lambert-93
        2154 => Some(
            "+proj=lcc +lat_1=49 +lat_2=44 +lat_0=46.5 +lon_0=3 +x_0=700000 +y_0=6600000 \
             +ellps=GRS80 +towgs84=0,0,0,0,0,0,0 +units=m +no_defs"
                .to_string(),
        ),
        // ETRS89-extended / LAEA Europe
        3035 => Some(
            "+proj=laea +lat_0=52 +lon_0=10 +x_0=4321000 +y_0=3210000 \
             +ellps=GRS80 +towgs84=0,0,0,0,0,0,0 +units=m +no_defs"
                .to_string(),
        ),
        _ => None,
    }
}

/// Convert a WKT1/WKT2 CRS string into a PROJ4 definition string via `proj4wkt`.
pub fn wkt_to_proj4(raw_wkt: &str) -> Option<String> {
    let cleaned = raw_wkt.replace("^J", "\n");
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || trimmed.contains('<') || !trimmed.contains('[') {
        return None;
    }
    proj4wkt::wkt_to_projstring(trimmed).ok()
}

/// Cached `proj4rs::Proj` wrapper constructed once per CRS and shared across parallel tile workers.
#[derive(Clone, Debug)]
struct CrsProjector {
    proj: proj4rs::Proj,
    epsg: Option<u32>,
    is_latlong: bool,
}

impl CrsProjector {
    fn from_epsg(epsg: u32, sample_easting: Option<f64>) -> Option<Self> {
        let proj4 = epsg_to_proj4(epsg, sample_easting)?;
        let proj = proj4rs::Proj::from_proj_string(&proj4).ok()?;
        let is_latlong = proj.is_latlong();
        Some(Self {
            proj,
            epsg: Some(epsg),
            is_latlong,
        })
    }

    fn from_wkt(raw_wkt: &str, epsg: Option<u32>) -> Option<Self> {
        let proj4 = wkt_to_proj4(raw_wkt)?;
        let proj = proj4rs::Proj::from_proj_string(&proj4).ok()?;
        let is_latlong = proj.is_latlong();
        Some(Self {
            proj,
            epsg,
            is_latlong,
        })
    }

    #[inline]
    fn to_wgs84(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let wgs84 = wgs84_proj()?;
        let (in_x, in_y) = if self.is_latlong {
            (x.to_radians(), y.to_radians())
        } else if self.epsg == Some(3301) && x > 6_000_000.0 && y < 1_000_000.0 {
            // Handle Estonia L-EST97 swapped (N, E) axis order if encountered
            (y, x)
        } else {
            (x, y)
        };
        let mut pt = (in_x, in_y, 0.0);
        proj4rs::transform::transform(&self.proj, wgs84, &mut pt).ok()?;
        let lon = pt.0.to_degrees();
        let lat = pt.1.to_degrees();
        is_valid_lonlat(lon, lat).then_some((lon, lat))
    }

    #[inline]
    fn from_wgs84(&self, lon: f64, lat: f64) -> Option<(f64, f64)> {
        if !lon.is_finite() || !lat.is_finite() {
            return None;
        }
        let wgs84 = wgs84_proj()?;
        let mut pt = (lon.to_radians(), lat.to_radians(), 0.0);
        proj4rs::transform::transform(wgs84, &self.proj, &mut pt).ok()?;
        let (out_x, out_y) = if self.is_latlong {
            (pt.0.to_degrees(), pt.1.to_degrees())
        } else {
            (pt.0, pt.1)
        };
        if out_x.is_finite() && out_y.is_finite() {
            Some((out_x, out_y))
        } else {
            None
        }
    }
}

/// Project CRS `(x, y)` coordinates in `epsg` to WGS84 `(lon, lat)` degrees.
pub fn crs_to_wgs84(x: f64, y: f64, epsg: u32) -> Option<(f64, f64)> {
    CrsProjector::from_epsg(epsg, Some(x))?.to_wgs84(x, y)
}

/// Project WGS84 `(lon, lat)` degrees to CRS `(x, y)` coordinates in `epsg`.
pub fn wgs84_to_crs(lon: f64, lat: f64, epsg: u32) -> Option<(f64, f64)> {
    wgs84_to_crs_with_ref(lon, lat, epsg, None)
}

fn wgs84_to_crs_with_ref(
    lon: f64,
    lat: f64,
    epsg: u32,
    ref_easting: Option<f64>,
) -> Option<(f64, f64)> {
    CrsProjector::from_epsg(epsg, ref_easting)?.from_wgs84(lon, lat)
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

/// `--gcp` always fits into EPSG:3857, so an `--epsg` passed alongside it (valid or not) would be
/// silently ignored. `TileRenderRequest::validate` and `CadGeoMapper::from_inputs` both refuse the
/// combination with this text, so the CLI pre-check and the library fallback cannot drift apart.
pub(crate) fn gcp_epsg_conflict_message(epsg: u32) -> String {
    format!(
        "--gcp and --epsg are mutually exclusive (--gcp always fits into EPSG:3857); \
         drop --epsg {epsg} or the --gcp control points"
    )
}

/// Cancellation-free smaller eigenvalue of a symmetric positive-semidefinite 2x2 scatter matrix
/// `[[xx, xy], [xy, yy]]`, using the rationalized quadratic `det / lambda_max`.
fn minor_principal_energy(xx: f64, yy: f64, xy: f64) -> f64 {
    let trace = xx + yy;
    let diff = xx - yy;
    let max_eig = 0.5 * (trace + diff.hypot(2.0 * xy));
    if max_eig <= 0.0 {
        return 0.0;
    }
    ((xx * yy - xy * xy) / max_eig).max(0.0)
}

/// Solve 4-parameter Helmert similarity transform from CAD `(x, y)` to Web Mercator `(mx, my)`:
/// `mx = a * x - b * y + tx`, `my = b * x + a * y + ty`.
///
/// Uses the 2D Procrustes / Umeyama cross-covariance determinant (`-4 det(P^T Q) >= max(den * q_minor,
/// p_minor * spread_sq)`) for `gcps.len() >= 3` to detect observable orientation-reversing
/// reflections without a discontinuous collinearity cliff or 1-ULP rank-1 roundoff false positives,
/// and decomposes residuals along the Mercator principal axes (`ep_par` vs `q_major`, `ep_perp` vs
/// `q_minor`) so narrow corridors and rotated slightly-bent streets stay accepted while bowties
/// and swapped points fail closed as `InvalidGCP`.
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

    let (mut pxx, mut pyy, mut pxy, mut txx, mut tyy, mut txy) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    let (mut h00, mut h01, mut h10, mut h11) = (0.0, 0.0, 0.0, 0.0);
    for (g, &(mx, my)) in gcps.iter().zip(mercs.iter()) {
        let dpx = g.cad_x - pmx;
        let dpy = g.cad_y - pmy;
        let dqx = mx - qmx;
        let dqy = my - qmy;
        pxx += dpx * dpx;
        pyy += dpy * dpy;
        pxy += dpx * dpy;
        txx += dqx * dqx;
        tyy += dqy * dqy;
        txy += dqx * dqy;
        h00 += dpx * dqx;
        h01 += dpx * dqy;
        h10 += dpy * dqx;
        h11 += dpy * dqy;
    }
    let den = pxx + pyy;
    let spread_sq = txx + tyy;
    let num_a = h00 + h11;
    let num_b = h01 - h10;
    if den <= 1e-12 {
        return Err("DegenerateGCP: control points have identical CAD coordinates".to_string());
    }
    let a = num_a / den;
    let b = num_b / den;
    let explained_sq = (num_a * num_a + num_b * num_b) / den;
    let resid_sq = (spread_sq - explained_sq).max(0.0);
    let spread_rms_m = (spread_sq / n).sqrt() * cos_lat;
    let resid_rms_m = (resid_sq / n).sqrt() * cos_lat;
    let resid_pct = if spread_sq > 0.0 {
        (resid_sq / spread_sq).sqrt() * 100.0
    } else {
        0.0
    };
    if gcps.len() >= 3 && spread_sq > 0.0 {
        let p_minor = minor_principal_energy(pxx, pyy, pxy);
        let q_major = 0.5 * (spread_sq + (txx - tyy).hypot(2.0 * txy));
        let q_minor = minor_principal_energy(txx, tyy, txy);
        let has_q_minor = q_minor > 64.0 * f64::EPSILON * spread_sq;
        let det_h = h00 * h11 - h01 * h10;
        // Observable reflection: `E_+ - E_- = -4 det(P^T Q) / den >= q_minor`, gated on `has_q_minor`
        // and the symmetric CAD-side `p_minor * spread_sq` bound to avoid rank-1 ULP false positives.
        if has_q_minor && -4.0 * det_h >= (den * q_minor).max(p_minor * spread_sq) {
            return Err(format!(
                "InvalidGCP: control points are mirrored against the CAD axes (only a reflection fits them; \
                 rotation+scale leaves residual rms {resid_rms_m:.3} m over a control-point spread of \
                 {spread_rms_m:.3} m). Check for a flipped CAD axis or swapped corner coordinates"
            ));
        }
        let theta = 0.5 * (2.0 * txy).atan2(txx - tyy);
        let (ux, uy) = (theta.cos(), theta.sin());
        let (vx, vy) = (-uy, ux);
        let (mut ep_par, mut ep_perp, mut pred_perp_sq) = (0.0, 0.0, 0.0);
        for (g, &(mx, my)) in gcps.iter().zip(mercs.iter()) {
            let dpx = g.cad_x - pmx;
            let dpy = g.cad_y - pmy;
            let dqx = mx - qmx;
            let dqy = my - qmy;
            let px = a * dpx - b * dpy;
            let py = b * dpx + a * dpy;
            let rx = px - dqx;
            let ry = py - dqy;
            ep_par += (rx * ux + ry * uy).powi(2);
            ep_perp += (rx * vx + ry * vy).powi(2);
            pred_perp_sq += (px * vx + py * vy).powi(2);
        }
        let fails_total = resid_sq >= explained_sq;
        let fails_major = q_major > 0.0 && ep_par >= 0.5 * q_major;
        let fails_minor = has_q_minor && pred_perp_sq >= 0.5 * q_minor && ep_perp > q_minor;
        if fails_total || fails_major || fails_minor {
            let pct_str = if resid_pct < 1.0 {
                format!("{resid_pct:.2}%")
            } else {
                format!("{resid_pct:.0}%")
            };
            return Err(format!(
                "InvalidGCP: control points are inconsistent (residual rms {resid_rms_m:.3} m is {pct_str} of \
                 the control-point spread {spread_rms_m:.3} m). Check each --gcp for typos or mismatched pairs"
            ));
        }
    }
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
    /// CAD coords are directly in a `proj4rs`-backed CRS (e.g. --epsg override or inferred deg bbox)
    DirectCrs { projector: CrsProjector },
    /// CAD coords transform through `AcDbGeoData` `(design_point, reference_point, north_direction, scale_factor)`
    GeoDataCrs {
        projector: CrsProjector,
        design: [f64; 2],
        reference: [f64; 2],
        ux: f64,
        uy: f64,
        scale: f64,
        is_geo_deg: bool,
    },
    /// Fallback local tangent plane centered at `<georss:point>` when XML has custom CRS without EPSG/WKT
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
    epsg_source: &'static str,
    gcp_fit: Option<GcpFitInfo>,
    degraded_reasons: Vec<String>,
}

fn datum_transform_degraded_reason(epsg: u32) -> Option<String> {
    if matches!(epsg, 2327..=2390 | 4610) {
        Some(format!(
            "datum_transform_unavailable_xian80_epsg_{epsg}_used_without_helmert"
        ))
    } else if matches!(epsg, 2401..=2442 | 21413..=21423 | 21473..=21483 | 4214) {
        Some(format!(
            "datum_transform_unavailable_beijing54_epsg_{epsg}_used_without_helmert"
        ))
    } else {
        None
    }
}

struct GeoMapperInputs<'a> {
    geodata: Option<&'a GeoDataInfo>,
    georss_fallback: Option<(f64, f64)>,
    wkt_definition: Option<&'a str>,
    epsg_override: Option<u32>,
    raw_cad_bbox: (f64, f64, f64, f64),
    gcps: &'a [GcpPoint],
    insunits: i16,
}

impl CadGeoMapper {
    fn build_geodata_crs(
        gd: &GeoDataInfo,
        projector: CrsProjector,
        epsg: Option<u32>,
        epsg_source: &'static str,
        is_geo_deg: bool,
    ) -> Self {
        let len = gd.north_direction[0].hypot(gd.north_direction[1]).max(1e-9);
        let degraded_reasons: Vec<String> = epsg
            .and_then(datum_transform_degraded_reason)
            .into_iter()
            .collect();
        Self {
            mode: GeoMappingMode::GeoDataCrs {
                projector,
                design: [gd.design_point[0], gd.design_point[1]],
                reference: [gd.reference_point[0], gd.reference_point[1]],
                ux: gd.north_direction[0] / len,
                uy: gd.north_direction[1] / len,
                scale: gd.scale_factor,
                is_geo_deg,
            },
            epsg,
            epsg_source,
            gcp_fit: None,
            degraded_reasons,
        }
    }

    fn from_inputs(inp: &GeoMapperInputs<'_>) -> Result<Option<Self>, String> {
        if !inp.gcps.is_empty() {
            // GCP georeferencing always fits into EPSG:3857; an --epsg given alongside would be
            // silently ignored (even an unsupported one), so refuse the contradictory request.
            if let Some(ep) = inp.epsg_override {
                return Err(format!("InvalidArgs: {}", gcp_epsg_conflict_message(ep)));
            }
            let (mode, fit) = fit_gcp_mercator(inp.gcps)?;
            return Ok(Some(Self {
                mode,
                epsg: Some(3857),
                epsg_source: "gcp",
                gcp_fit: Some(fit),
                degraded_reasons: Vec::new(),
            }));
        }
        if let Some(ep) = inp.epsg_override {
            if let Some(gd) = inp.geodata {
                if gd.reference_point[0] != 0.0 || gd.reference_point[1] != 0.0 {
                    let projector = CrsProjector::from_epsg(ep, Some(gd.reference_point[0]))
                        .ok_or_else(|| {
                            format!(
                                "UnsupportedEPSG: EPSG:{ep} is not supported in pure-Rust projection table"
                            )
                        })?;
                    let is_geo_deg = projector.is_latlong;
                    // The override replaces the CRS of `reference_point` but not its value, so the
                    // point must already be in the override's family: a geographic --epsg cannot
                    // reinterpret projected metres as degrees (or vice versa) (#1773).
                    let [rx, ry, _] = gd.reference_point;
                    // The reference value alone cannot tell a small projected local grid value
                    // such as (100, 50) from degrees, so also trust the CRS the drawing declares.
                    let declared_latlong = gd
                        .epsg
                        .and_then(|e| CrsProjector::from_epsg(e, Some(rx)))
                        .map(|p| p.is_latlong);
                    if is_geo_deg && (!is_valid_lonlat(rx, ry) || declared_latlong == Some(false)) {
                        return Err(format!(
                            "InvalidArgs: --epsg {ep} is geographic (degrees) but the drawing's \
                             AcDbGeoData reference point ({rx}, {ry}) is in projected units{}; \
                             omit --epsg or pass the projected EPSG it was georeferenced in",
                            gd.epsg.map(|e| format!(" (EPSG:{e})")).unwrap_or_default()
                        ));
                    }
                    if !is_geo_deg && (gd.is_geographic_deg || declared_latlong == Some(true)) {
                        return Err(format!(
                            "InvalidArgs: --epsg {ep} is projected but the drawing's AcDbGeoData \
                             reference point ({rx}, {ry}) is in geographic degrees; omit --epsg or \
                             pass a geographic EPSG"
                        ));
                    }
                    return Ok(Some(Self::build_geodata_crs(
                        gd,
                        projector,
                        Some(ep),
                        "override",
                        is_geo_deg,
                    )));
                }
            }
            // Gauss-Kruger false eastings (zone-prefixed or plain, and which prefix) are inferred
            // from a sample easting. Sampling only one end of the extent is wrong in one direction
            // or the other: the minimum lets a stray origin line strip the zone prefix from a
            // prefixed site, the maximum lets a far stray line impose a prefix (or another zone's
            // prefix) on the site. Both ends must imply the same CRS, else fail closed (#1773).
            let xmin = inp.raw_cad_bbox.0.min(inp.raw_cad_bbox.2);
            let xmax = inp.raw_cad_bbox.0.max(inp.raw_cad_bbox.2);
            let projector = CrsProjector::from_epsg(ep, Some(xmin)).ok_or_else(|| {
                format!("UnsupportedEPSG: EPSG:{ep} is not supported in pure-Rust projection table")
            })?;
            if epsg_to_proj4(ep, Some(xmin)) != epsg_to_proj4(ep, Some(xmax)) {
                return Err(format!(
                    "InvalidArgs: drawing eastings {xmin} to {xmax} mix Gauss-Kruger easting \
                     conventions for EPSG:{ep} (zone-prefixed vs plain, or different zone prefixes), \
                     so no single false easting fits the drawing; remove stray geometry far from the \
                     site or pass the EPSG that matches the site's eastings"
                ));
            }
            let degraded_reasons: Vec<String> =
                datum_transform_degraded_reason(ep).into_iter().collect();
            return Ok(Some(Self {
                mode: GeoMappingMode::DirectCrs { projector },
                epsg: Some(ep),
                epsg_source: "override",
                gcp_fit: None,
                degraded_reasons,
            }));
        }

        if let Some(gd) = inp.geodata {
            // Prefer canonical EPSG table when known; fall back to direct WKT1/WKT2 parsing via proj4wkt.
            if let Some(ep) = gd.epsg {
                if let Some(projector) = CrsProjector::from_epsg(ep, Some(gd.reference_point[0])) {
                    return Ok(Some(Self::build_geodata_crs(
                        gd,
                        projector,
                        Some(ep),
                        "geodata",
                        gd.is_geographic_deg,
                    )));
                }
            }
            if let Some(wkt) = inp.wkt_definition {
                if let Some(projector) = CrsProjector::from_wkt(wkt, gd.epsg) {
                    let is_geo_deg = projector.is_latlong || gd.is_geographic_deg;
                    return Ok(Some(Self::build_geodata_crs(
                        gd,
                        projector,
                        gd.epsg,
                        "geodata_wkt",
                        is_geo_deg,
                    )));
                }
            }
            if let Some((lon0, lat0)) = inp.georss_fallback {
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
                    epsg_source: "geodata_georss",
                    gcp_fit: None,
                    degraded_reasons: Vec::new(),
                }));
            }
        }

        // Physical lengths, including survey units, cannot be geographic degrees.
        let has_explicit_length_units =
            cad_plugin_api::rule_pack::insertion_unit(inp.insunits).is_some();
        if !has_explicit_length_units && detect_geographic_deg_bbox(inp.raw_cad_bbox) {
            if let Some(projector) = CrsProjector::from_epsg(4490, None) {
                return Ok(Some(Self {
                    mode: GeoMappingMode::DirectCrs { projector },
                    epsg: Some(4490),
                    epsg_source: "heuristic_deg_bbox",
                    gcp_fit: None,
                    degraded_reasons: vec!["epsg_inferred_from_deg_bbox_heuristic".to_string()],
                }));
            }
        }

        Ok(None)
    }

    /// CAD `(x, y)` to WGS84 `(lon, lat)`, or `(NaN, NaN)` when the point cannot be projected
    /// or lands outside the WGS84 domain. Never falls back to the raw CAD/CRS value, which would
    /// publish metres as degrees (#1773); callers drop non-finite points.
    #[inline]
    fn cad_to_wgs84(&self, wx: f64, wy: f64) -> (f64, f64) {
        self.try_cad_to_wgs84(wx, wy)
            .filter(|&(lon, lat)| is_valid_lonlat(lon, lat))
            .unwrap_or((f64::NAN, f64::NAN))
    }

    /// [`Self::cad_to_wgs84`] for published extents: a finite position just past the WGS84
    /// domain (the padded bbox of a world-wide, polar or antimeridian drawing in a degree CRS or
    /// a degree ENU frame) is clamped onto `[-180, 180] x [-90, 90]` instead of dropped.
    /// Unprojectable points still come back as NaN, never as raw metres (#1773).
    fn cad_to_wgs84_clamped(&self, wx: f64, wy: f64) -> (f64, f64) {
        let raw = match &self.mode {
            // proj4rs returns latlong input unchanged (no `adjlon`), and `to_wgs84` rejects it
            // outside the domain, so clamp the degree input itself.
            GeoMappingMode::DirectCrs { projector } if projector.is_latlong => {
                projector.to_wgs84(wx.clamp(-180.0, 180.0), wy.clamp(-90.0, 90.0))
            }
            _ => self.try_cad_to_wgs84(wx, wy),
        };
        match raw {
            Some((lon, lat)) if lon.is_finite() && lat.is_finite() => {
                (lon.clamp(-180.0, 180.0), lat.clamp(-90.0, 90.0))
            }
            _ => (f64::NAN, f64::NAN),
        }
    }

    /// Published WGS84 bounds of the padded extent `padded`, clamped to the WGS84 domain and
    /// always covering the validated unpadded extent `unpadded`, even where padding samples
    /// cannot be projected.
    fn publish_bbox_wgs84(
        &self,
        padded: (f64, f64, f64, f64),
        unpadded: (f64, f64, f64, f64),
    ) -> (f64, f64, f64, f64) {
        let project = |x: f64, y: f64| self.cad_to_wgs84_clamped(x, y);
        bbox_union(Self::project_bbox(padded, project), Self::project_bbox(unpadded, project))
    }

    /// Web Mercator counterpart of [`Self::publish_bbox_wgs84`].
    fn publish_bbox_mercator(
        &self,
        padded: (f64, f64, f64, f64),
        unpadded: (f64, f64, f64, f64),
    ) -> (f64, f64, f64, f64) {
        if let GeoMappingMode::GcpMercator { .. } = self.mode {
            return bbox_union(
                self.bbox_cad_to_mercator(padded),
                self.bbox_cad_to_mercator(unpadded),
            );
        }
        let project = |x: f64, y: f64| {
            let (lon, lat) = self.cad_to_wgs84_clamped(x, y);
            lonlat_to_mercator(lon, lat)
        };
        bbox_union(Self::project_bbox(padded, project), Self::project_bbox(unpadded, project))
    }

    /// CAD pixel scale and rotation of a Mercator tile, linearised at the tile centre. At low
    /// zooms the centre can fall outside the CRS's domain, where `mercator_to_cad` is NaN and
    /// `f64::max` would silently make the scale 1e-9 and the rotation NaN (line widths, LOD,
    /// text angles). The centre is therefore clamped into the drawing's extent first: `extent`
    /// is the validated CAD extent and `extent_merc` its published Mercator bounds.
    fn tile_linearisation(
        &self,
        tile: (f64, f64, f64, f64),
        m_scale: f64,
        extent: (f64, f64, f64, f64),
        extent_merc: (f64, f64, f64, f64),
    ) -> (f64, f64) {
        let clamp = |v: f64, a: f64, b: f64| {
            if a.is_finite() && b.is_finite() { v.clamp(a.min(b), a.max(b)) } else { v }
        };
        let cmx = clamp(0.5 * (tile.0 + tile.2), extent_merc.0, extent_merc.2);
        let cmy = clamp(0.5 * (tile.1 + tile.3), extent_merc.1, extent_merc.3);
        let (x0, y0) = self.mercator_to_cad(cmx, cmy);
        let (cx, cy) = if x0.is_finite() && y0.is_finite() {
            (clamp(x0, extent.0, extent.2), clamp(y0, extent.1, extent.3))
        } else {
            (0.5 * (extent.0 + extent.2), 0.5 * (extent.1 + extent.3))
        };
        let m_span = (tile.2 - tile.0).abs().max(1e-6);
        let eps = (m_span / 100.0).min(10.0).max(1e-6);
        // Step inward at the extent's east edge so the probe stays projectable.
        let step = if cx + eps <= extent.0.max(extent.2) { eps } else { -eps };
        let (mxc, myc) = self.cad_to_mercator(cx, cy);
        let (mxx, myx) = self.cad_to_mercator(cx + step, cy);
        let dmx = (mxx - mxc) / step;
        let dmy = (myx - myc) / step;
        let gain = dmx.hypot(dmy);
        if gain.is_finite() && gain > 0.0 {
            return ((gain * m_scale).max(1e-9), dmy.atan2(dmx));
        }
        // Last resort: the extent's mean Mercator-per-CAD scale, unrotated.
        let cad_w = (extent.2 - extent.0).abs();
        let merc_w = (extent_merc.2 - extent_merc.0).abs();
        let gain = if cad_w > 0.0 && merc_w.is_finite() && merc_w > 0.0 {
            merc_w / cad_w
        } else {
            1.0
        };
        ((gain * m_scale).max(1e-9), 0.0)
    }

    #[inline]
    fn try_cad_to_wgs84(&self, wx: f64, wy: f64) -> Option<(f64, f64)> {
        match &self.mode {
            GeoMappingMode::DirectCrs { projector } => projector.to_wgs84(wx, wy),
            GeoMappingMode::GeoDataCrs {
                projector,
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
                if *is_geo_deg {
                    let lat0 = reference[1];
                    let lon0 = reference[0];
                    let lat = lat0 + d_north / 111_319.49;
                    let lon =
                        lon0 + d_east / (111_319.49 * lat0.to_radians().cos().abs().max(0.01));
                    Some((lon, lat))
                } else {
                    let cx = reference[0] + d_east;
                    let cy = reference[1] + d_north;
                    projector.to_wgs84(cx, cy)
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
                Some((lon, lat))
            }
            GeoMappingMode::GcpMercator { a, b, tx, ty } => {
                let mx = a * wx - b * wy + tx;
                let my = b * wx + a * wy + ty;
                Some(mercator_to_lonlat(mx, my))
            }
        }
    }

    /// Fail closed when any sample of the published CAD extent (corners, edge midpoints, centre)
    /// cannot be projected to valid WGS84, instead of writing `crs_mode: "WGS84"` bounds and
    /// features built from raw metres with `degraded: false` (#1773). Returns the error message.
    fn extent_projection_error(&self, b: (f64, f64, f64, f64)) -> Option<String> {
        let xm = 0.5 * (b.0 + b.2);
        let ym = 0.5 * (b.1 + b.3);
        let samples = [
            (b.0, b.1),
            (b.2, b.1),
            (b.2, b.3),
            (b.0, b.3),
            (xm, b.1),
            (xm, b.3),
            (b.0, ym),
            (b.2, ym),
            (xm, ym),
        ];
        for (x, y) in samples {
            let (lon, lat) = self.cad_to_wgs84(x, y);
            if !lon.is_finite() || !lat.is_finite() {
                let crs = self
                    .epsg
                    .map(|e| format!("EPSG:{e} ({})", self.epsg_source))
                    .unwrap_or_else(|| self.epsg_source.to_string());
                return Some(format!(
                    "InvalidArgs: drawing extent point ({x}, {y}) cannot be projected from {crs} to \
                     WGS84 longitude/latitude; the CRS does not match the drawing coordinates \
                     (check --epsg / AcDbGeoData, or remove stray geometry far from the site)"
                ));
            }
        }
        None
    }

    #[inline]
    fn mercator_to_cad(&self, mx: f64, my: f64) -> (f64, f64) {
        match &self.mode {
            GeoMappingMode::GcpMercator { a, b, tx, ty } => {
                let det = (a * a + b * b).max(1e-18);
                let dx = mx - tx;
                let dy = my - ty;
                ((a * dx + b * dy) / det, (-b * dx + a * dy) / det)
            }
            GeoMappingMode::DirectCrs { projector } => {
                let (clon, clat) = mercator_to_lonlat(mx, my);
                projector.from_wgs84(clon, clat).unwrap_or((f64::NAN, f64::NAN))
            }
            GeoMappingMode::GeoDataCrs {
                projector,
                design,
                reference,
                ux,
                uy,
                scale,
                is_geo_deg,
            } => {
                let (clon, clat) = mercator_to_lonlat(mx, my);
                let (de, dn) = if *is_geo_deg {
                    (
                        (clon - reference[0])
                            * 111_319.49
                            * reference[1].to_radians().cos().abs().max(0.01),
                        (clat - reference[1]) * 111_319.49,
                    )
                } else {
                    let Some((cx, cy)) = projector.from_wgs84(clon, clat) else {
                        return (f64::NAN, f64::NAN);
                    };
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
                let (clon, clat) = mercator_to_lonlat(mx, my);
                let dn = (clat - lat0) * 111_319.49;
                let de = (clon - lon0) * 111_319.49 * lat0.to_radians().cos().abs().max(0.01);
                (
                    design[0] + (de * uy + dn * ux) / scale,
                    design[1] + (-de * ux + dn * uy) / scale,
                )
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
        Self::project_bbox(b, |x, y| self.cad_to_mercator(x, y))
    }

    fn bbox_cad_to_wgs84(&self, b: (f64, f64, f64, f64)) -> (f64, f64, f64, f64) {
        Self::project_bbox(b, |x, y| self.cad_to_wgs84(x, y))
    }

    fn project_bbox(
        b: (f64, f64, f64, f64),
        project: impl Fn(f64, f64) -> (f64, f64),
    ) -> (f64, f64, f64, f64) {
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
            let (mx, my) = project(px, py);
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

impl<'a> PixelProjector for TileProj<'a> {
    #[inline]
    fn dims(&self) -> (u32, u32) {
        match *self {
            TileProj::LocalDeepZoom { width, height, .. }
            | TileProj::GeoMercator { width, height, .. } => (width, height),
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
    fn screen_text_rot_rad(&self, world_rot_rad: f64) -> f64 {
        let offset = match *self {
            TileProj::LocalDeepZoom { do_rot, cos_a, sin_a, .. } => {
                if do_rot {
                    sin_a.atan2(cos_a)
                } else {
                    0.0
                }
            }
            TileProj::GeoMercator { geo_rot_rad, .. } => geo_rot_rad,
        };
        -(world_rot_rad + offset)
    }
}


fn encode_tile_bytes(pixmap: &Pixmap, format: &str) -> Result<Vec<u8>, String> {
    if format == "png" {
        crate::render::encode_rgba_png(pixmap).map_err(|e| format!("tile {e}"))
    } else {
        crate::render::encode_rgba_jpeg(pixmap.data(), pixmap.width(), pixmap.height(), 84)
            .map_err(|e| format!("tile {e}"))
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
    pub index_html_path: Option<String>,
    pub mode: String,
    pub layout: String,
    pub theme: String,
    pub format: String,
    pub tile_size: u32,
    pub min_zoom: u32,
    pub max_zoom: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_max_zoom: Option<u32>,
    pub tile_count: usize,
    pub skipped_empty_tiles: usize,
    pub capped_by_max_tiles: bool,
    #[serde(default)]
    pub truncated: bool,
    pub bounds: [f64; 4],
    pub cad_bbox: [f64; 4],
    /// Padded/square CAD coordinate grid mapped onto the tile pyramid (for HUD inverse projection),
    /// kept separate so `cad_bbox` conserves the exact unpadded drawing `smart_bbox`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tile_grid_bbox: Option<[f64; 4]>,
    pub wgs84_bbox: Option<[f64; 4]>,
    pub mercator_bbox: Option<[f64; 4]>,
    pub epsg: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epsg_source: Option<String>,
    pub geodata: Option<GeoDataInfo>,
    #[serde(flatten)]
    pub degradation: cad_kernel::DegradationMeta,
    pub indexed_entities: usize,
    pub indexed_labels: usize,
    pub elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gcp_fit: Option<GcpFitInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub geojson_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feature_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dropped_features: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated_segment_features: Option<usize>,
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

const LEAFLET_1_9_4_CSS_SRI: &str = "sha256-p4NxAoJBhIIN+hmNHrzRCf9tD/miZyoHS5obTRR9BMY=";
const LEAFLET_1_9_4_JS_SRI: &str = "sha256-20nQCchB9co0qIjJZRGuk2/Z9VM+kNiyxNV1lvTlZBo=";

/// Produce a portable copy of `TilePyramidOutcome` for writing into published files
/// (`tilemap.json`, `index.html` `TILE_META`) without leaking caller host absolute paths.
fn portable_tile_outcome(outcome: &TilePyramidOutcome) -> TilePyramidOutcome {
    let mut copy = outcome.clone();
    copy.out_dir = ".".to_string();
    copy.tilemap_path = "tilemap.json".to_string();
    if copy.index_html_path.is_some() {
        copy.index_html_path = Some("index.html".to_string());
    }
    if copy.geojson_path.is_some() {
        copy.geojson_path = Some("features.geojson".to_string());
    }
    copy
}

fn build_leaflet_html(outcome: &TilePyramidOutcome) -> String {
    let portable = portable_tile_outcome(outcome);
    let meta_json_raw = serde_json::to_string(&portable).unwrap_or_else(|_| "{}".to_string());
    let meta_json = escape_script_json(&meta_json_raw);
    let title = escape_html_text(&format!("CAD Tile Pyramid ({}) — maiyulao-cad", outcome.mode));
    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1.0">
<title>{title}</title>
<link id="leaflet-css" rel="stylesheet" href="https://unpkg.com/leaflet@1.9.4/dist/leaflet.css" integrity="{css_sri}" crossorigin="">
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

      // EPSG:3857 XYZ addresses use 256 CSS pixels per tile, regardless of PNG/JPEG resolution.
      const cadLayer = L.tileLayer('./{{z}}/{{x}}/{{y}}.' + ext, {{
        tileSize: 256, minZoom: TILE_META.min_zoom, maxZoom: 22, maxNativeZoom: TILE_META.max_zoom,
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
        : (TILE_META.epsg ? ('EPSG:' + TILE_META.epsg) : (TILE_META.epsg_source === 'geodata_wkt' ? 'Custom WKT CRS' : 'GeoRSS ENU'));
      const updateHUD = (ll) => {{
        zoomBadge.textContent = 'Z ' + map.getZoom();
        const coord = ll ? ('Lon ' + ll.lng.toFixed(6) + ', Lat ' + ll.lat.toFixed(6)) : 'Hover map';
        hudInfo.textContent = coord + ' | ' + epsgLabel + ' | Tiles: ' + TILE_META.tile_count;
      }};
      map.on('mousemove', e => updateHUD(e.latlng));
      map.on('zoomend', () => updateHUD(null));
      updateHUD(null);
    }} else {{
      const b = TILE_META.tile_grid_bbox || TILE_META.bounds;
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
  s.integrity = '{js_sri}';
  s.crossOrigin = '';
  s.onload = initLeaflet;
  s.onerror = initOfflineFallback;
  document.body.appendChild(s);
}})();
</script>
</body>
</html>
"#,
        min_z = outcome.min_zoom,
        css_sri = LEAFLET_1_9_4_CSS_SRI,
        js_sri = LEAFLET_1_9_4_JS_SRI,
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
    let clip = ClipView::new(&ir.clips);
    for prim in &ir.primitives {
        if let RichPrimitive::PositionedText(pt_data) = prim {
            let crate::rich_ir::PositionedTextData {
                text,
                anchor_world,
                is_label,
                label_group,
                group_full_text,
                group_anchor_world,
                clip_id,
                ..
            } = pt_data.as_ref();
            if !*is_label {
                continue;
            }
            // Index only labels the tiles show, judged at the anchor the index records: a search
            // hit jumps to that point, so a label whose anchor is clipped away would land on hidden
            // drawing. This is deliberately stricter than the SVG text layer (`svg_labels.rs`),
            // which keeps a label while any part of its estimated text box shows (#1251).
            let a = group_anchor_world.unwrap_or(*anchor_world);
            if !clip.shows_point(*clip_id, a) {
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

struct GeoJsonExportStats {
    feature_count: usize,
    dropped_features: usize,
    truncated_segment_features: usize,
}

/// Segments of one `StrokeSegments` primitive kept in its GeoJSON feature.
const MAX_GEOJSON_SEGMENTS: usize = 2048;

// Zero-DOM streaming GeoJSON writer: serializes typed structs directly into a
// BufWriter<NamedTempFile> + atomic persist, eliminating 350 MB – 1.2 GB of
// intermediate `Vec<serde_json::Value>` DOM nodes on large drawings.
#[derive(Serialize)]
#[serde(tag = "type")]
enum GeoGeom<'a> {
    Polygon { coordinates: &'a [Vec<[f64; 2]>] },
    MultiPolygon { coordinates: &'a [Vec<Vec<[f64; 2]>>] },
    LineString { coordinates: &'a [[f64; 2]] },
    MultiLineString { coordinates: GeoLines<'a> },
    Point { coordinates: [f64; 2] },
}
#[derive(Serialize)]
#[serde(untagged)]
enum GeoLines<'a> {
    /// Two-point segments of one `StrokeSegments` primitive.
    Segments(&'a [[[f64; 2]; 2]]),
    /// Visible pieces of one clipped polyline.
    Paths(&'a [Vec<[f64; 2]>]),
}
#[derive(Serialize)]
struct GeoProps<'a> {
    layer: &'a str,
    etype: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    closed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    radius: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<&'a str>,
}
#[derive(Serialize)]
struct GeoFeature<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    geometry: GeoGeom<'a>,
    properties: GeoProps<'a>,
}

fn area_geom(areas: &[Vec<Vec<[f64; 2]>>]) -> Option<GeoGeom<'_>> {
    match areas {
        [] => None,
        [area] => Some(GeoGeom::Polygon { coordinates: area }),
        _ => Some(GeoGeom::MultiPolygon { coordinates: areas }),
    }
}

/// The 33-vertex closed ring a circle is exported as; `None` for a degenerate radius.
fn circle_ring(center: [f64; 2], radius: f64) -> Option<Vec<[f64; 2]>> {
    if !radius.is_finite() || radius <= 1e-9 {
        return None;
    }
    Some(
        (0..=32)
            .map(|i| {
                let ang = std::f64::consts::TAU * (i as f64) / 32.0;
                [center[0] + radius * ang.cos(), center[1] + radius * ang.sin()]
            })
            .collect(),
    )
}

fn paths_geom(paths: &[Vec<[f64; 2]>]) -> Option<GeoGeom<'_>> {
    match paths {
        [] => None,
        [path] => Some(GeoGeom::LineString { coordinates: path }),
        _ => Some(GeoGeom::MultiLineString { coordinates: GeoLines::Paths(paths) }),
    }
}

/// The feature left of a primitive its clip chain cuts (issue #1251), in output coordinates;
/// `None` when nothing of it is visible. A cut closed polyline or circle keeps the `etype`,
/// `closed` and `radius` of its source entity, while its geometry is the stroke pieces the tiles
/// draw, as `LineString`/`MultiLineString`.
fn clipped_feature<'a>(
    prim: &RichPrimitive,
    shape: &'a Shape,
    layer: &'a str,
    r4: impl Fn(f64) -> f64,
) -> Option<GeoFeature<'a>> {
    let (geometry, etype, closed, radius) = match (prim, shape) {
        (RichPrimitive::StrokePolyline { pts, closed, .. }, Shape::Paths(p)) => {
            let closed = *closed && pts.len() >= 3;
            let etype = if closed { "LWPOLYLINE" } else { "POLYLINE" };
            (paths_geom(p)?, etype, Some(closed), None)
        }
        (RichPrimitive::Circle { radius, .. }, Shape::Paths(p)) => {
            (paths_geom(p)?, "CIRCLE", None, Some(r4(*radius)))
        }
        (RichPrimitive::FilledContours { .. }, Shape::Areas(a)) => (area_geom(a)?, "HATCH", None, None),
        (RichPrimitive::StrokeSegments(_), Shape::Segments(s)) if !s.is_empty() => {
            let geometry = GeoGeom::MultiLineString { coordinates: GeoLines::Segments(s) };
            (geometry, "SEGMENTS", None, None)
        }
        _ => return None,
    };
    let properties = GeoProps { layer, etype, closed, radius, text: None };
    Some(GeoFeature { kind: "Feature", geometry, properties })
}

/// Contours of one filled shape as GeoJSON polygons, each `[outer, holes…]`.
///
/// A contour inside an odd number of larger ones is a hole of the smallest of them. Every other
/// contour is an area of its own: separate regions, islands in holes, segments of a wide polyline.
fn filled_polygons(
    contours: &[Vec<[f64; 2]>],
    to_xy: impl Fn(f64, f64) -> Option<[f64; 2]>,
) -> Vec<Vec<Vec<[f64; 2]>>> {
    let (world, rings): (Vec<Vec<_>>, Vec<Vec<_>>) = contours.iter()
        .filter_map(|contour| {
            let (world, mut ring): (Vec<_>, Vec<_>) = contour
                .iter()
                .filter_map(|&p| to_xy(p[0], p[1]).map(|out| (p, out)))
                .unzip();
            if ring.len() < 3 {
                return None;
            }
            if ring.first() != ring.last() {
                ring.push(ring[0]);
            }
            Some((world, ring))
        })
        .unzip();
    let nesting = cad_kernel::entity_geom::hatch::loop_nesting(&world);
    let mut polygons: Vec<Vec<Vec<[f64; 2]>>> = Vec::new();
    let mut slot = vec![None; rings.len()];
    let mut holes = Vec::new();
    for (i, ring) in rings.into_iter().enumerate() {
        let Some(info) = nesting[i] else { continue };
        match info.parent.filter(|&outer| !info.is_external()
            && nesting[outer].is_some_and(|m| m.is_external()))
        {
            Some(outer) => holes.push((outer, ring)),
            None => {
                slot[i] = Some(polygons.len());
                polygons.push(vec![ring]);
            }
        }
    }
    for (outer, ring) in holes {
        if let Some(at) = slot[outer] {
            polygons[at].push(ring);
        }
    }
    polygons
}

fn export_ir_to_geojson(
    ir: &RichSceneIR,
    mapper: Option<&CadGeoMapper>,
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
    out_path: &Path,
) -> Result<GeoJsonExportStats, String> {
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

    // RichSceneIR leaves clipping to its consumers; cut each primitive as the raster tiles do.
    let clip = ClipView::new(&ir.clips);

    use std::io::{BufWriter, Write as IoWrite};
    let parent_dir = out_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent_dir)
        .map_err(|e| format!("mkdir {} failed: {e}", parent_dir.display()))?;
    let tmp = tempfile::NamedTempFile::new_in(parent_dir)
        .map_err(|e| format!("create temp features.geojson failed: {e}"))?;
    let mut bw = BufWriter::with_capacity(64 * 1024, tmp.as_file());
    let crs_mode = if mapper.is_some() { "WGS84" } else { "CAD_LOCAL" };
    bw.write_all(format!("{{\"type\":\"FeatureCollection\",\"crs_mode\":\"{crs_mode}\",\"features\":[").as_bytes())
        .map_err(|e| format!("write {} failed: {e}", out_path.display()))?;

    let mut count = 0usize;
    let mut dropped_features = 0usize;
    let mut truncated_segment_features = 0usize;
    let mut seen_label_groups: HashSet<u32> = HashSet::new();
    let mut write_feat = |count: &mut usize, feat: &GeoFeature<'_>| -> Result<(), String> {
        if *count > 0 {
            bw.write_all(b",")
                .map_err(|e| format!("write {} failed: {e}", out_path.display()))?;
        }
        serde_json::to_writer(&mut bw, feat)
            .map_err(|e| format!("serialize features.geojson failed: {e}"))?;
        *count += 1;
        Ok(())
    };

    for (prim_idx, prim) in ir.primitives.iter().enumerate() {
        if count >= MAX_GEOJSON_FEATURES {
            dropped_features = ir.primitives[prim_idx..]
                .iter()
                .filter(|p| {
                    matches!(
                        p,
                        RichPrimitive::StrokePolyline { .. }
                            | RichPrimitive::Circle { .. }
                            | RichPrimitive::StrokeSegments(_)
                            | RichPrimitive::FilledContours { .. }
                            | RichPrimitive::PointMarker { .. }
                    ) || matches!(p, RichPrimitive::PositionedText(pt) if pt.is_label)
                })
                .count();
            break;
        }
        let truncated =
            matches!(prim, RichPrimitive::StrokeSegments(d) if d.segments.len() > MAX_GEOJSON_SEGMENTS);
        if let Visible::Pieces(shape) = clip.primitive(prim) {
            let shape = shape.map(&to_xy);
            if let Some(feat) = clipped_feature(prim, &shape, layer_of(prim.style_id()), r4) {
                write_feat(&mut count, &feat)?;
                // A feature clipped away entirely was not exported, so it was not truncated.
                truncated_segment_features += usize::from(truncated);
            }
            continue;
        }
        if truncated {
            truncated_segment_features += 1;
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
                    let rings = [coords];
                    write_feat(&mut count, &GeoFeature {
                        kind: "Feature",
                        geometry: GeoGeom::Polygon { coordinates: &rings },
                        properties: GeoProps {
                            layer,
                            etype: "LWPOLYLINE",
                            closed: Some(true),
                            radius: None,
                            text: None,
                        },
                    })?;
                } else {
                    write_feat(&mut count, &GeoFeature {
                        kind: "Feature",
                        geometry: GeoGeom::LineString {
                            coordinates: &coords,
                        },
                        properties: GeoProps {
                            layer,
                            etype: "POLYLINE",
                            closed: Some(false),
                            radius: None,
                            text: None,
                        },
                    })?;
                }
            }
            RichPrimitive::Circle {
                center,
                radius,
                style,
                ..
            } => {
                let layer = layer_of(*style);
                let Some(world) = circle_ring(*center, *radius) else {
                    continue;
                };
                let mut ring: Vec<[f64; 2]> = world.iter().filter_map(|p| to_xy(p[0], p[1])).collect();
                if ring.len() >= 4 {
                    if let Some(&first) = ring.first() {
                        if ring.last() != Some(&first) {
                            ring.push(first);
                        }
                    }
                    let rings = [ring];
                    write_feat(&mut count, &GeoFeature {
                        kind: "Feature",
                        geometry: GeoGeom::Polygon { coordinates: &rings },
                        properties: GeoProps {
                            layer,
                            etype: "CIRCLE",
                            closed: None,
                            radius: Some(r4(*radius)),
                            text: None,
                        },
                    })?;
                }
            }
            RichPrimitive::StrokeSegments(seg_data) => {
                let crate::rich_ir::StrokeSegmentsData {
                    segments, style, ..
                } = seg_data.as_ref();
                let layer = layer_of(*style);
                let mut lines: Vec<[[f64; 2]; 2]> = Vec::with_capacity(segments.len().min(512));
                for &(p0, p1) in segments.iter().take(MAX_GEOJSON_SEGMENTS) {
                    if let (Some(a), Some(b)) = (to_xy(p0[0], p0[1]), to_xy(p1[0], p1[1])) {
                        lines.push([a, b]);
                    }
                }
                if !lines.is_empty() {
                    write_feat(&mut count, &GeoFeature {
                        kind: "Feature",
                        geometry: GeoGeom::MultiLineString {
                            coordinates: GeoLines::Segments(&lines),
                        },
                        properties: GeoProps {
                            layer,
                            etype: "SEGMENTS",
                            closed: None,
                            radius: None,
                            text: None,
                        },
                    })?;
                }
            }
            RichPrimitive::FilledContours {
                contours, style, ..
            } => {
                let layer = layer_of(*style);
                let areas = filled_polygons(contours, &to_xy);
                let geometry = match areas.as_slice() {
                    [] => continue,
                    [area] => GeoGeom::Polygon { coordinates: area },
                    _ => GeoGeom::MultiPolygon { coordinates: &areas },
                };
                write_feat(&mut count, &GeoFeature {
                    kind: "Feature",
                    geometry,
                    properties: GeoProps {
                        layer,
                        etype: "HATCH",
                        closed: None,
                        radius: None,
                        text: None,
                    },
                })?;
            }
            RichPrimitive::PositionedText(pt_data) => {
                let crate::rich_ir::PositionedTextData {
                    text,
                    anchor_world,
                    style,
                    is_label,
                    label_group,
                    group_full_text,
                    group_anchor_world,
                    ..
                } = pt_data.as_ref();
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
                    write_feat(&mut count, &GeoFeature {
                        kind: "Feature",
                        geometry: GeoGeom::Point { coordinates: pt },
                        properties: GeoProps {
                            layer,
                            etype: "TEXT",
                            closed: None,
                            radius: None,
                            text: Some(&txt),
                        },
                    })?;
                }
            }
            RichPrimitive::PointMarker { pos, style, .. } => {
                let layer = layer_of(*style);
                if let Some(pt) = to_xy(pos[0], pos[1]) {
                    write_feat(&mut count, &GeoFeature {
                        kind: "Feature",
                        geometry: GeoGeom::Point { coordinates: pt },
                        properties: GeoProps {
                            layer,
                            etype: "POINT",
                            closed: None,
                            radius: None,
                            text: None,
                        },
                    })?;
                }
            }
            _ => {}
        }
    }

    bw.write_all(format!("],\"feature_count\":{count}}}").as_bytes())
        .map_err(|e| format!("write {} failed: {e}", out_path.display()))?;
    bw.flush()
        .map_err(|e| format!("flush {} failed: {e}", out_path.display()))?;
    drop(bw);
    crate::cache_version::persist_named_temp_with_umask(tmp, out_path)
        .map_err(|e| format!("finalize {} failed: {}", out_path.display(), e.error))?;
    Ok(GeoJsonExportStats {
        feature_count: count,
        dropped_features,
        truncated_segment_features,
    })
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

mod stale_purge;

/// Replace `tilemap.json` through a temp file in the same directory and a rename, so a failed or
/// cancelled write leaves the previous manifest whole instead of truncated (#1293).
fn write_tilemap_atomic(tilemap_path: &Path, json_text: &str) -> Result<(), crate::CadError> {
    use std::io::Write as IoWrite;
    let dir = tilemap_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    stale_purge::require_real_dir(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)
        .map_err(|e| crate::CadError::runtime(format!("create temp tilemap.json failed: {e}")))?;
    tmp.write_all(json_text.as_bytes())
        .and_then(|()| tmp.flush())
        .map_err(|e| crate::CadError::runtime(format!("write tilemap.json failed: {e}")))?;
    crate::cache_version::persist_named_temp_with_umask(tmp, tilemap_path)
        .map_err(|e| crate::CadError::runtime(format!("write tilemap.json failed: {}", e.error)))
}

/// Publish the new `tilemap.json`, and only then purge what the previous export listed and the
/// new one no longer writes (#1293). If publishing fails, the previous manifest and its outputs
/// stay in place, so the next run can still purge them. A purge that leaves outputs behind is
/// added to `outcome.degradation` and the manifest is published again to record it.
fn publish_tilemap_then_purge(
    out_root: &Path,
    outcome: &mut TilePyramidOutcome,
    prior: &stale_purge::PriorExport,
    next: &stale_purge::NewExport<'_>,
    render: impl Fn(&TilePyramidOutcome) -> serde_json::Result<String>,
) -> Result<(), crate::CadError> {
    let serialize = |o: &TilePyramidOutcome| {
        render(o).map_err(|e| crate::CadError::runtime(format!("serialize tilemap.json failed: {e}")))
    };
    let tilemap_path = out_root.join("tilemap.json");
    let json_text = serialize(&*outcome)?;
    crate::cache_version::check_cancelled_typed()?;
    stale_purge::require_real_dir(out_root)?;
    write_tilemap_atomic(&tilemap_path, &json_text)?;
    let reasons = prior.purge_superseded(out_root, next).degraded_reasons();
    if !reasons.is_empty() {
        outcome.degradation.extend(reasons);
        write_tilemap_atomic(&tilemap_path, &serialize(&*outcome)?)?;
    }
    Ok(())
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
    let min_z = min_zoom.min(MAX_EXPORT_ZOOM);
    let max_z = max_zoom.max(min_z).min(MAX_EXPORT_ZOOM);

    let path = Path::new(path_str);
    let (doc, probe, _hit) = load_cached_doc(path)?;

    let extracted_geo =
        extract_geodata_with_georss(&doc, probe.dxf_has_geodata_marker.then_some(path));
    let (geodata, georss_pt, wkt_definition) = match extracted_geo {
        Some(g) => (Some(g.info), g.georss_pt, g.wkt_definition),
        None => (None, None, None),
    };

    // Unrotated prepared layout first so geographic-degree detection works cleanly
    let prepare = |auto_rotate| PreparedLayout::prepare_render(
        &doc, path, layout_arg, crate::rich_ir::normalize::RenderFrame {
            auto_rotate, need_bbox: true, shx_dir,
        },
    );
    let raw_prepared = prepare(false)?;
    let raw_cad_bbox = raw_prepared.smart_bbox.ok_or_else(|| {
        "EmptyFile: no drawable entities or non-empty bounding box in layout".to_string()
    })?;

    let mapper = CadGeoMapper::from_inputs(&GeoMapperInputs {
        geodata: geodata.as_ref(),
        georss_fallback: georss_pt,
        wkt_definition: wkt_definition.as_deref(),
        epsg_override,
        raw_cad_bbox,
        gcps,
        insunits: doc.header.insertion_units,
    })?;
    let is_geo = mapper.is_some();

    let prepared = if !is_geo && auto_rotate {
        prepare(true)?
    } else {
        raw_prepared
    };
    let do_rot = prepared.ucs_deg.abs() > 1.0;
    let rad = -prepared.ucs_deg.to_radians();
    let (cos_a, sin_a) = (rad.cos(), rad.sin());

    let unpadded_cad_bbox = prepared.smart_bbox.unwrap_or(raw_cad_bbox);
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
    // Validate the drawing's own extent, not the display padding: padding a world-wide, polar or
    // antimeridian drawing in a degree CRS pushes it past +/-180/90 by construction. The padded
    // box is only published, clamped to the WGS84 domain (#1773 review).
    if let Some(err) = mapper.as_ref().and_then(|m| m.extent_projection_error(unpadded_cad_bbox)) {
        return Err(err);
    }
    let publish_mbox = mapper.as_ref().map(|m| m.publish_bbox_mercator(cad_box, unpadded_cad_bbox));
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
        include_nonplot: false,
        skip_acis_wireframe: false,
        shaded_3d_handles: None,
        allow_raster_lod: false,
    };
    let font = load_tile_font(font_path);
    let fallback_fonts = crate::render::load_fallback_fonts(font_path);
    let ir = build_rich_scene_ir_prepared_with_font(&doc, path, &prepared, &opts, font.as_deref());
    ir.check_publish_limits()?;
    let mut tile_degraded_reasons: Vec<String> = mapper
        .as_ref()
        .map(|m| m.degraded_reasons.clone())
        .unwrap_or_default();
    ir.wide_dash_fallbacks.append_reasons(&mut tile_degraded_reasons);
    ir.hatch_limits.append_reason(&mut tile_degraded_reasons);

    if fmt == "geojson" {
        let out_root = Path::new(out_dir);
        crate::batch_frames::create_output_dir(crate::batch_frames::TILES_OUT_LABEL, out_dir)
            .map_err(String::from)?;
        stale_purge::require_real_dir(out_root).map_err(String::from)?;
        let prior_export = stale_purge::PriorExport::read(out_root);
        let gj_path = out_root.join("features.geojson");
        let gj_stats =
            export_ir_to_geojson(&ir, mapper.as_ref(), do_rot, cos_a, sin_a, &gj_path)?;
        let (bounds_out, wgs84_out, mercator_out) = if let Some(ref m) = mapper {
            // GeoJSON uses WGS84 coordinates directly, including latitudes
            // beyond the Web Mercator tile grid's approximately ±85° limit.
            let (lon_min, lat_min, lon_max, lat_max) =
                m.publish_bbox_wgs84(cad_box, unpadded_cad_bbox);
            let wgs84 = [lon_min, lat_min, lon_max, lat_max];
            let mbox = publish_mbox.unwrap_or_else(|| m.bbox_cad_to_mercator(cad_box));
            (wgs84, Some(wgs84), Some([mbox.0, mbox.1, mbox.2, mbox.3]))
        } else {
            ([cad_box.0, cad_box.1, cad_box.2, cad_box.3], None, None)
        };
        let tilemap_path = out_root.join("tilemap.json");
        let mut degradation = cad_kernel::DegradationMeta::from_reasons(tile_degraded_reasons);
        let gj_truncated =
            gj_stats.dropped_features > 0 || gj_stats.truncated_segment_features > 0;
        if gj_stats.dropped_features > 0 {
            degradation.push(format!(
                "geojson_feature_limit_reached(kept={},dropped={})",
                gj_stats.feature_count, gj_stats.dropped_features
            ));
        }
        if gj_stats.truncated_segment_features > 0 {
            degradation.push(format!(
                "geojson_segments_truncated({})",
                gj_stats.truncated_segment_features
            ));
        }
        let mut outcome = TilePyramidOutcome {
            ok: true,
            out_dir: out_dir.to_string(),
            tilemap_path: tilemap_path.to_string_lossy().into_owned(),
            index_html_path: None,
            mode: "geojson".to_string(),
            layout: ir.active_layout.clone(),
            theme: theme.to_string(),
            format: "geojson".to_string(),
            tile_size,
            min_zoom: min_z,
            max_zoom: max_z,
            requested_max_zoom: None,
            tile_count: 0,
            skipped_empty_tiles: 0,
            capped_by_max_tiles: false,
            truncated: gj_truncated,
            bounds: bounds_out,
            cad_bbox: [cad_box.0, cad_box.1, cad_box.2, cad_box.3],
            tile_grid_bbox: None,
            wgs84_bbox: wgs84_out,
            mercator_bbox: mercator_out,
            epsg: mapper.as_ref().and_then(|m| m.epsg),
            epsg_source: mapper.as_ref().map(|m| m.epsg_source.to_string()),
            geodata,
            degradation,
            indexed_entities: ir.primitives.len(),
            indexed_labels: 0,
            elapsed_ms: t0.elapsed().as_millis() as u64,
            gcp_fit: mapper.as_ref().and_then(|m| m.gcp_fit.clone()),
            geojson_path: Some(gj_path.to_string_lossy().into_owned()),
            feature_count: Some(gj_stats.feature_count),
            dropped_features: (gj_stats.dropped_features > 0)
                .then_some(gj_stats.dropped_features),
            truncated_segment_features: (gj_stats.truncated_segment_features > 0)
                .then_some(gj_stats.truncated_segment_features),
        };
        let no_tiles = HashSet::new();
        let next = stale_purge::NewExport {
            tiles: &no_tiles,
            tile_ext: None,
            writes_geojson: true,
            writes_index_html: false,
        };
        publish_tilemap_then_purge(out_root, &mut outcome, &prior_export, &next, |o| {
            serde_json::to_string_pretty(&portable_tile_outcome(o))
        })
        .map_err(String::from)?;
        return Ok(outcome);
    }

    crate::error_classify::validate_theme(theme)?;
    let theme_mode = ThemeMode::parse(theme);
    let ctb_map: Option<CtbMap> = match ctb_path.map(str::trim).filter(|s| !s.is_empty()) {
        Some(cp) => match crate::ctb::parse_ctb_file_checked(Path::new(cp)) {
            Ok(m) => Some(m),
            Err(err) => {
                tile_degraded_reasons.push(format!("ctb_unreadable({cp}: {err})"));
                None
            }
        },
        None => None,
    };
    ir.linetype_rep_limits.append_reason(&mut tile_degraded_reasons);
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
        if matches!(prim, RichPrimitive::PositionedText(_)) {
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
    let mut zoom_grid_capped = false;
    let mut max_candidate_zoom: Option<u32> = None;
    let (mode_str, bounds_out, tile_grid_bbox, wgs84_out, mercator_out, candidates) =
        if let Some(ref m) = mapper {
            let mbox = publish_mbox.unwrap_or_else(|| m.bbox_cad_to_mercator(cad_box));
            let (lon_min, lat_min) = mercator_to_lonlat(mbox.0, mbox.1);
            let (lon_max, lat_max) = mercator_to_lonlat(mbox.2, mbox.3);
            let mut cands = Vec::new();
            for z in min_z..=max_z {
                let (tx0, ty0) = wgs84_to_tile_xy(lon_min, lat_max, z);
                let (tx1, ty1) = wgs84_to_tile_xy(lon_max, lat_min, z);
                let nx = (tx1.saturating_sub(tx0) + 1) as u64;
                let ny = (ty1.saturating_sub(ty0) + 1) as u64;
                if nx * ny > 250_000 {
                    zoom_grid_capped = true;
                    break;
                }
                max_candidate_zoom = Some(z);
                for tx in tx0..=tx1 {
                    for ty in ty0..=ty1 {
                        cands.push((z, tx, ty, tile_bounds_mercator(z, tx, ty)));
                    }
                }
            }
            (
                "geo_xyz".to_string(),
                [lon_min, lat_min, lon_max, lat_max],
                Some([cad_box.0, cad_box.1, cad_box.2, cad_box.3]),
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
                    zoom_grid_capped = true;
                    break;
                }
                max_candidate_zoom = Some(z);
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
                Some([sq_xmin, sq_ymin, sq_xmax, sq_ymax]),
                None,
                None,
                cands,
            )
        };

    if candidates.is_empty() && zoom_grid_capped {
        return Err(format!(
            "InvalidArgs: min_zoom={min_z} exceeds maximum generatable zoom level (per-level grid budget 250000 tiles)"
        ));
    }

    let (jobs, skipped_empty_tiles, capped_by_max_tiles) =
        cull_tiles_with_rtree(&rtree, candidates, 0.06, MAX_TILES_HARD_CAP);

    let out_root = Path::new(out_dir);
    crate::batch_frames::create_output_dir(crate::batch_frames::TILES_OUT_LABEL, out_dir)
        .map_err(String::from)?;
    stale_purge::require_real_dir(out_root).map_err(String::from)?;
    // Read before any tile is written: it lists what the previous export owns here (#1293).
    let prior_export = stale_purge::PriorExport::read(out_root);

    let mut dirs = HashSet::new();
    for job in &jobs {
        dirs.insert((job.z, job.tx));
    }
    for (z, tx) in dirs {
        fs::create_dir_all(out_root.join(z.to_string()).join(tx.to_string()))
            .map_err(|e| format!("mkdir tile dir failed: {e}"))?;
    }

    let shx_registry = crate::render::shx_registry_for_render(shx_dir, path, &doc);
    let transparent_bg = is_geo && fmt == "png";

    let request = cad_kernel::request_ctx::RequestContext::capture();
    // A fill spans many tiles; count each primitive that fell back once.
    let fill_fallback_prims = std::sync::Mutex::new(std::collections::BTreeSet::<usize>::new());
    let tile_bytes = (tile_size as usize).pow(2) * (12 + MAX_TILE_CLIP_MASKS + 2)
        + MAX_TILE_GLYPH_CACHE_BYTES;
    let results: Result<Vec<_>, String> =
        cad_runtime::compute_pool::run_in_compute_pool(|| {
            jobs
        .par_iter()
        .map_init(
            || (HashMap::new(), None, None),
            |(glyph_cache, pixmap_slot, reservation), job| request.run(|| {
                crate::cache_version::check_cancelled()?;
                if reservation.is_none() {
                    *reservation = Some(crate::memory_budget::reserve("tile workspace", tile_bytes)?);
                }
                // Bound per-worker glyph cache by both entry count and decoded bitmap bytes.
                if glyph_cache.len() > 2048
                    || glyph_cache
                        .values()
                        .map(|(_, b): &(_, Vec<u8>)| b.len() + 64)
                        .sum::<usize>()
                        > MAX_TILE_GLYPH_CACHE_BYTES
                {
                    glyph_cache.clear();
                }
                let mut pixmap = match pixmap_slot.take() {
                    Some(p) => p,
                    None => Pixmap::new(tile_size, tile_size)
                        .ok_or_else(|| "Failed to allocate tile Pixmap".to_string())?,
                };
                if transparent_bg {
                    pixmap.data_mut().fill(0);
                } else {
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
                    let extent_merc =
                        publish_mbox.unwrap_or_else(|| m.bbox_cad_to_mercator(cad_box));
                    let (px_per_unit, geo_rot_rad) =
                        m.tile_linearisation(job.bounds, m_scale, unpadded_cad_bbox, extent_merc);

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

                let tile_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mut emitter = crate::render::RasterEmitter::for_tile(
                        RasterCanvas {
                            ir: &ir,
                            proj: &proj,
                            lut: &lut,
                            shx_registry: &shx_registry,
                            pixmap,
                            font: font.as_ref(),
                            fallback_fonts: fallback_fonts.clone(),
                            glyph_cache,
                            stroke_w: 1.0,
                            min_stroke_w: 0.65,
                            min_text_px_h: 2.2,
                            max_text_px_h: 96.0,
                            shx_stroke_mul: 0.85,
                            transparent_bg,
                            respect_stroke_alpha: true,
                            label_occ: None,
                            halo_rgb: (255, 255, 255),
                            scratch_mask: None,
                            drawn: 0,
                            text_drawn: 0,
                            text_greeked: 0,
                            fill_fallbacks: 0,
                        },
                        MAX_TILE_CLIP_MASKS,
                    );
                    let mut fell_back = Vec::new();
                    for (i, &idx) in job.indices.iter().enumerate() {
                        if i % 256 == 0 && cad_kernel::request_ctx::request_cancelled() {
                            return (Err("Cancelled: request cancelled".to_owned()), emitter.canvas.pixmap);
                        }
                        if let Some(prim) = ir.primitives.get(idx) {
                            let before = emitter.canvas.fill_fallbacks;
                            emitter.emit_primitive(prim);
                            if emitter.canvas.fill_fallbacks > before {
                                fell_back.push(idx);
                            }
                        }
                    }
                    if !fell_back.is_empty() {
                        fill_fallback_prims
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .extend(fell_back);
                    }

                    let empty = emitter.canvas.drawn == 0
                        || (transparent_bg
                            && !emitter.canvas.pixmap.data().chunks_exact(4).any(|px| px[3] > 0));
                    let encoded = if empty {
                        Ok(None)
                    } else {
                        encode_tile_bytes(&emitter.canvas.pixmap, fmt).map(Some)
                    };
                    (encoded, emitter.canvas.pixmap)
                }));
                match tile_res {
                    Ok((encoded, returned_pixmap)) => {
                        *pixmap_slot = Some(returned_pixmap);
                        match encoded? {
                            None => Ok(None),
                            Some(bytes) => {
                                let tile_path = out_root
                                    .join(job.z.to_string())
                                    .join(job.tx.to_string())
                                    .join(format!("{}.{fmt}", job.ty));
                                crate::cache_version::check_cancelled()?;
                                fs::write(&tile_path, &bytes).map_err(|e| {
                                    format!("write tile {} failed: {e}", tile_path.display())
                                })?;
                                Ok(Some((job.z, job.tx, job.ty, job.bounds)))
                            }
                        }
                    }
                    Err(_) => Err(format!(
                        "internal panic rendering tile {}/{}/{}",
                        job.z, job.tx, job.ty
                    )),
                }
            }),
        )
        .collect()
        });
    let results = results?;
    crate::cache_version::check_cancelled()?;
    cad_runtime::compute_pool::run_in_compute_pool(|| {
        rayon::broadcast(|_| crate::maybe_trim_heap(60_000));
    });

    let mut generated_tiles = Vec::new();
    let mut skipped_after_render = 0usize;
    for r in results {
        if let Some(tile_meta) = r {
            generated_tiles.push(tile_meta);
        } else {
            skipped_after_render += 1;
        }
    }
    let kept_tiles: HashSet<(u32, u32, u32)> =
        generated_tiles.iter().map(|&(z, x, y, _)| (z, x, y)).collect();
    let tile_count = generated_tiles.len();
    let tiles_index = build_tiles_index(&label_points, &label_rtree, &generated_tiles, fmt);

    let tilemap_path = out_root.join("tilemap.json");
    let index_html_path = out_root.join("index.html");
    let elapsed_ms = t0.elapsed().as_millis() as u64;

    let effective_max_zoom = tiles_index
        .iter()
        .map(|t| t.z)
        .max()
        .or(max_candidate_zoom)
        .unwrap_or(min_z);
    let tile_truncated = zoom_grid_capped || capped_by_max_tiles;
    crate::rich_ir::report_fill_fallbacks(
        fill_fallback_prims.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner).len(),
        &mut tile_degraded_reasons,
    );
    if zoom_grid_capped {
        tile_degraded_reasons.push(format!(
            "tile_zoom_grid_budget_capped(requested_max_zoom={max_z},effective_max_zoom={effective_max_zoom})"
        ));
    }
    if capped_by_max_tiles {
        tile_degraded_reasons.push(format!("tile_max_tiles_capped({MAX_TILES_HARD_CAP})"));
    }
    let mut outcome = TilePyramidOutcome {
        ok: true,
        out_dir: out_dir.to_string(),
        tilemap_path: tilemap_path.to_string_lossy().into_owned(),
        index_html_path: Some(index_html_path.to_string_lossy().into_owned()),
        mode: mode_str,
        layout: ir.active_layout.clone(),
        theme: theme.to_string(),
        format: fmt.to_string(),
        tile_size,
        min_zoom: min_z,
        max_zoom: effective_max_zoom,
        requested_max_zoom: (effective_max_zoom != max_z).then_some(max_z),
        tile_count,
        skipped_empty_tiles: skipped_empty_tiles + skipped_after_render,
        capped_by_max_tiles,
        truncated: tile_truncated,
        bounds: bounds_out,
        cad_bbox: [
            unpadded_cad_bbox.0,
            unpadded_cad_bbox.1,
            unpadded_cad_bbox.2,
            unpadded_cad_bbox.3,
        ],
        tile_grid_bbox,
        wgs84_bbox: wgs84_out,
        mercator_bbox: mercator_out,
        epsg: mapper.as_ref().and_then(|m| m.epsg),
        epsg_source: mapper.as_ref().map(|m| m.epsg_source.to_string()),
        geodata,
        degradation: cad_kernel::DegradationMeta::from_reasons(tile_degraded_reasons),
        indexed_entities,
        indexed_labels: label_points.len(),
        elapsed_ms,
        gcp_fit: mapper.as_ref().and_then(|m| m.gcp_fit.clone()),
        geojson_path: None,
        feature_count: None,
        dropped_features: None,
        truncated_segment_features: None,
    };

    #[derive(Serialize)]
    struct TilemapFile<'a> {
        #[serde(flatten)]
        portable: &'a TilePyramidOutcome,
        tiles_index: &'a [TileLabelEntry],
    }

    let next = stale_purge::NewExport {
        tiles: &kept_tiles,
        tile_ext: Some(fmt),
        writes_geojson: false,
        writes_index_html: true,
    };
    publish_tilemap_then_purge(out_root, &mut outcome, &prior_export, &next, |o| {
        let portable = portable_tile_outcome(o);
        serde_json::to_string_pretty(&TilemapFile { portable: &portable, tiles_index: &tiles_index })
    })
    .map_err(String::from)?;
    crate::cache_version::check_cancelled()?;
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
    fn physical_units_never_trigger_inferred_geographic_degrees() {
        let mapper = |unit, epsg| {
            CadGeoMapper::from_inputs(&GeoMapperInputs {
                geodata: None,
                georss_fallback: None,
                wkt_definition: None,
                epsg_override: epsg,
                raw_cad_bbox: (116.2, 39.7, 116.3, 39.8),
                gcps: &[],
                insunits: unit,
            })
            .unwrap()
        };
        for code in 1..=24 {
            assert!(mapper(code, None).is_none(), "unit {code}");
        }
        assert_eq!(mapper(0, None).unwrap().epsg, Some(4490));
        assert_eq!(mapper(21, Some(4326)).unwrap().epsg, Some(4326));
    }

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

        // Self-closing Name must not capture text from a later sibling.
        let empty_name = r#"<ProjectedCRS><Name/><Unrelated>NOT_A_CRS_NAME</Unrelated></ProjectedCRS>"#;
        assert_eq!(parse_crs_from_definition(empty_name).1, None);

        let wkt = r#"PROJCS["CGCS2000 / 3-degree Gauss-Kruger CM 120E",GEOGCS["China Geodetic Coordinate System 2000",DATUM["China_2000",SPHEROID["CGCS2000",6378137,298.257222101]],AUTHORITY["EPSG","4490"]],PROJECTION["Transverse_Mercator"],AUTHORITY["EPSG","4549"]]"#;
        assert_eq!(parse_crs_from_definition(wkt).0, Some(4549));

        // Datum-only XML must NOT falsely return Datum EPSG 6326 as CoordinateSystem EPSG
        let datum_only = r#"<Dictionary><ProjectedCoordinateSystem id="WORLD-LM-CONIC"></ProjectedCoordinateSystem><Alias id="6326" type="Datum"><Namespace>EPSG Code</Namespace></Alias></Dictionary>"#;
        assert_eq!(parse_crs_from_definition(datum_only).0, None);

        // Raw DXF GEODATA group code scan
        let dxf = "  0\nSECTION\n  2\nOBJECTS\n  0\nGEODATA\n 70\n1\n 10\n100.5\n 20\n200.5\n 30\n0.0\n 11\n500000.0\n 21\n2500000.0\n 31\n0.0\n 40\n1.0\n 12\n0.0\n 22\n1.0\n301\n<ProjectedCRS id=\"CGCS2000\">EPSG:4547</ProjectedCRS>\n302\n<georss:point>22.6 114.0</georss:point>\n  0\nENDSEC\n";
        let raw = scan_dxf_geodata_reader(Cursor::new(dxf)).unwrap();
        let parsed = parse_geodata(&raw, "dxf_raw_scan");
        assert_eq!(parsed.georss_pt, Some((114.0, 22.6)));
        let info = parsed.info;
        assert_eq!(info.epsg, Some(4547));
        assert_eq!(info.design_point, [100.5, 200.5, 0.0]);
        assert_eq!(info.reference_point, [500_000.0, 2_500_000.0, 0.0]);
        assert_eq!(info.scale_factor, 1.0);

        // Auto-detect geographic degree bbox (cgcs2000_multipolygon.dxf style)
        assert!(detect_geographic_deg_bbox((121.666, 29.942, 121.715, 29.981)));
        assert!(!detect_geographic_deg_bbox((0.0, 0.0, 5000.0, 3000.0)));
        assert!(!detect_geographic_deg_bbox((0.0, 0.0, 1.0, 1.0)));

        // Cross-version GEODATA v1 (R2007/R2009: 301 CS-Map key + 303 datum + 304 WKT + code 46 scale + code 52 north + post-93 mesh points 12/22)
        let dxf_v1 = concat!(
            "  0\nSECTION\n  2\nOBJECTS\n  0\nGEODATA\n  5\n2A0\n",
            " 90\n1\n 70\n2\n",
            " 10\n10.0\n 20\n20.0\n 30\n0.0\n",
            " 11\n500000.0\n 21\n3450000.0\n 31\n0.0\n",
            " 46\n0.001\n 52\n90.0\n",
            "301\nCUSTOM-LOCAL-KEY\n303\nWGS84\n",
            "304\nPROJCS[\"WGS 84 / UTM zone 50N\",GEOGCS[\"WGS 84\",AUTHORITY[\"EPSG\",\"4326\"]],AUTHORITY[\"EPSG\",\"32650\"]]\n",
            " 93\n2\n",
            " 12\n500100.0\n 22\n3450100.0\n 13\n121.0\n 23\n31.2\n",
            " 12\n500200.0\n 22\n3450200.0\n 13\n121.1\n 23\n31.3\n",
            "  0\nENDSEC\n"
        );
        let raw_v1 = scan_dxf_geodata_reader(Cursor::new(dxf_v1)).unwrap();
        let info_v1 = parse_geodata(&raw_v1, "dxf_raw_scan").info;
        assert_eq!(info_v1.epsg, Some(32650));
        assert_eq!(info_v1.crs_name.as_deref(), Some("WGS 84 / UTM zone 50N"));
        assert!((info_v1.scale_factor - 0.001).abs() < 1e-12);
        // 90 deg clockwise from +Y North = East [1.0, 0.0], NOT clobbered by mesh (500200, 3450200)
        assert!((info_v1.north_direction[0] - 1.0).abs() < 1e-9);
        assert!(info_v1.north_direction[1].abs() < 1e-9);

        // WKT2 (v3 R2018+) & CS-Map alias resolution
        let wkt2 = r#"PROJCRS["WGS 84 / Pseudo-Mercator",BASEGEOGCRS["WGS 84",ID["EPSG",4326]],ID["EPSG",3857]]"#;
        let (ep2, nm2, deg2) = parse_crs_from_definition(wkt2);
        assert_eq!(ep2, Some(3857));
        assert_eq!(nm2.as_deref(), Some("WGS 84 / Pseudo-Mercator"));
        assert!(!deg2);
        assert_eq!(parse_crs_from_definition("UTM84-51N"), (Some(32651), Some("UTM84-51N".into()), false));
        assert_eq!(parse_crs_from_definition("LL84"), (Some(4326), Some("LL84".into()), true));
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

    fn gcp_mapper(gcps: &[GcpPoint], epsg_override: Option<u32>) -> Result<Option<CadGeoMapper>, String> {
        CadGeoMapper::from_inputs(&GeoMapperInputs {
            geodata: None,
            georss_fallback: None,
            wkt_definition: None,
            epsg_override,
            raw_cad_bbox: (0.0, 0.0, 100.0, 100.0),
            gcps,
            insunits: 0,
        })
    }

    fn gcps_of(raw: &[&str]) -> Vec<GcpPoint> {
        raw.iter().map(|r| parse_gcp_arg(r).unwrap()).collect()
    }

    /// #1777: left/right mirrored control points used to collapse a ~96 m site to a 0.2 mm speck
    /// (`scale=2e-6`, `rms=68.2 m`) and still succeed; a reflection must fail closed as `InvalidGCP`.
    #[test]
    fn mirrored_gcps_fail_closed_instead_of_collapsing_the_site() {
        let mirrored = gcps_of(&[
            "0,0,120.0000,30.0000",
            "100,0,119.9990,30.0000",
            "100,100,119.9990,30.0008660254",
            "0,100,120.0000,30.0008660254",
        ]);
        let err = gcp_mapper(&mirrored, None).unwrap_err();
        assert!(err.starts_with("InvalidGCP:") && err.contains("mirrored"), "err={err}");
        assert_eq!(crate::error_classify::classify_error_message(&err).exit_code, 2);

        // A thin mirrored strip still half-fits a 180-degree rotation; the reflection test catches it.
        let (mx0, my0) = lonlat_to_mercator(114.057868, 22.543099);
        let s = 1.0 / 22.543099_f64.to_radians().cos();
        let strip: Vec<GcpPoint> = [(0.0, 0.0), (100.0, 0.0), (100.0, 10.0), (0.0, 10.0)]
            .iter()
            .map(|&(x, y): &(f64, f64)| {
                let (lon, lat) = mercator_to_lonlat(mx0 - x * s, my0 + y * s);
                GcpPoint { cad_x: x, cad_y: y, lon, lat }
            })
            .collect();
        let err = gcp_mapper(&strip, None).unwrap_err();
        assert!(err.starts_with("InvalidGCP:") && err.contains("mirrored"), "err={err}");

        // The same corners un-mirrored still fit, and two points can never be contradictory.
        let fine = gcps_of(&[
            "0,0,119.9990,30.0000",
            "100,0,120.0000,30.0000",
            "100,100,120.0000,30.0008660254",
            "0,100,119.9990,30.0008660254",
        ]);
        let fit = gcp_mapper(&fine, None).unwrap().unwrap();
        let info = fit.gcp_fit.as_ref().unwrap();
        assert!(info.scale_m_per_unit > 0.9, "scale={}", info.scale_m_per_unit);
        assert!(gcp_mapper(&gcps_of(&["0,0,114.0,22.0", "841,0,114.0002,22.0"]), None).is_ok());
    }

    #[test]
    fn contradictory_gcps_fail_closed_as_invalid_gcp() {
        // Two diagonal corners swapped: neither a rotation nor a reflection explains the set.
        let swapped = gcps_of(&[
            "0,0,119.9990,30.0000",
            "100,0,120.0000,30.0000",
            "100,100,119.9990,30.0008660254",
            "0,100,120.0000,30.0008660254",
        ]);
        let err = gcp_mapper(&swapped, None).unwrap_err();
        assert!(err.starts_with("InvalidGCP:") && err.contains("inconsistent"), "err={err}");

        // Exact Procrustes determinant & minor-axis variance checks across aspect ratios & noise:
        let (mx0, my0) = lonlat_to_mercator(114.057868, 22.543099);
        let s = 1.0 / 22.543099_f64.to_radians().cos();
        let make = |pairs: &[(f64, f64, f64, f64)]| -> Vec<GcpPoint> {
            pairs
                .iter()
                .map(|&(cx, cy, gx, gy)| {
                    let (lon, lat) = mercator_to_lonlat(mx0 + gx * s, my0 + gy * s);
                    GcpPoint { cad_x: cx, cad_y: cy, lon, lat }
                })
                .collect()
        };
        // 1. Mirrored 500x12 road corridor (N<->S inversion) fails closed as mirrored.
        let road_mirrored = make(&[
            (0.0, 0.0, 0.0, 12.0),
            (500.0, 0.0, 500.0, 12.0),
            (500.0, 12.0, 500.0, 0.0),
            (0.0, 12.0, 0.0, 0.0),
        ]);
        let err = gcp_mapper(&road_mirrored, None).unwrap_err();
        assert!(err.starts_with("InvalidGCP:") && err.contains("mirrored"), "road={err}");
        // 2. Adding +/-10m noise to a mirrored 100x15 building must stay rejected (monotonic).
        let noisy_mirrored = make(&[
            (0.0, 0.0, 100.0, 10.0),
            (100.0, 0.0, 0.0, -10.0),
            (100.0, 15.0, 0.0, 25.0),
            (0.0, 15.0, 100.0, 5.0),
        ]);
        let err = gcp_mapper(&noisy_mirrored, None).unwrap_err();
        assert!(err.starts_with("InvalidGCP:") && err.contains("mirrored"), "noisy={err}");
        // 3. Bowtie 100x30 rectangle with West corners swapped fails closed as inconsistent.
        let bowtie = make(&[
            (0.0, 0.0, 0.0, 30.0),
            (100.0, 0.0, 100.0, 0.0),
            (100.0, 30.0, 100.0, 30.0),
            (0.0, 30.0, 0.0, 0.0),
        ]);
        let err = gcp_mapper(&bowtie, None).unwrap_err();
        assert!(err.starts_with("InvalidGCP:") && err.contains("inconsistent"), "bowtie={err}");
        // 4. Valid slightly noisy 500x12 corridor and 3-point collinear jitter still succeed.
        let road_ok = make(&[
            (0.0, 0.0, 0.3, -0.4),
            (500.0, 0.0, 499.6, 0.5),
            (500.0, 12.0, 500.4, 11.7),
            (0.0, 12.0, -0.2, 12.3),
        ]);
        assert!(gcp_mapper(&road_ok, None).is_ok());
        let collinear_ok = make(&[(0.0, 0.0, 0.0, 0.5), (50.0, 0.0, 50.0, -0.5), (100.0, 0.0, 100.0, 0.5)]);
        assert!(gcp_mapper(&collinear_ok, None).is_ok());
        // 5. Collinear 3-point swap fails closed as inconsistent.
        let collinear_swap = make(&[(0.0, 0.0, 0.0, 0.0), (50.0, 0.0, 100.0, 0.0), (100.0, 0.0, 50.0, 0.0)]);
        let err = gcp_mapper(&collinear_swap, None).unwrap_err();
        assert!(err.starts_with("InvalidGCP:") && err.contains("inconsistent"), "col_swap={err}");
        // 6. Rotation-invariant collinear street (30 deg, 1 mm rounding), 5 cm bend + 0.4 m GPS
        //    jitter, and 1000x2 corridor with 1.2 m longitudinal jitter must all remain accepted.
        let (c30, s30) = (30.0_f64.to_radians().cos(), 30.0_f64.to_radians().sin());
        let rot = |x: f64, y: f64| {
            (
                ((x * c30 - y * s30) * 1000.0).round() / 1000.0,
                ((x * s30 + y * c30) * 1000.0).round() / 1000.0,
            )
        };
        let p0 = rot(0.0, 0.0);
        let p1 = rot(50.0, 0.0);
        let p2 = rot(100.0, 0.0);
        let col_rot30 = make(&[(p0.0, p0.1, 0.0, 0.5), (p1.0, p1.1, 50.0, -0.5), (p2.0, p2.1, 100.0, 0.5)]);
        assert!(gcp_mapper(&col_rot30, None).is_ok(), "col_rot30");
        let bent_road = make(&[(0.0, 0.0, 0.0, 0.4), (50.0, 0.05, 50.0, -0.4), (100.0, 0.0, 100.0, 0.4)]);
        assert!(gcp_mapper(&bent_road, None).is_ok(), "bent_road");
        let corridor_1000x2 = make(&[
            (0.0, 0.0, 1.2, 0.0),
            (1000.0, 0.0, 998.8, 0.0),
            (1000.0, 2.0, 1001.2, 2.0),
            (0.0, 2.0, -1.2, 2.0),
        ]);
        assert!(gcp_mapper(&corridor_1000x2, None).is_ok(), "corridor_1000x2");
        // 7. Valid 2-point sets and exact 3-point collinear sets must never trip rank-1 ULP roundoff.
        let human_2pt = gcps_of(&[
            "10.3,20.7,116.397128,39.916527",
            "147.9,283.1,116.398912,39.918741",
        ]);
        assert!(gcp_mapper(&human_2pt, None).is_ok(), "human_2pt");
        for i in 0..360 {
            let ang = (i as f64) * 1.0_f64.to_radians();
            let (ca, sa) = (ang.cos(), ang.sin());
            let col2 = make(&[(10.3, 20.7, 0.0, 0.0), (10.3 + 200.0 * ca, 20.7 + 200.0 * sa, 300.0 * ca, 300.0 * sa)]);
            assert!(gcp_mapper(&col2, None).is_ok(), "col2 angle={i}");
            let col3 = make(&[
                (10.3, 20.7, 0.0, 0.0),
                (10.3 + 100.0 * ca, 20.7 + 100.0 * sa, 150.0 * ca, 150.0 * sa),
                (10.3 + 250.0 * ca, 20.7 + 250.0 * sa, 375.0 * ca, 375.0 * sa),
            ]);
            assert!(gcp_mapper(&col3, None).is_ok(), "col3 angle={i}");
        }
    }

    /// #1777: `--gcp` used to silently override `--epsg` (even an unsupported `--epsg 99999`).
    #[test]
    fn gcp_and_epsg_are_mutually_exclusive() {
        let gcps = gcps_of(&["0,0,120.0000,30.0000", "100,0,120.0010,30.0000", "0,100,120.0000,30.0009"]);
        assert_eq!(gcp_mapper(&gcps, None).unwrap().unwrap().epsg_source, "gcp");
        for ep in [99999u32, 3857, 4326] {
            let err = gcp_mapper(&gcps, Some(ep)).unwrap_err();
            assert!(err.starts_with("InvalidArgs:") && err.contains("--epsg"), "epsg {ep}: {err}");
            let c = crate::error_classify::classify_error_message(&err);
            assert_eq!((c.code, c.exit_code), ("INVALID_ARGS", 2), "epsg {ep}");
        }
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

        let mapper = CadGeoMapper::from_inputs(&GeoMapperInputs {
            geodata: None,
            georss_fallback: None,
            wkt_definition: None,
            epsg_override: None,
            raw_cad_bbox: (0.0, 0.0, 100.0, 60.0),
            gcps: &gcps,
            insunits: 0,
        })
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
            Box::new(Text::with_value("BUILDING-A".to_string(), Vector3::new(50.0, 30.0, 0.0))
                .with_height(2.0)),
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

    #[test]
    fn test_proj4rs_china_utm_and_international_grids_roundtrip() {
        // Geographic CRS roundtrip
        for epsg in [4326u32, 4490, 4269, 4258, 4610, 4214] {
            let (x, y) = wgs84_to_crs(116.397, 39.916, epsg).unwrap();
            let (lon, lat) = crs_to_wgs84(x, y, epsg).unwrap();
            assert!((lon - 116.397).abs() < 1e-9 && (lat - 39.916).abs() < 1e-9, "EPSG:{epsg}");
        }

        // Web Mercator 3857 & 900913
        for epsg in [3857u32, 900913] {
            let (mx, my) = wgs84_to_crs(114.057868, 22.543099, epsg).unwrap();
            let (emx, emy) = lonlat_to_mercator(114.057868, 22.543099);
            assert!((mx - emx).abs() < 1e-3 && (my - emy).abs() < 1e-3, "EPSG:{epsg}");
            let (lon, lat) = crs_to_wgs84(mx, my, epsg).unwrap();
            assert!((lon - 114.057868).abs() < 1e-9 && (lat - 22.543099).abs() < 1e-9);
        }

        // China 3-deg & 6-deg Gauss-Kruger: CGCS2000, Beijing 1954, Xi'an 1980
        let gk_cases: &[(u32, f64, f64, bool)] = &[
            (4526, 114.5, 22.6, true),   // CGCS2000 3-deg zone 38 (CM 114E)
            (4547, 114.5, 22.6, false),  // CGCS2000 3-deg CM 114E
            (4498, 117.5, 39.9, true),   // CGCS2000 6-deg zone 20 (CM 117E)
            (4509, 117.5, 39.9, false),  // CGCS2000 6-deg CM 117E
            (2415, 117.5, 39.9, true),   // Beijing 1954 3-deg zone 39 (CM 117E)
            (2436, 117.5, 39.9, false),  // Beijing 1954 3-deg CM 117E
            (21420, 117.5, 39.9, true),  // Beijing 1954 6-deg zone 20 (CM 117E)
            (21480, 117.5, 39.9, false), // Beijing 1954 6-deg CM 117E
            (2363, 117.5, 39.9, true),   // Xi'an 1980 3-deg zone 39 (CM 117E)
            (2384, 117.5, 39.9, false),  // Xi'an 1980 3-deg CM 117E
            (2334, 117.5, 39.9, true),   // Xi'an 1980 6-deg zone 20 (CM 117E)
            (2345, 117.5, 39.9, false),  // Xi'an 1980 6-deg CM 117E
        ];
        for &(epsg, lon, lat, has_zone) in gk_cases {
            let (e, n) = wgs84_to_crs(lon, lat, epsg).unwrap();
            assert_eq!(e >= 10_000_000.0, has_zone, "EPSG:{epsg} easting={e}");
            let (rlon, rlat) = crs_to_wgs84(e, n, epsg).unwrap();
            assert!((rlon - lon).abs() < 1e-8 && (rlat - lat).abs() < 1e-8, "EPSG:{epsg}");
            // Verify unprefixed / prefixed zone-prefix tolerance
            if has_zone {
                let local_e = e - (e / 1_000_000.0).floor() * 1_000_000.0;
                let (ulon, ulat) = crs_to_wgs84(local_e, n, epsg).unwrap();
                assert!((ulon - lon).abs() < 1e-8 && (ulat - lat).abs() < 1e-8, "EPSG:{epsg} unprefixed");
            }
        }

        // UTM families: WGS84 N/S, ETRS89, NAD83
        for &(epsg, lon, lat) in &[
            (32650u32, 116.4, 39.9),  // WGS84 UTM 50N
            (32756, 151.2, -33.86),   // WGS84 UTM 56S (Sydney)
            (25832, 9.99, 53.55),     // ETRS89 UTM 32N (Hamburg)
            (26918, -73.985, 40.748), // NAD83 UTM 18N (New York)
        ] {
            let (e, n) = wgs84_to_crs(lon, lat, epsg).unwrap();
            let (rlon, rlat) = crs_to_wgs84(e, n, epsg).unwrap();
            assert!((rlon - lon).abs() < 1e-8 && (rlat - lat).abs() < 1e-8, "EPSG:{epsg}");
        }

        // UK OSGB36 (EPSG:27700) exact 7-param Helmert roundtrip (Houses of Parliament)
        let (uk_lon, uk_lat) = crs_to_wgs84(530_207.5677, 179_366.7896, 27700).unwrap();
        assert!((uk_lon - (-0.1256)).abs() < 0.002, "uk_lon={uk_lon}");
        assert!((uk_lat - 51.4983).abs() < 0.002, "uk_lat={uk_lat}");
        let (uk_e, uk_n) = wgs84_to_crs(uk_lon, uk_lat, 27700).unwrap();
        assert!((uk_e - 530_207.5677).abs() < 0.02, "uk_e={uk_e}");
        assert!((uk_n - 179_366.7896).abs() < 0.02, "uk_n={uk_n}");

        // Estonia L-EST97 (EPSG:3301) including swapped (N, E) axis tolerance
        let (ee_lon, ee_lat) = crs_to_wgs84(542_000.0, 6_589_000.0, 3301).unwrap();
        let (ee_lon_sw, ee_lat_sw) = crs_to_wgs84(6_589_000.0, 542_000.0, 3301).unwrap();
        assert!((ee_lon - ee_lon_sw).abs() < 1e-10 && (ee_lat - ee_lat_sw).abs() < 1e-10);

        // France RGF93 / Lambert-93 (EPSG:2154) — Eiffel Tower (2.2945E, 48.8584N)
        let (fr_e, fr_n) = wgs84_to_crs(2.2945, 48.8584, 2154).unwrap();
        assert!((fr_e - 648_237.0).abs() < 50.0, "fr_e={fr_e}");
        assert!((fr_n - 6_862_271.0).abs() < 50.0, "fr_n={fr_n}");
        let (fr_lon, fr_lat) = crs_to_wgs84(fr_e, fr_n, 2154).unwrap();
        assert!((fr_lon - 2.2945).abs() < 1e-8 && (fr_lat - 48.8584).abs() < 1e-8);

        // ETRS89 / LAEA Europe (EPSG:3035) — natural origin (10E, 52N) == (4321000, 3210000) & Brussels
        let (eu0_e, eu0_n) = wgs84_to_crs(10.0, 52.0, 3035).unwrap();
        assert!((eu0_e - 4_321_000.0).abs() < 1e-3, "eu0_e={eu0_e}");
        assert!((eu0_n - 3_210_000.0).abs() < 1e-3, "eu0_n={eu0_n}");
        let (eu_e, eu_n) = wgs84_to_crs(4.3517, 50.8503, 3035).unwrap();
        assert!((eu_e - 3_924_170.0).abs() < 2_000.0, "eu_e={eu_e}");
        assert!((eu_n - 3_097_435.0).abs() < 2_000.0, "eu_n={eu_n}");
        let (eu_lon, eu_lat) = crs_to_wgs84(eu_e, eu_n, 3035).unwrap();
        assert!((eu_lon - 4.3517).abs() < 1e-8 && (eu_lat - 50.8503).abs() < 1e-8);

        // Non-finite inputs & unsupported EPSG safety
        assert!(crs_to_wgs84(f64::NAN, 0.0, 4547).is_none());
        assert!(wgs84_to_crs(f64::INFINITY, 30.0, 4547).is_none());
        assert!(epsg_to_proj4(99999, None).is_none());
        let err = CadGeoMapper::from_inputs(&GeoMapperInputs {
            geodata: None,
            georss_fallback: None,
            wkt_definition: None,
            epsg_override: Some(99999),
            raw_cad_bbox: (0.0, 0.0, 100.0, 100.0),
            gcps: &[],
            insunits: 0,
        })
        .unwrap_err();
        assert!(err.starts_with("UnsupportedEPSG:"), "err={err}");
    }

    #[test]
    fn test_wkt1_and_wkt2_direct_projection_and_geodata_fallback() {
        // 1. Custom city WKT1 Transverse Mercator with NO EPSG code at all
        let custom_wkt1 = concat!(
            r#"PROJCS["Custom_City_TM_121E","#,
            r#"GEOGCS["GCS_WGS_1984",DATUM["D_WGS_1984","#,
            r#"SPHEROID["WGS_1984",6378137.0,298.257223563]],"#,
            r#"PRIMEM["Greenwich",0.0],UNIT["Degree",0.0174532925199433]],"#,
            r#"PROJECTION["Transverse_Mercator"],"#,
            r#"PARAMETER["False_Easting",300000.0],"#,
            r#"PARAMETER["False_Northing",0.0],"#,
            r#"PARAMETER["Central_Meridian",121.25],"#,
            r#"PARAMETER["Scale_Factor",1.0],"#,
            r#"PARAMETER["Latitude_Of_Origin",0.0],"#,
            r#"UNIT["Meter",1.0]]"#,
        );
        let proj1 = CrsProjector::from_wkt(custom_wkt1, None).expect("parse custom WKT1");
        let (x1, y1) = proj1.from_wgs84(121.4737, 31.2304).unwrap();
        let (lon1, lat1) = proj1.to_wgs84(x1, y1).unwrap();
        assert!((lon1 - 121.4737).abs() < 1e-8 && (lat1 - 31.2304).abs() < 1e-8);
        // Central meridian at (300000, 0) must map to (121.25, 0)
        let (cm_lon, cm_lat) = proj1.to_wgs84(300_000.0, 0.0).unwrap();
        assert!((cm_lon - 121.25).abs() < 1e-9 && cm_lat.abs() < 1e-9);

        // 2. WKT2 (2019) custom LCC projection without EPSG code (or rare EPSG not in table)
        let custom_wkt2 = concat!(
            r#"PROJCRS["NAD83 / Massachusetts Mainland","#,
            r#"BASEGEOGCRS["NAD83","#,
            r#"DATUM["North American Datum 1983","#,
            r#"ELLIPSOID["GRS 1980",6378137,298.257222101,LENGTHUNIT["metre",1]]],"#,
            r#"PRIMEM["Greenwich",0,ANGLEUNIT["degree",0.0174532925199433]]],"#,
            r#"CONVERSION["SPCS83 Massachusetts Mainland zone","#,
            r#"METHOD["Lambert Conic Conformal (2SP)",ID["EPSG",9802]],"#,
            r#"PARAMETER["Latitude of false origin",41,ANGLEUNIT["degree",0.0174532925199433]],"#,
            r#"PARAMETER["Longitude of false origin",-71.5,ANGLEUNIT["degree",0.0174532925199433]],"#,
            r#"PARAMETER["Latitude of 1st standard parallel",42.68333333333333,ANGLEUNIT["degree",0.0174532925199433]],"#,
            r#"PARAMETER["Latitude of 2nd standard parallel",41.71666666666667,ANGLEUNIT["degree",0.0174532925199433]],"#,
            r#"PARAMETER["Easting at false origin",200000,LENGTHUNIT["metre",1]],"#,
            r#"PARAMETER["Northing at false origin",750000,LENGTHUNIT["metre",1]]],"#,
            r#"CS[Cartesian,2],"#,
            r#"AXIS["easting (X)",east,ORDER[1],LENGTHUNIT["metre",1]],"#,
            r#"AXIS["northing (Y)",north,ORDER[2],LENGTHUNIT["metre",1]],"#,
            r#"ID["EPSG",26986]]"#,
        );
        let proj2 = CrsProjector::from_wkt(custom_wkt2, Some(26986)).expect("parse WKT2");
        // Boston (-71.0589, 42.3601)
        let (x2, y2) = proj2.from_wgs84(-71.0589, 42.3601).unwrap();
        let (lon2, lat2) = proj2.to_wgs84(x2, y2).unwrap();
        assert!((lon2 - (-71.0589)).abs() < 1e-8 && (lat2 - 42.3601).abs() < 1e-8);

        // 3. End-to-end CadGeoMapper with GEODATA carrying custom WKT1 (no EPSG) -> geodata_wkt
        let dxf = format!(
            "  0\nSECTION\n  2\nOBJECTS\n  0\nGEODATA\n 90\n3\n 70\n2\n 10\n0.0\n 20\n0.0\n 30\n0.0\n 11\n{x1:.6}\n 21\n{y1:.6}\n 31\n0.0\n 40\n1.0\n 12\n0.0\n 22\n1.0\n301\n{custom_wkt1}\n  0\nENDSEC\n"
        );
        let raw = scan_dxf_geodata_reader(Cursor::new(dxf)).unwrap();
        let wkt_cand = extract_wkt_candidate(&raw.definition, &raw.wkt_304, &raw.datum_303);
        let info = parse_geodata(&raw, "dxf_raw_scan").info;
        assert_eq!(info.epsg, None);
        let mapper = CadGeoMapper::from_inputs(&GeoMapperInputs {
            geodata: Some(&info),
            georss_fallback: None,
            wkt_definition: wkt_cand.as_deref(),
            epsg_override: None,
            raw_cad_bbox: (-50.0, -50.0, 50.0, 50.0),
            gcps: &[],
            insunits: 6,
        })
        .unwrap()
        .expect("custom WKT1 must produce a CadGeoMapper");
        assert_eq!(mapper.epsg_source, "geodata_wkt");
        let (got_lon, got_lat) = mapper.cad_to_wgs84(0.0, 0.0);
        assert!((got_lon - 121.4737).abs() < 1e-6, "got_lon={got_lon}");
        assert!((got_lat - 31.2304).abs() < 1e-6, "got_lat={got_lat}");
        let (mx, my) = mapper.cad_to_mercator(25.0, -15.0);
        let (back_x, back_y) = mapper.mercator_to_cad(mx, my);
        assert!((back_x - 25.0).abs() < 1e-3 && (back_y - (-15.0)).abs() < 1e-3);

        // 4. Rare EPSG (26986 not in epsg_to_proj4) in WKT2 falls back to geodata_wkt while preserving epsg=Some(26986)
        let raw2 = RawGeoFields {
            definition: custom_wkt2.to_string(),
            reference_point: [x2, y2, 0.0],
            north_direction: [0.0, 1.0],
            scale_factor: 1.0,
            ..Default::default()
        };
        let wkt_cand2 = extract_wkt_candidate(&raw2.definition, &raw2.wkt_304, &raw2.datum_303);
        let info2 = parse_geodata(&raw2, "dxf_raw_scan").info;
        assert_eq!(info2.epsg, Some(26986));
        assert!(epsg_to_proj4(26986, None).is_none());
        let mapper2 = CadGeoMapper::from_inputs(&GeoMapperInputs {
            geodata: Some(&info2),
            georss_fallback: None,
            wkt_definition: wkt_cand2.as_deref(),
            epsg_override: None,
            raw_cad_bbox: (-10.0, -10.0, 10.0, 10.0),
            gcps: &[],
            insunits: 6,
        })
        .unwrap()
        .expect("WKT2 rare EPSG fallback must succeed");
        assert_eq!(mapper2.epsg, Some(26986));
        assert_eq!(mapper2.epsg_source, "geodata_wkt");
        let (got_lon2, got_lat2) = mapper2.cad_to_wgs84(0.0, 0.0);
        assert!((got_lon2 - (-71.0589)).abs() < 1e-6 && (got_lat2 - 42.3601).abs() < 1e-6);
    }

    fn override_mapper(
        epsg: u32,
        raw_cad_bbox: (f64, f64, f64, f64),
        geodata: Option<&GeoDataInfo>,
    ) -> Result<Option<CadGeoMapper>, String> {
        CadGeoMapper::from_inputs(&GeoMapperInputs {
            geodata,
            georss_fallback: None,
            wkt_definition: None,
            epsg_override: Some(epsg),
            raw_cad_bbox,
            gcps: &[],
            insunits: 6,
        })
    }

    fn geodata_at(epsg: Option<u32>, reference: [f64; 2], is_geographic_deg: bool) -> GeoDataInfo {
        GeoDataInfo {
            epsg,
            crs_name: None,
            crs_xml_snippet: None,
            design_point: [0.0, 0.0, 0.0],
            reference_point: [reference[0], reference[1], 0.0],
            north_direction: [0.0, 1.0],
            scale_factor: 1.0,
            is_geographic_deg,
            source: "test",
        }
    }

    /// #1773 case A: one stray `(0,0)-(10,0)` line must not strip the zone prefix from a
    /// zone-prefixed CGCS2000 site; the mixed extent fails closed instead of publishing metres.
    #[test]
    fn stray_origin_line_keeps_gk_zone_prefix_and_fails_closed() {
        let bbox = (0.0, 0.0, 38_500_100.0, 2_500_100.0);
        let err = override_mapper(4526, bbox, None).unwrap_err();
        assert!(err.starts_with("InvalidArgs:") && err.contains("EPSG:4526"), "{err}");
        // The site alone keeps its zone prefix and projects.
        let site = (38_500_000.0, 2_500_000.0, 38_500_100.0, 2_500_100.0);
        let m = override_mapper(4526, site, None).unwrap().expect("EPSG:4526 mapper");
        assert_eq!(m.extent_projection_error(site), None);
        let (lon, lat) = m.cad_to_wgs84(38_500_050.0, 2_500_050.0);
        assert!((lon - 114.0).abs() < 0.01, "site lon {lon}");
        assert!((22.0..23.0).contains(&lat), "site lat {lat}");
        let (lon0, lat0) = m.cad_to_wgs84(0.0, 0.0);
        assert!(lon0.is_nan() && lat0.is_nan(), "origin leaked as ({lon0}, {lat0})");
    }

    /// #1773 review: the reverse direction. A far stray line must not impose a zone prefix on a
    /// plain-easting site, nor another zone's prefix on a prefixed site (which can still land
    /// inside the WGS84 domain, so the extent check alone would not catch the shifted site).
    #[test]
    fn far_stray_line_cannot_impose_gk_zone_prefix_on_site() {
        // Zone-prefixed EPSG, plain-easting site + stray line at a prefixed easting.
        let err = override_mapper(4526, (500_000.0, 2_500_000.0, 38_500_100.0, 2_500_100.0), None)
            .unwrap_err();
        assert!(err.starts_with("InvalidArgs:") && err.contains("EPSG:4526"), "{err}");
        // CM-named EPSG (prefix read from the easting), prefixed site + stray line two zones east.
        let err =
            override_mapper(4547, (38_500_000.0, 2_500_000.0, 40_000_000.0, 2_500_100.0), None)
                .unwrap_err();
        assert!(err.starts_with("InvalidArgs:") && err.contains("EPSG:4547"), "{err}");
        // Homogeneous extents keep working in both conventions.
        for site in [
            (500_000.0, 2_500_000.0, 500_100.0, 2_500_100.0),
            (38_500_000.0, 2_500_000.0, 38_500_100.0, 2_500_100.0),
        ] {
            let m = override_mapper(4547, site, None).unwrap().expect("EPSG:4547 mapper");
            assert_eq!(m.extent_projection_error(site), None, "{site:?}");
            let (lon, lat) = m.cad_to_wgs84(site.0, site.1);
            assert!((lon - 114.0).abs() < 0.01 && (22.0..23.0).contains(&lat), "({lon}, {lat})");
        }
        // Local drawings near the origin and non-GK CRSs are unaffected by the easting check.
        assert!(override_mapper(4526, (0.0, 0.0, 100.0, 100.0), None).unwrap().is_some());
        assert!(override_mapper(32650, (0.0, 0.0, 50_000_100.0, 100.0), None).unwrap().is_some());
    }

    /// #1773 case B: out-of-domain metres never come back as `(lon, lat)`.
    #[test]
    fn out_of_domain_metres_are_never_published_as_degrees() {
        let bbox = (50_000_000.0, 50_000_000.0, 50_000_100.0, 50_000_100.0);
        let m = override_mapper(32650, bbox, None).unwrap().expect("EPSG:32650 mapper");
        let (lon, lat) = m.cad_to_wgs84(50_000_000.0, 50_000_000.0);
        assert!(lon.is_nan() && lat.is_nan(), "leaked ({lon}, {lat})");
        let (mlon, mlat) = m.cad_to_mercator(50_000_000.0, 50_000_000.0);
        assert!(!mlon.is_finite() || !mlat.is_finite(), "mercator leaked ({mlon}, {mlat})");
        let err = m.extent_projection_error(bbox).expect("out-of-domain extent must fail closed");
        assert!(err.starts_with("InvalidArgs:"), "{err}");
        // A real UTM 50N site is unaffected.
        let ok = (440_000.0, 4_420_000.0, 440_100.0, 4_420_100.0);
        let m = override_mapper(32650, ok, None).unwrap().expect("mapper");
        assert_eq!(m.extent_projection_error(ok), None);
        let (lon, lat) = m.cad_to_wgs84(440_000.0, 4_420_000.0);
        assert!(is_valid_lonlat(lon, lat) && (110.0..120.0).contains(&lon), "({lon}, {lat})");
    }

    /// #1773 case C: a geographic --epsg cannot reinterpret a projected AcDbGeoData reference
    /// point as degrees, and a projected --epsg cannot take a degree reference point.
    #[test]
    fn epsg_override_must_match_geodata_reference_family() {
        let bbox = (0.0, 0.0, 100.0, 100.0);
        let projected = geodata_at(Some(4547), [500_000.0, 2_500_000.0], false);
        let err = override_mapper(4326, bbox, Some(&projected)).unwrap_err();
        assert!(err.starts_with("InvalidArgs:") && err.contains("--epsg 4326"), "{err}");

        let geographic = geodata_at(Some(4490), [114.0, 22.6], true);
        let err = override_mapper(4547, bbox, Some(&geographic)).unwrap_err();
        assert!(err.starts_with("InvalidArgs:") && err.contains("--epsg 4547"), "{err}");

        // Matching families keep working: degree reference under a geographic override…
        let deg_ref = geodata_at(None, [116.0, 40.0], false);
        let m = override_mapper(4326, bbox, Some(&deg_ref)).unwrap().expect("mapper");
        assert_eq!(m.extent_projection_error(bbox), None);
        let (lon, lat) = m.cad_to_wgs84(0.0, 0.0);
        assert!((lon - 116.0).abs() < 1e-9 && (lat - 40.0).abs() < 1e-9, "({lon}, {lat})");
        // …and a projected reference under its projected override.
        let m = override_mapper(4547, bbox, Some(&projected)).unwrap().expect("mapper");
        assert_eq!(m.extent_projection_error(bbox), None);
        let (lon, lat) = m.cad_to_wgs84(0.0, 0.0);
        assert!((lon - 114.0).abs() < 1e-6 && (22.0..23.0).contains(&lat), "({lon}, {lat})");
    }

    /// #1773 review: a projected reference point with small values (a local grid such as
    /// (100, 50)) looks like degrees, so the declared CRS decides the family too.
    #[test]
    fn epsg_override_family_uses_declared_geodata_crs() {
        let bbox = (0.0, 0.0, 100.0, 100.0);
        let local_grid = geodata_at(Some(4547), [100.0, 50.0], false);
        let err = override_mapper(4326, bbox, Some(&local_grid)).unwrap_err();
        assert!(err.starts_with("InvalidArgs:") && err.contains("--epsg 4326"), "{err}");
        let declared_deg = geodata_at(Some(4490), [114.0, 22.6], false);
        let err = override_mapper(4547, bbox, Some(&declared_deg)).unwrap_err();
        assert!(err.starts_with("InvalidArgs:") && err.contains("--epsg 4547"), "{err}");
        // A declared geographic CRS with degree values still takes a geographic override.
        let ok = geodata_at(Some(4490), [114.0, 22.6], true);
        assert!(override_mapper(4326, bbox, Some(&ok)).unwrap().is_some());
    }

    fn pad_like_tiles(b: (f64, f64, f64, f64)) -> (f64, f64, f64, f64) {
        let (bw, bh) = ((b.2 - b.0).abs(), (b.3 - b.1).abs());
        let max_d = bw.max(bh).max(1e-9);
        let (px, py) = ((bw * 0.02).max(max_d * 0.005), (bh * 0.02).max(max_d * 0.005));
        (b.0 - px, b.1 - py, b.2 + px, b.3 + py)
    }

    /// #1773 review: world-wide, polar and antimeridian drawings under a degree --epsg are
    /// validated on their own extent; the display padding is published clamped to the domain.
    #[test]
    fn world_extent_in_degree_crs_validates_unpadded_and_clamps_published_bounds() {
        // (epsg, extent, whether the west/south padding also crosses the domain edge)
        for (epsg, extent, sw_clamped) in [
            (4326, (-180.0, -90.0, 180.0, 90.0), true),
            (4490, (-180.0, -90.0, 180.0, 90.0), true),
            (4326, (170.0, 80.0, 180.0, 90.0), false),
        ] {
            let m = override_mapper(epsg, extent, None).unwrap().expect("degree mapper");
            let padded = pad_like_tiles(extent);
            assert_eq!(m.extent_projection_error(extent), None, "{epsg} {extent:?}");
            assert!(m.extent_projection_error(padded).is_some(), "padding must leave the domain");
            let b = m.publish_bbox_wgs84(padded, extent);
            assert!((b.2 - 180.0).abs() < 1e-9 && (b.3 - 90.0).abs() < 1e-9, "{b:?}");
            if sw_clamped {
                assert!((b.0 + 180.0).abs() < 1e-9 && (b.1 + 90.0).abs() < 1e-9, "{b:?}");
            } else {
                assert!(b.0 < extent.0 && b.1 < extent.1, "west/south padding kept: {b:?}");
            }
            let mb = m.publish_bbox_mercator(padded, extent);
            assert!([mb.0, mb.1, mb.2, mb.3].iter().all(|v| v.is_finite()), "{mb:?}");
            assert!(mb.2 <= EARTH_RADIUS_M * PI + 1e-6, "{mb:?}");
        }
    }

    /// #1773 review: a low-zoom tile whose centre lies far outside the CRS's domain still gets a
    /// finite scale/rotation taken at the drawing, not 1e-9 / NaN.
    #[test]
    fn tile_linearisation_clamps_out_of_domain_tile_centre_into_extent() {
        let site = (440_000.0, 4_420_000.0, 440_100.0, 4_420_100.0);
        let m = override_mapper(32650, site, None).unwrap().expect("EPSG:32650 mapper");
        let merc = m.publish_bbox_mercator(pad_like_tiles(site), site);
        let world = tile_bounds_mercator(0, 0, 0);
        let m_scale = 256.0 / (world.2 - world.0).abs();
        let (ppu, rot) = m.tile_linearisation(world, m_scale, site, merc);
        assert!(ppu.is_finite() && ppu > 1e-9 && rot.is_finite(), "({ppu}, {rot})");
        let (ppu_site, rot_site) = m.tile_linearisation(merc, m_scale, site, merc);
        assert!((ppu / ppu_site - 1.0).abs() < 1e-2, "{ppu} vs {ppu_site}");
        assert!((rot - rot_site).abs() < 1e-2, "{rot} vs {rot_site}");
        // A centre on the far side of the globe: mercator_to_cad alone is unusable there.
        let far = (-1.0e6, -1.0e6, 1.0e6, 1.0e6);
        let (ppu_far, rot_far) = m.tile_linearisation(far, m_scale, site, merc);
        assert!((ppu_far / ppu_site - 1.0).abs() < 1e-2 && rot_far.is_finite());
    }
}
