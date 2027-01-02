//! Native Web UI property, layer-table, R-tree spatial pick, and binary snap adapters.
//!
//! Operates strictly within L2 `cad-scene-ir` on `CachedCadDoc` and `NormalizedScene` without any
//! upstream renderer, domain, or server dependencies.

use std::collections::BTreeMap;
use std::f64::consts::TAU;
use std::sync::Arc;

#[path = "pick_binary.rs"]
mod pick_binary;

use acadrust::entities::AttributeEntity;
use acadrust::types::{Color, LineWeight, Vector3};
use acadrust::{CadDocument, DxfVersion, EntityType};
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::Serialize;

use super::mat2d::build_poly_curve_segments;
use super::spatial::Geometry;
use super::units_fonts::DrawingUnits;
use super::{
    projected_circle_radius, BlockInstanceRow, NormalizedScene, PolyCurveSeg, SceneEntity,
    SceneMat2D,
};
use crate::curves::ArcStepPolicy;
use crate::entity_geom::polyline::ocs_plane_matrix;
use crate::transform::ProjectedArc;
use crate::{CadError, CachedCadDoc};

const SNAP_BINARY_MAGIC: [u8; 4] = *b"SNAP";
const SNAP_BINARY_VERSION: u32 = 1;
const SNAP_HEADER_BYTES: usize = 32;
const SNAP_OBJECT_RECORD_BYTES: usize = 8;

/// Serializable dimension style entry aligned with Web UI `DimStyle`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WebDimStyleInfo {
    pub name: String,
    pub height: f64,
    pub decimals: i16,
    pub comma: bool,
    /// `DIMTIH`: the text stays level instead of turning with its line. Left out when off, as `isLevel?: true` on the page.
    #[serde(rename = "isLevel", skip_serializing_if = "std::ops::Not::not")]
    pub is_level: bool,
}

/// Editable non-constant block attribute field aligned with Web UI `BlockText`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WebBlockField { pub tag: String, pub value: String }

/// Sparse per-entity explicit color (`index` 0..=255 or `"#rrggbb"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum WebOwnColor { Index(u16), Rgb(String) }

/// Sparse per-entity overrides aligned with Web UI `Own` (`ByLayer` fields omitted).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WebOwnProperties {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<WebOwnColor>,
    #[serde(rename = "lineType", skip_serializing_if = "Option::is_none")]
    pub line_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weight: Option<i16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub styled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fields: Option<Vec<WebBlockField>>,
}

impl WebOwnProperties {
    fn is_empty(&self) -> bool {
        self.color.is_none() && self.line_type.is_none() && self.weight.is_none()
            && self.text.is_none() && self.styled.is_none() && self.fields.is_none()
    }
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// Sheet-wide metadata and sparse per-handle overrides aligned with Web UI `Properties`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WebSheetProperties {
    #[serde(rename = "showWeights")]
    pub show_weights: bool,
    #[serde(rename = "inchPatterns", skip_serializing_if = "is_false")]
    pub inch_patterns: bool,
    #[serde(rename = "lineTypes")]
    pub line_types: Vec<String>,
    #[serde(rename = "dimStyles")]
    pub dim_styles: Vec<WebDimStyleInfo>,
    #[serde(rename = "dimStyle")]
    pub dim_style: String,
    pub own: BTreeMap<String, WebOwnProperties>,
}

/// Layer summary aligned with Web UI `LayerInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WebLayerInfo { pub name: String, pub color: u8, pub hidden: bool }

/// Individual leaf geometry part inside a selectable Web UI object (`Part`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WebPartDto { pub etype: String, pub layer: String, pub bbox: [f64; 4], pub points: Vec<[f64; 2]>, pub closed: bool }

/// Top-level selectable Web UI object (`Entity`, grouping exploded block parts by root `INSERT`
/// within the same viewport/space so distinct PaperSpace viewports never merge into one box).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WebEntityDto {
    pub handle_hex: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
    pub etype: String,
    pub layer: String,
    pub bbox: [f64; 4],
    pub text: Option<String>,
    pub length: f64,
    pub area: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block: Option<String>,
    pub parts: Vec<WebPartDto>,
}

/// Response payload for `/at` and `/objects` queries.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WebObjectsResult { pub units: DrawingUnits, pub entities: Vec<WebEntityDto>, pub truncated: bool }

/// Zero-clone borrowed response payload for HTTP `/at` and `/objects` serialization.
#[derive(Debug, Serialize)]
pub struct WebObjectsRefResult<'a> { pub units: &'a DrawingUnits, pub entities: Vec<&'a WebEntityDto>, pub truncated: bool }

fn is_web_linework_etype(etype: &str) -> bool {
    matches!(etype, "LINE" | "LWPOLYLINE" | "POLYLINE" | "ARC" | "CIRCLE" | "ELLIPSE" | "SPLINE")
}

/// Snap owner metadata aligned with `SnapGeometry['objects'][number]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WebSnapObject { pub handle_hex: String, pub etype: String, pub closed: bool }

/// Native straight segment or circular arc edge aligned with `SnapGeometry['edges'][number]`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum WebSnapEdge {
    Segment { a: [f64; 2], b: [f64; 2], layer: u32, owner: u32 },
    Arc { center: [f64; 2], radius: f64, start: f64, sweep: f64, layer: u32, owner: u32 },
}

/// Endpoint of a spline or elliptical arc aligned with `SnapGeometry['ends'][number]`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WebSnapEnd { pub at: [f64; 2], pub layer: u32, pub owner: u32 }

/// JSON wire representation aligned with `/snap` `SnapGeometry`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WebSnapJson {
    pub layers: Vec<String>,
    pub objects: Vec<WebSnapObject>,
    pub edges: Vec<WebSnapEdge>,
    pub ends: Vec<WebSnapEnd>,
}

/// Spatial index and pre-encoded columnar pick/snap buffers for a normalized drawing sheet.
/// Holds only compact binary buffers, an RTC `f32` R-tree, and a sorted `u64` handle table
/// (no duplicated `WebEntityDto` or intermediate snap vectors), tracked by `memory_budget`.
#[derive(Debug)]
pub struct WebSheetIndex {
    units: DrawingUnits,
    rtc_origin: [f64; 2],
    entity_count: u32,
    part_rtree: RTree<GeomWithData<Rectangle<[f32; 2]>, u32>>,
    handle_lut: Box<[(u64, u32)]>,
    non_hex_handles: FxHashMap<Box<str>, u32>,
    snap_binary: Arc<[u8]>,
    pick_binary: Arc<[u8]>,
    _mem_lease: cad_runtime::memory_budget::Lease,
}

fn parse_canonical_hex_handle(s: &str) -> Option<u64> {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > 16 || (bytes.len() > 1 && bytes[0] == b'0') {
        return None;
    }
    if !bytes.iter().all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(b)) {
        return None;
    }
    u64::from_str_radix(s, 16).ok()
}

fn conservative_rtc_rect(bbox: [f64; 4], rtc_origin: [f64; 2]) -> Rectangle<[f32; 2]> {
    let lo_x = pick_binary::f32_down(bbox[0].min(bbox[2]) - rtc_origin[0]);
    let lo_y = pick_binary::f32_down(bbox[1].min(bbox[3]) - rtc_origin[1]);
    let hi_x = pick_binary::f32_up(bbox[0].max(bbox[2]) - rtc_origin[0]);
    let hi_y = pick_binary::f32_up(bbox[1].max(bbox[3]) - rtc_origin[1]);
    Rectangle::from_corners([lo_x, lo_y], [hi_x, hi_y])
}

impl WebSheetIndex {
    /// Drawing units resolved for this sheet.
    pub fn units(&self) -> &DrawingUnits { &self.units }
    /// Total grouped top-level objects indexed in this sheet.
    pub fn entity_count(&self) -> usize { self.entity_count as usize }
    /// Pre-encoded `SnapBinaryV1` little-endian payload.
    pub fn snap_binary(&self) -> &[u8] { &self.snap_binary }
    /// Zero-copy shared handle to the pre-encoded `SnapBinaryV1` buffer.
    pub fn snap_binary_shared(&self) -> Arc<[u8]> { Arc::clone(&self.snap_binary) }
    /// Pre-encoded `PickBinaryV1` (`CPCK` v1) little-endian payload.
    pub fn pick_binary(&self) -> Result<&[u8], CadError> { Ok(&self.pick_binary) }
    /// Zero-copy shared handle to the pre-encoded `PickBinaryV1` buffer.
    pub fn pick_binary_shared(&self) -> Result<Arc<[u8]>, CadError> { Ok(Arc::clone(&self.pick_binary)) }
    /// Decode the cold `/snap` JSON view from the lossless `f64` `SnapBinaryV1` buffer.
    pub fn to_snap_json(&self) -> Result<WebSnapJson, CadError> {
        decode_snap_binary_v1(&self.snap_binary)
    }

    fn lookup_handle(&self, handle: &str) -> Option<usize> {
        if let Some(val) = parse_canonical_hex_handle(handle) {
            if let Ok(pos) = self.handle_lut.binary_search_by_key(&val, |&(h, _)| h) {
                return Some(self.handle_lut[pos].1 as usize);
            }
            return None;
        }
        self.non_hex_handles.get(handle).map(|&idx| idx as usize)
    }

    /// Query grouped objects whose part bounding boxes intersect `bbox`, capping at `limit`.
    pub fn query_at(&self, bbox: [f64; 4], limit: usize) -> Result<WebObjectsResult, CadError> {
        self.query_at_with_mode(bbox, limit, false)
    }

    /// Spatial pick decoding only matched entities from `pick_binary` (O(hits), zero permanent DTO RAM).
    pub fn query_at_with_mode(&self, bbox: [f64; 4], limit: usize, inside_only: bool) -> Result<WebObjectsResult, CadError> {
        if !bbox.iter().all(|v| v.is_finite()) {
            return Err(CadError::invalid_args("query bbox must contain finite coordinates"));
        }
        let n = cad_kernel::geom2d::normalize_bbox(bbox);
        let qrect = conservative_rtc_rect(n, self.rtc_origin);
        let env = AABB::from_corners(qrect.lower(), qrect.upper());
        let (mut seen, mut hit_indices, mut truncated) = (FxHashSet::default(), Vec::new(), false);
        for entry in self.part_rtree.locate_in_envelope_intersecting(env) {
            let idx = entry.data as usize;
            if !seen.insert(idx) { continue; }
            if !pick_binary::pick_entity_parts_match_bbox(&self.pick_binary, idx, n, inside_only)? {
                continue;
            }
            if hit_indices.len() == limit { truncated = true; break; }
            hit_indices.push(idx);
        }
        hit_indices.sort_unstable();
        let mut entities = Vec::with_capacity(hit_indices.len());
        for idx in hit_indices {
            entities.push(pick_binary::decode_pick_entity_v1(&self.pick_binary, idx)?);
        }
        Ok(WebObjectsResult { units: self.units.clone(), entities, truncated })
    }

    /// Look up grouped objects by handle in requested order, skipping missing handles.
    pub fn query_handles(&self, handles: &[String]) -> Result<WebObjectsResult, CadError> {
        let mut entities = Vec::new();
        for h in handles {
            if let Some(idx) = self.lookup_handle(h) {
                entities.push(pick_binary::decode_pick_entity_v1(&self.pick_binary, idx)?);
            }
        }
        Ok(WebObjectsResult { units: self.units.clone(), entities, truncated: false })
    }
}

/// Decode CAD `\U+XXXX` Unicode escape sequences (including UTF-16 surrogate pairs).
pub fn decode_u_plus_escapes(raw: &str) -> String {
    if !raw.contains("\\U+") && !raw.contains("\\u+") { return raw.to_owned(); }
    let (bytes, mut out, mut i) = (raw.as_bytes(), String::with_capacity(raw.len()), 0);
    while i < bytes.len() {
        if let Some((code, next_i)) = parse_u_plus_at(bytes, i) {
            if (0xD800..=0xDBFF).contains(&code) {
                if let Some((low, after)) = parse_u_plus_at(bytes, next_i).filter(|&(l, _)| (0xDC00..=0xDFFF).contains(&l)) {
                    let cp = 0x10000 + ((u32::from(code) - 0xD800) << 10) + (u32::from(low) - 0xDC00);
                    if let Some(ch) = char::from_u32(cp) { out.push(ch); i = after; continue; }
                }
            }
            if !(0xD800..=0xDFFF).contains(&code) {
                if let Some(ch) = char::from_u32(u32::from(code)) { out.push(ch); i = next_i; continue; }
            }
        }
        let Some(ch) = raw[i..].chars().next() else { break };
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn parse_u_plus_at(bytes: &[u8], idx: usize) -> Option<(u16, usize)> {
    if idx + 7 > bytes.len() || bytes[idx] != b'\\' || bytes[idx + 2] != b'+' || !matches!(bytes[idx + 1], b'U' | b'u') {
        return None;
    }
    Some((u16::from_str_radix(std::str::from_utf8(&bytes[idx + 3..idx + 7]).ok()?, 16).ok()?, idx + 7))
}

/// Convert `MTEXT` raw text to editable plain text if it has no inline styling codes.
///
/// `\U+XXXX` is read as a token of the MTEXT, in the same scan as `\\`: the character it stands
/// for is text (`\U+005CP` is a backslash and a `P`), and the `U+XXXX` after an escaped backslash
/// is text too (`C:\\U+0041` is `C:\U+0041`, #1032).
pub fn plain_editable_mtext(raw: &str) -> Option<String> {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        i += 1;
        match ch {
            '\\' => {
                let escape = cad_kernel::mtext::decode_mtext_unicode_escape_at(&chars[i - 1..]);
                if let Some((decoded, used)) = escape {
                    match decoded {
                        '\r' => {}
                        '\t' => out.push(' '),
                        c if c.is_control() && c != '\n' => return None,
                        c => out.push(c),
                    }
                    i += used - 1;
                    continue;
                }
                match chars.get(i).copied() {
                    Some('P') => out.push('\n'),
                    Some('~') => out.push('\u{00A0}'),
                    Some(c @ ('\\' | '{' | '}')) => out.push(c),
                    _ => return None,
                }
                i += 1;
            }
            '{' | '}' => return None,
            '^' => match chars.get(i).copied() {
                Some('J') => { i += 1; out.push('\n'); }
                Some('M') => { i += 1; }
                Some('I') => { i += 1; out.push(' '); }
                Some(' ') => { i += 1; out.push('^'); }
                _ => out.push('^'),
            },
            '\r' => {}
            '\t' => out.push(' '),
            c if c.is_control() && c != '\n' => return None,
            c => out.push(c),
        }
    }
    Some(out)
}

/// Extract sheet-wide properties and sparse entity overrides for the resolved `layout`.
pub fn extract_web_sheet_properties(cached: &CachedCadDoc, layout: &str) -> Result<WebSheetProperties, CadError> {
    extract_web_sheet_properties_filtered(cached, layout, None)
}

/// Extract sheet-wide header metadata and optionally filter `own` overrides to `handles`.
///
/// Passing `Some(&[])` returns header metadata without scanning layout entities.
pub fn extract_web_sheet_properties_filtered(
    cached: &CachedCadDoc,
    layout: &str,
    handles: Option<&[String]>,
) -> Result<WebSheetProperties, CadError> {
    let doc = cached.doc.as_ref();
    let mut own = BTreeMap::new();
    let wanted: Option<FxHashSet<u64>> = handles.map(|list| {
        list.iter()
            .filter_map(|h| {
                let s = h.trim();
                let hex = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s);
                u64::from_str_radix(hex, 16).ok()
            })
            .collect()
    });
    let skip_scan = wanted.as_ref().is_some_and(FxHashSet::is_empty);
    if !skip_scan {
        let (_name, _br_h, ents, _summaries) =
            crate::geometry_core::resolve_active_layout(doc, layout, cached.layer_states())
                .map_err(|e| CadError::from_message(&e))?;
        for entity in ents {
            if matches!(entity, EntityType::Block(_) | EntityType::BlockEnd(_) | EntityType::Seqend(_) | EntityType::AttributeEntity(_)) {
                continue;
            }
            let h_val = entity.common().handle.value();
            if let Some(filter) = &wanted {
                if !filter.contains(&h_val) { continue; }
            }
            if let Some(props) = extract_entity_own_properties(doc, entity) {
                own.insert(format!("{h_val:X}"), props);
            }
        }
    }
    Ok(WebSheetProperties {
        show_weights: doc.header.lineweight_display,
        inch_patterns: doc.header.measurement == 0,
        line_types: collect_canonical_line_types(doc),
        dim_styles: collect_dim_styles(doc),
        dim_style: doc.header.current_dimstyle_name.clone(),
        own,
    })
}

/// Return `true` when raw `*Model_Space` contains at least one non-marker entity,
/// allowing callers to detect `unseen: true` in memory when Model SVG is empty due to
/// hidden layers, missing XREFs, or unsupported entity types.
pub fn raw_model_has_entities(doc: &CadDocument) -> bool {
    let is_model_candidate = |e: &EntityType| {
        !matches!(
            e,
            EntityType::Block(_)
                | EntityType::BlockEnd(_)
                | EntityType::Seqend(_)
                | EntityType::AttributeEntity(_)
        )
    };
    if doc.model_space_entities().any(is_model_candidate) {
        return true;
    }
    let Some(ms) = doc.block_records.get("*Model_Space") else {
        return false;
    };
    !ms.handle.is_null()
        && doc
            .entities()
            .any(|e| e.common().owner_handle == ms.handle && is_model_candidate(e))
}

fn collect_canonical_line_types(doc: &CadDocument) -> Vec<String> {
    let (mut seen, mut out) = (FxHashSet::default(), Vec::with_capacity(doc.line_types.len()));
    for lt in doc.line_types.iter().filter(|l| !l.name.is_empty()) {
        let canon = canonical_linetype_name(doc, &lt.name);
        if seen.insert(canon.to_ascii_lowercase()) { out.push(canon); }
    }
    out
}

fn canonical_linetype_name(doc: &CadDocument, name: &str) -> String {
    if name.eq_ignore_ascii_case("bylayer") { return "ByLayer".to_owned(); }
    if name.eq_ignore_ascii_case("byblock") { return "ByBlock".to_owned(); }
    doc.line_types.get(name).map_or_else(|| name.to_owned(), |lt| lt.name.clone())
}

fn collect_dim_styles(doc: &CadDocument) -> Vec<WebDimStyleInfo> {
    doc.dim_styles.iter().filter_map(|ds| {
        let scale = if ds.dimscale.is_finite() && ds.dimscale != 0.0 { ds.dimscale.abs() } else { 1.0 };
        let height = ds.dimtxt * scale;
        (!ds.name.is_empty() && height.is_finite() && height > 0.0).then(|| WebDimStyleInfo {
            name: ds.name.clone(), height, decimals: ds.dimdec.clamp(0, 8), comma: ds.dimdsep == i16::from(b','),
            is_level: ds.dimtih,
        })
    }).collect()
}

fn extract_entity_own_properties(doc: &CadDocument, entity: &EntityType) -> Option<WebOwnProperties> {
    let common = entity.common();
    let color = match common.color {
        Color::ByLayer | Color::None => None,
        Color::ByBlock | Color::Index(0) => Some(WebOwnColor::Index(0)),
        Color::Index(idx) => Some(WebOwnColor::Index(u16::from(idx))),
        Color::Rgb { r, g, b } => Some(WebOwnColor::Rgb(format!("#{r:02x}{g:02x}{b:02x}"))),
    };
    let line_type = (!common.linetype.is_empty() && !common.linetype.eq_ignore_ascii_case("bylayer"))
        .then(|| canonical_linetype_name(doc, &common.linetype));
    let weight = if doc.version <= DxfVersion::AC1014 { None } else {
        match common.line_weight {
            LineWeight::ByLayer => None,
            LineWeight::ByBlock => Some(-2),
            LineWeight::Default => Some(-3),
            LineWeight::Value(v) => Some(v),
        }
    };
    let (text, styled) = match entity {
        EntityType::Text(t) => (Some(decode_u_plus_escapes(&t.value)), None),
        EntityType::MText(m) => match plain_editable_mtext(&m.value) {
            Some(plain) => (Some(plain), None),
            None => (None, Some(true)),
        },
        _ => (None, None),
    };
    let fields = cad_kernel::as_insert(entity).and_then(|ins| collect_insert_fields(&ins.attributes));
    let own = WebOwnProperties { color, line_type, weight, text, styled, fields };
    (!own.is_empty()).then_some(own)
}

fn collect_insert_fields(attributes: &[AttributeEntity]) -> Option<Vec<WebBlockField>> {
    let mut seen = FxHashSet::default();
    let out: Vec<_> = attributes.iter()
        .filter(|a| !a.is_constant() && !a.tag.is_empty() && seen.insert(a.tag.as_str()))
        .map(|a| WebBlockField { tag: a.tag.clone(), value: decode_u_plus_escapes(&a.value) })
        .collect();
    (!out.is_empty()).then_some(out)
}

/// Extract document layer table aligned with Web UI `LayerInfo[]`.
pub fn extract_web_layer_table(cached: &CachedCadDoc) -> Vec<WebLayerInfo> {
    let states = cached.layer_states();
    cached.doc.layers.iter().map(|ly| {
        let rgb = ly.color.true_color_rgb().map(|(r, g, b)| [r, g, b]);
        let raw_idx = cad_kernel::reported_aci(ly.color.index().unwrap_or(7), rgb);
        let color = if (1..=255).contains(&raw_idx) { raw_idx as u8 } else { 7 };
        let hidden = states.get(&ly.name.to_ascii_lowercase())
            .map_or_else(|| ly.is_frozen() || ly.is_off() || !ly.is_visible(), |ls| !ls.visible);
        WebLayerInfo { name: ly.name.clone(), color, hidden }
    }).collect()
}

/// Build the compact columnar Web UI sheet index (`SnapBinaryV1` + `CPCK` v1 + RTC `f32` R-tree)
/// and release all unencoded intermediate DTO / snap vectors immediately after encoding.
pub fn build_web_sheet_index(scene: &NormalizedScene) -> Result<Arc<WebSheetIndex>, CadError> {
    // Reserve an upfront working-set estimate before allocating intermediate DTO/binary buffers.
    let pre_est = scene
        .entities
        .len()
        .saturating_mul(std::mem::size_of::<(u64, u32)>().saturating_add(192))
        .saturating_add(1024);
    let mut mem_lease = crate::memory_budget::reserve_shared("web sheet index", pre_est)?;

    let top_blocks = index_top_blocks(&scene.block_instances);
    let (mut entities, mut obj_parts) = (Vec::<WebEntityDto>::new(), Vec::<Vec<usize>>::new());
    let mut group_to_idx = FxHashMap::<(String, String), usize>::default();

    for (src_idx, ent) in scene.entities.iter().enumerate() {
        if ent.occluded_by_wipeout || !ent.bbox.iter().all(|v| v.is_finite()) { continue; }
        let bbox = cad_kernel::geom2d::normalize_bbox(ent.bbox);
        let part = WebPartDto {
            etype: ent.etype.clone(),
            layer: ent.layer.clone(),
            bbox,
            points: if is_web_linework_etype(&ent.etype) { ent.points.clone() } else { Vec::new() },
            closed: ent.closed,
        };
        let top = ent.insert_handle_path.first().map(String::as_str);
        let key = top.unwrap_or(&ent.handle_hex);
        let group_key = (ent.space.clone(), key.to_owned());
        if let Some(&idx) = group_to_idx.get(&group_key) {
            let existing: &mut WebEntityDto = &mut entities[idx];
            existing.bbox = cad_kernel::geom2d::union_box(existing.bbox, bbox);
            existing.parts.push(part);
            if top.is_none() { existing.length += ent.length; existing.area += ent.area; }
            obj_parts[idx].push(src_idx);
        } else {
            let idx = entities.len();
            let blk = top.and_then(|t| top_blocks.get(t).copied());
            group_to_idx.insert(group_key, idx);
            entities.push(make_grouped_dto(ent, part, top, blk));
            obj_parts.push(vec![src_idx]);
        }
    }
    drop(group_to_idx);

    let snap_binary: Arc<[u8]> = build_snap_binary(scene, &entities, &obj_parts)?.into();
    drop(obj_parts);

    let pick_vec = pick_binary::encode_pick_binary_v1(&scene.units, &entities)?;
    let rtc_origin = pick_binary::read_pick_rtc_origin(&pick_vec)?;
    let pick_binary: Arc<[u8]> = pick_vec.into();

    let entity_count = u32_checked(entities.len(), "web entity count")?;
    let (part_rtree, handle_lut, non_hex_handles) = build_compact_lookups(&entities, rtc_origin)?;
    drop(entities);

    let est_bytes = snap_binary
        .len()
        .saturating_add(pick_binary.len())
        .saturating_add(handle_lut.len().saturating_mul(std::mem::size_of::<(u64, u32)>()))
        .saturating_add(non_hex_handles.len().saturating_mul(48))
        .saturating_add(part_rtree.size().saturating_mul(40))
        .saturating_add(1024);
    // Replace the upfront build reservation in place without double-charging peak bytes.
    mem_lease.resize("web sheet index", est_bytes)?;
    Ok(Arc::new(WebSheetIndex {
        units: scene.units.clone(),
        rtc_origin,
        entity_count,
        part_rtree,
        handle_lut,
        non_hex_handles,
        snap_binary,
        pick_binary,
        _mem_lease: mem_lease,
    }))
}

fn build_compact_lookups(
    entities: &[WebEntityDto],
    rtc_origin: [f64; 2],
) -> Result<(RTree<GeomWithData<Rectangle<[f32; 2]>, u32>>, Box<[(u64, u32)]>, FxHashMap<Box<str>, u32>), CadError> {
    let mut rtree_entries = Vec::new();
    let mut hex_handles = Vec::with_capacity(entities.len());
    let mut non_hex_handles = FxHashMap::default();
    let mut seen_hex = FxHashSet::default();
    for (idx, ent) in entities.iter().enumerate() {
        let obj_u32 = u32_checked(idx, "web entity index")?;
        if let Some(val) = parse_canonical_hex_handle(&ent.handle_hex) {
            if seen_hex.insert(val) {
                hex_handles.push((val, obj_u32));
            }
        } else {
            non_hex_handles.entry(ent.handle_hex.as_str().into()).or_insert(obj_u32);
        }
        for part in &ent.parts {
            rtree_entries.push(GeomWithData::new(conservative_rtc_rect(part.bbox, rtc_origin), obj_u32));
        }
    }
    hex_handles.sort_unstable_by_key(|&(h, _)| h);
    Ok((RTree::bulk_load(rtree_entries), hex_handles.into_boxed_slice(), non_hex_handles))
}

fn make_grouped_dto(ent: &SceneEntity, part: WebPartDto, top: Option<&str>, blk: Option<&BlockInstanceRow>) -> WebEntityDto {
    let space = (!ent.space.eq_ignore_ascii_case("Model")).then(|| ent.space.clone());
    if let Some(top_handle) = top {
        WebEntityDto {
            handle_hex: top_handle.to_owned(),
            space,
            etype: "INSERT".to_owned(),
            layer: blk.map_or_else(|| ent.layer.clone(), |b| b.layer.clone()),
            bbox: part.bbox,
            text: None,
            length: 0.0,
            area: 0.0,
            block: blk.map(|b| b.raw_block_name.clone()),
            parts: vec![part],
        }
    } else {
        WebEntityDto {
            handle_hex: ent.handle_hex.clone(), space, etype: ent.etype.clone(), layer: ent.layer.clone(),
            bbox: part.bbox, text: ent.text.clone(), length: ent.length, area: ent.area, block: None, parts: vec![part],
        }
    }
}

fn index_top_blocks(instances: &[BlockInstanceRow]) -> FxHashMap<&str, &BlockInstanceRow> {
    let mut map = FxHashMap::default();
    for inst in instances.iter().filter(|i| i.insert_handle_path.len() == 1) {
        map.insert(inst.insert_handle_path[0].as_str(), inst);
        map.entry(inst.handle_hex.as_str()).or_insert(inst);
    }
    map
}

enum RawSnapPrimitive {
    Seg([f64; 2], [f64; 2]),
    Arc { center: [f64; 2], radius: f64, start: f64, sweep: f64 },
    End([f64; 2]),
}

fn u32_checked(val: usize, label: &str) -> Result<u32, CadError> {
    u32::try_from(val).map_err(|_| CadError::runtime(format!("{label} exceeds u32 range")))
}

fn build_snap_binary(
    scene: &NormalizedScene,
    entities: &[WebEntityDto],
    obj_parts: &[Vec<usize>],
) -> Result<Vec<u8>, CadError> {
    let (mut layers, mut layer_by_name) = (Vec::new(), FxHashMap::default());
    let (mut objects, mut edges, mut ends, mut staged) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());

    for (obj, part_indices) in entities.iter().zip(obj_parts.iter()) {
        staged.clear();
        for &src_idx in part_indices { extract_entity_snap_primitives(&scene.entities[src_idx], &mut staged); }
        if staged.is_empty() { continue; }
        let owner = u32_checked(objects.len(), "snap object count")?;
        let closed = obj.etype != "INSERT" && obj.parts.len() == 1 && obj.parts[0].closed;
        objects.push(WebSnapObject { handle_hex: obj.handle_hex.clone(), etype: obj.etype.clone(), closed });
        for (layer_name, prim) in staged.drain(..) {
            let layer = if let Some(&idx) = layer_by_name.get(layer_name) { idx } else {
                let idx = u32_checked(layers.len(), "snap layer count")?;
                layers.push(layer_name.to_owned());
                layer_by_name.insert(layer_name.to_owned(), idx);
                idx
            };
            match prim {
                RawSnapPrimitive::Seg(a, b) => edges.push(WebSnapEdge::Segment { a, b, layer, owner }),
                RawSnapPrimitive::Arc { center, radius, start, sweep } => {
                    edges.push(WebSnapEdge::Arc { center, radius, start, sweep, layer, owner });
                }
                RawSnapPrimitive::End(at) => ends.push(WebSnapEnd { at, layer, owner }),
            }
        }
    }

    encode_snap_binary_v1(&layers, &objects, &edges, &ends)
}

fn extract_entity_snap_primitives<'a>(ent: &'a SceneEntity, out: &mut Vec<(&'a str, RawSnapPrimitive)>) {
    let layer = ent.layer.as_str();
    match ent.etype.as_str() {
        "CIRCLE" | "ARC" => {
            if let Some(prim) = ent.projected_arc.as_deref().copied().and_then(|a| world_circle_from_projected_arc(a, ent.etype == "CIRCLE")) {
                out.push((layer, prim));
            } else if !ent.closed {
                emit_open_endpoints(layer, &ent.points, out);
            }
        }
        "LINE" => {
            if let Some(pts) = ent.spatial.as_ref().and_then(|s| s.line()) {
                push_finite_segment(layer, [pts[0][0], pts[0][1]], [pts[1][0], pts[1][1]], out);
            } else {
                emit_polyline_points(layer, &ent.points, false, out);
            }
        }
        "LWPOLYLINE" | "POLYLINE" | "POLYLINE2D" | "POLYLINE3D" => extract_polyline_primitives(ent, out),
        "SPLINE" | "ELLIPSE" if !ent.closed => emit_open_endpoints(layer, &ent.points, out),
        _ => {}
    }
}

fn extract_polyline_primitives<'a>(ent: &'a SceneEntity, out: &mut Vec<(&'a str, RawSnapPrimitive)>) {
    let layer = ent.layer.as_str();
    if let Some(segs) = ent.curve_segments.as_deref() {
        emit_poly_curve_segs(layer, segs, out);
        return;
    }
    if let Some(spatial) = ent.spatial.as_ref() {
        match spatial.geometry.as_ref() {
            Geometry::Planar { closed, xy_bulge, normal, elevation, .. } => {
                let n = Vector3::new(normal[0], normal[1], normal[2]);
                if let Some(plane) = ocs_plane_matrix(&spatial.matrix(), n, *elevation) {
                    emit_planar_bulge_polyline(layer, xy_bulge, *closed, &SceneMat2D::projected(plane), out);
                    return;
                }
            }
            Geometry::Polyline { closed, vertices } => {
                let m = spatial.matrix();
                let pts: Vec<_> = vertices.iter().map(|&v| { let p = m.transform_point(Vector3::new(v[0], v[1], v[2])); [p.x, p.y] }).collect();
                emit_polyline_points(layer, &pts, *closed, out);
                return;
            }
            _ => {}
        }
    }
    emit_polyline_points(layer, &ent.points, ent.closed, out);
}

fn emit_planar_bulge_polyline<'a>(
    layer: &'a str, xy_bulge: &[[f64; 3]], closed: bool, mat: &SceneMat2D, out: &mut Vec<(&'a str, RawSnapPrimitive)>,
) {
    let seg_count = if closed { xy_bulge.len() } else { xy_bulge.len().saturating_sub(1) };
    if seg_count == 0 { return; }
    if xy_bulge.iter().take(seg_count).any(|v| v[2].is_finite() && v[2] != 0.0) {
        let raw: Vec<_> = xy_bulge.iter().map(|&[x, y, b]| ((x, y), b)).collect();
        if let Some(segs) = build_poly_curve_segments(&raw, closed, mat) {
            emit_poly_curve_segs(layer, &segs, out);
            return;
        }
    }
    let pts: Vec<_> = xy_bulge.iter().map(|&[x, y, _]| { let (wx, wy) = mat.apply(x, y); [wx, wy] }).collect();
    emit_polyline_points(layer, &pts, closed, out);
}

fn emit_poly_curve_segs<'a>(layer: &'a str, segs: &[PolyCurveSeg], out: &mut Vec<(&'a str, RawSnapPrimitive)>) {
    for &seg in segs {
        match seg {
            PolyCurveSeg::Line(a, b) => push_finite_segment(layer, a, b, out),
            PolyCurveSeg::Arc(arc) => {
                if let Some(prim) = world_circle_from_projected_arc(arc, false) { out.push((layer, prim)); }
                else { emit_polyline_points(layer, &arc.sample(ArcStepPolicy::SceneDeterministic, true), false, out); }
            }
            PolyCurveSeg::Shallow(arc, ends) => {
                if let Some(prim) = world_circle_from_projected_arc(arc, false).filter(|p| shallow_endpoints_match(p, ends)) {
                    out.push((layer, prim));
                } else {
                    push_finite_segment(layer, ends[0], ends[1], out);
                }
            }
        }
    }
}

fn shallow_endpoints_match(prim: &RawSnapPrimitive, ends: [[f64; 2]; 2]) -> bool {
    let RawSnapPrimitive::Arc { center, radius, start, sweep } = *prim else { return false };
    let tol = |p: [f64; 2]| 1.0_f64.max(p[0].abs()).max(p[1].abs()) * 1e-5;
    let ((s0, c0), (s1, c1)) = (start.sin_cos(), (start + sweep).sin_cos());
    let (p0, p1) = ([center[0] + radius * c0, center[1] + radius * s0], [center[0] + radius * c1, center[1] + radius * s1]);
    (p0[0] - ends[0][0]).hypot(p0[1] - ends[0][1]) <= tol(ends[0])
        && (p1[0] - ends[1][0]).hypot(p1[1] - ends[1][1]) <= tol(ends[1])
}

fn world_circle_from_projected_arc(arc: ProjectedArc, is_circle: bool) -> Option<RawSnapPrimitive> {
    let radius = projected_circle_radius(arc)?;
    let det = arc.det();
    if !radius.is_finite() || radius <= 0.0 || !arc.center.0.is_finite() || !arc.center.1.is_finite()
        || !arc.start.is_finite() || !arc.sweep.is_finite() || arc.sweep == 0.0 || !det.is_finite() || det == 0.0
    {
        return None;
    }
    let norm_zero = |v: f64| if v == 0.0 { 0.0 } else { v };
    let (s0, c0) = arc.start.sin_cos();
    let (dx, dy) = (arc.u.0 * c0 + arc.v.0 * s0, arc.u.1 * c0 + arc.v.1 * s0);
    if !dx.is_finite() || !dy.is_finite() || (dx == 0.0 && dy == 0.0) { return None; }
    let (start, sweep) = if is_circle || arc.full() {
        (if is_circle { 0.0 } else { norm_zero(dy.atan2(dx)) }, TAU)
    } else {
        (norm_zero(dy.atan2(dx)), norm_zero(det.signum() * arc.sweep))
    };
    (start.is_finite() && sweep.is_finite() && sweep != 0.0)
        .then_some(RawSnapPrimitive::Arc { center: [arc.center.0, arc.center.1], radius, start, sweep })
}

fn emit_polyline_points<'a>(layer: &'a str, pts: &[[f64; 2]], closed: bool, out: &mut Vec<(&'a str, RawSnapPrimitive)>) {
    for pair in pts.windows(2) { push_finite_segment(layer, pair[0], pair[1], out); }
    if closed && pts.len() >= 2 { push_finite_segment(layer, pts[pts.len() - 1], pts[0], out); }
}

fn push_finite_segment<'a>(layer: &'a str, a: [f64; 2], b: [f64; 2], out: &mut Vec<(&'a str, RawSnapPrimitive)>) {
    if a[0].is_finite() && a[1].is_finite() && b[0].is_finite() && b[1].is_finite()
        && (b[0] - a[0]).hypot(b[1] - a[1]) > cad_kernel::ScaleContext::segment_zero_eps(a, b)
    {
        out.push((layer, RawSnapPrimitive::Seg(a, b)));
    }
}

fn emit_open_endpoints<'a>(layer: &'a str, pts: &[[f64; 2]], out: &mut Vec<(&'a str, RawSnapPrimitive)>) {
    if pts.len() < 2 { return; }
    for &p in &[pts[0], pts[pts.len() - 1]] { if p[0].is_finite() && p[1].is_finite() { out.push((layer, RawSnapPrimitive::End(p))); } }
}

fn push_f64s(buf: &mut Vec<u8>, vals: &[f64]) { for &v in vals { buf.extend_from_slice(&v.to_le_bytes()); } }
fn push_u32s(buf: &mut Vec<u8>, vals: &[u32]) { for &v in vals { buf.extend_from_slice(&v.to_le_bytes()); } }

fn encode_snap_binary_v1(
    layers: &[String], objects: &[WebSnapObject], edges: &[WebSnapEdge], ends: &[WebSnapEnd],
) -> Result<Vec<u8>, CadError> {
    let (mut strings_blob, mut layer_lens, mut obj_records) = (Vec::new(), Vec::with_capacity(layers.len()), Vec::with_capacity(objects.len()));
    for layer in layers {
        layer_lens.push(u32_checked(layer.len(), "snap layer name bytes")?);
        strings_blob.extend_from_slice(layer.as_bytes());
    }
    for obj in objects {
        let h_len = u16::try_from(obj.handle_hex.len()).map_err(|_| CadError::runtime("snap handle exceeds u16"))?;
        let t_len = u16::try_from(obj.etype.len()).map_err(|_| CadError::runtime("snap etype exceeds u16"))?;
        obj_records.push((h_len, t_len, u8::from(obj.closed)));
        strings_blob.extend_from_slice(obj.handle_hex.as_bytes());
        strings_blob.extend_from_slice(obj.etype.as_bytes());
    }

    let seg_count = edges.iter().filter(|e| matches!(e, WebSnapEdge::Segment { .. })).count();
    let arc_count = edges.len() - seg_count;
    let prefix_len = SNAP_HEADER_BYTES + layers.len() * 4 + objects.len() * SNAP_OBJECT_RECORD_BYTES + strings_blob.len();
    let mut buf = Vec::with_capacity(prefix_len + ((8 - (prefix_len % 8)) % 8) + seg_count * 40 + arc_count * 48 + ends.len() * 24);
    buf.extend_from_slice(&SNAP_BINARY_MAGIC);
    push_u32s(&mut buf, &[
        SNAP_BINARY_VERSION,
        u32_checked(layers.len(), "snap layer count")?,
        u32_checked(objects.len(), "snap object count")?,
        u32_checked(seg_count, "snap segment count")?,
        u32_checked(arc_count, "snap arc count")?,
        u32_checked(ends.len(), "snap end count")?,
        u32_checked(strings_blob.len(), "snap string blob bytes")?,
    ]);
    push_u32s(&mut buf, &layer_lens);
    for (h_len, t_len, closed) in obj_records {
        buf.extend_from_slice(&h_len.to_le_bytes());
        buf.extend_from_slice(&t_len.to_le_bytes());
        buf.push(closed);
        buf.extend_from_slice(&[0u8; 3]);
    }
    buf.extend_from_slice(&strings_blob);
    // Align relative to the start of the whole buffer because layer_str_lens can be odd*4 bytes.
    while buf.len() % 8 != 0 { buf.push(0); }

    let (mut seg_meta, mut arc_coords, mut arc_meta) = (Vec::with_capacity(seg_count * 8), Vec::with_capacity(arc_count * 40), Vec::with_capacity(arc_count * 8));
    for edge in edges {
        match *edge {
            WebSnapEdge::Segment { a, b, layer, owner } => { push_f64s(&mut buf, &[a[0], a[1], b[0], b[1]]); push_u32s(&mut seg_meta, &[layer, owner]); }
            WebSnapEdge::Arc { center, radius, start, sweep, layer, owner } => { push_f64s(&mut arc_coords, &[center[0], center[1], radius, start, sweep]); push_u32s(&mut arc_meta, &[layer, owner]); }
        }
    }
    buf.extend_from_slice(&seg_meta);
    buf.extend_from_slice(&arc_coords);
    buf.extend_from_slice(&arc_meta);
    let mut end_meta = Vec::with_capacity(ends.len() * 8);
    for end in ends { push_f64s(&mut buf, &[end.at[0], end.at[1]]); push_u32s(&mut end_meta, &[end.layer, end.owner]); }
    buf.extend_from_slice(&end_meta);
    Ok(buf)
}

fn decode_snap_binary_v1(buf: &[u8]) -> Result<WebSnapJson, CadError> {
    use pick_binary::{checked_region_end, read_f64_le, read_u16_le, read_u32_le};
    if buf.len() < SNAP_HEADER_BYTES || buf.get(0..4) != Some(&SNAP_BINARY_MAGIC)
        || read_u32_le(buf, 4, "snap")? != SNAP_BINARY_VERSION
    {
        return Err(CadError::runtime("invalid snap binary header"));
    }
    let lc = read_u32_le(buf, 8, "snap")? as usize;
    let oc = read_u32_le(buf, 12, "snap")? as usize;
    let sc = read_u32_le(buf, 16, "snap")? as usize;
    let ac = read_u32_le(buf, 20, "snap")? as usize;
    let ec = read_u32_le(buf, 24, "snap")? as usize;
    let sl = read_u32_le(buf, 28, "snap")? as usize;
    let ll_off = SNAP_HEADER_BYTES;
    let or_off = checked_region_end(ll_off, lc, 4, "snap")?;
    let st_off = checked_region_end(or_off, oc, SNAP_OBJECT_RECORD_BYTES, "snap")?;
    let after_str = st_off.checked_add(sl).ok_or_else(|| CadError::runtime("snap binary offset overflow"))?;
    let pad = (8 - (after_str % 8)) % 8;
    let sc_off = after_str.checked_add(pad).ok_or_else(|| CadError::runtime("snap binary offset overflow"))?;
    let sm_off = checked_region_end(sc_off, sc, 32, "snap")?;
    let ac_off = checked_region_end(sm_off, sc, 8, "snap")?;
    let am_off = checked_region_end(ac_off, ac, 40, "snap")?;
    let ec_off = checked_region_end(am_off, ac, 8, "snap")?;
    let em_off = checked_region_end(ec_off, ec, 16, "snap")?;
    if checked_region_end(em_off, ec, 8, "snap")? != buf.len() {
        return Err(CadError::runtime("snap binary length mismatch"));
    }
    let mut cur = st_off;
    let mut take = |len: usize| -> Result<String, CadError> {
        let next = cur.checked_add(len).ok_or_else(|| CadError::runtime("snap string offset overflow"))?;
        let slice = buf.get(cur..next).ok_or_else(|| CadError::runtime("snap string out of bounds"))?;
        cur = next;
        std::str::from_utf8(slice).map(str::to_owned).map_err(|_| CadError::runtime("snap string invalid UTF-8"))
    };
    let mut layers = Vec::with_capacity(lc);
    for i in 0..lc {
        layers.push(take(read_u32_le(buf, checked_region_end(ll_off, i, 4, "snap")?, "snap")? as usize)?);
    }
    let mut objects = Vec::with_capacity(oc);
    for i in 0..oc {
        let rec = checked_region_end(or_off, i, SNAP_OBJECT_RECORD_BYTES, "snap")?;
        objects.push(WebSnapObject {
            handle_hex: take(read_u16_le(buf, rec, "snap")? as usize)?,
            etype: take(read_u16_le(buf, rec + 2, "snap")? as usize)?,
            closed: buf.get(rec + 4).copied().unwrap_or(0) != 0,
        });
    }
    if cur != after_str {
        return Err(CadError::runtime("snap string table length mismatch"));
    }
    let mut edges = Vec::with_capacity(sc.saturating_add(ac));
    for i in 0..sc {
        let (c, m) = (checked_region_end(sc_off, i, 32, "snap")?, checked_region_end(sm_off, i, 8, "snap")?);
        edges.push(WebSnapEdge::Segment {
            a: [read_f64_le(buf, c, "snap")?, read_f64_le(buf, c + 8, "snap")?],
            b: [read_f64_le(buf, c + 16, "snap")?, read_f64_le(buf, c + 24, "snap")?],
            layer: read_u32_le(buf, m, "snap")?,
            owner: read_u32_le(buf, m + 4, "snap")?,
        });
    }
    for i in 0..ac {
        let (c, m) = (checked_region_end(ac_off, i, 40, "snap")?, checked_region_end(am_off, i, 8, "snap")?);
        edges.push(WebSnapEdge::Arc {
            center: [read_f64_le(buf, c, "snap")?, read_f64_le(buf, c + 8, "snap")?],
            radius: read_f64_le(buf, c + 16, "snap")?,
            start: read_f64_le(buf, c + 24, "snap")?,
            sweep: read_f64_le(buf, c + 32, "snap")?,
            layer: read_u32_le(buf, m, "snap")?,
            owner: read_u32_le(buf, m + 4, "snap")?,
        });
    }
    let mut ends = Vec::with_capacity(ec);
    for i in 0..ec {
        let (c, m) = (checked_region_end(ec_off, i, 16, "snap")?, checked_region_end(em_off, i, 8, "snap")?);
        ends.push(WebSnapEnd {
            at: [read_f64_le(buf, c, "snap")?, read_f64_le(buf, c + 8, "snap")?],
            layer: read_u32_le(buf, m, "snap")?,
            owner: read_u32_le(buf, m + 4, "snap")?,
        });
    }
    Ok(WebSnapJson { layers, objects, edges, ends })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc_loader::ProbeInfo;
    use acadrust::entities::{Arc as CadArc, Circle, Ellipse, Insert, Line, LwPolyline, LwVertex, MText, Spline, Text};
    use acadrust::tables::{BlockRecord, DimStyle, Layer, LineType};
    use acadrust::types::Vector2;
    use std::f64::consts::{FRAC_PI_2, PI};

    fn make_cached(doc: CadDocument) -> Arc<CachedCadDoc> {
        let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(&doc, None);
        let layer_states = Arc::new(crate::build_layer_states(&doc));
        let lease = Arc::new(crate::memory_budget::reserve_shared("web_bridge_test", 1024).unwrap());
        Arc::new(CachedCadDoc { doc: Arc::new(doc), probe: ProbeInfo::default(), decode_ctx, layer_states, _mem_lease: lease })
    }

    fn parse_snap_binary_roundtrip(buf: &[u8]) -> (usize, WebSnapJson) {
        let u32_at = |off: usize| u32::from_le_bytes(buf[off..off + 4].try_into().unwrap());
        let u16_at = |off: usize| u16::from_le_bytes(buf[off..off + 2].try_into().unwrap());
        let f64_at = |off: usize| f64::from_le_bytes(buf[off..off + 8].try_into().unwrap());
        assert_eq!((&buf[0..4], u32_at(4)), (b"SNAP".as_slice(), 1));
        let (lc, oc, sc, ac, ec, sl) = (u32_at(8) as usize, u32_at(12) as usize, u32_at(16) as usize, u32_at(20) as usize, u32_at(24) as usize, u32_at(28) as usize);
        let (ll_off, or_off, st_off) = (SNAP_HEADER_BYTES, SNAP_HEADER_BYTES + lc * 4, SNAP_HEADER_BYTES + lc * 4 + oc * 8);
        let after_str = st_off + sl;
        let sc_off = after_str + ((8 - (after_str % 8)) % 8);
        assert!(sc_off % 8 == 0 && buf[after_str..sc_off].iter().all(|&b| b == 0));
        let (sm_off, ac_off, am_off) = (sc_off + sc * 32, sc_off + sc * 40, sc_off + sc * 40 + ac * 40);
        let (ec_off, em_off) = (am_off + ac * 8, am_off + ac * 8 + ec * 16);
        assert_eq!(buf.len(), em_off + ec * 8);

        let (mut cur, mut layers, mut objects) = (st_off, Vec::with_capacity(lc), Vec::with_capacity(oc));
        let mut take = |len: usize| { let s = std::str::from_utf8(&buf[cur..cur + len]).unwrap().to_owned(); cur += len; s };
        for i in 0..lc { layers.push(take(u32_at(ll_off + i * 4) as usize)); }
        for i in 0..oc {
            let rec = or_off + i * 8;
            objects.push(WebSnapObject { handle_hex: take(u16_at(rec) as usize), etype: take(u16_at(rec + 2) as usize), closed: buf[rec + 4] != 0 });
        }
        assert_eq!(cur, after_str);

        let mut edges = Vec::with_capacity(sc + ac);
        for i in 0..sc {
            let (c, m) = (sc_off + i * 32, sm_off + i * 8);
            edges.push(WebSnapEdge::Segment { a: [f64_at(c), f64_at(c + 8)], b: [f64_at(c + 16), f64_at(c + 24)], layer: u32_at(m), owner: u32_at(m + 4) });
        }
        for i in 0..ac {
            let (c, m) = (ac_off + i * 40, am_off + i * 8);
            edges.push(WebSnapEdge::Arc { center: [f64_at(c), f64_at(c + 8)], radius: f64_at(c + 16), start: f64_at(c + 24), sweep: f64_at(c + 32), layer: u32_at(m), owner: u32_at(m + 4) });
        }
        let ends = (0..ec).map(|i| { let (c, m) = (ec_off + i * 16, em_off + i * 8); WebSnapEnd { at: [f64_at(c), f64_at(c + 8)], layer: u32_at(m), owner: u32_at(m + 4) } }).collect();
        (sc_off, WebSnapJson { layers, objects, edges, ends })
    }

    #[test]
    fn plain_editable_mtext_decodes_escapes_and_rejects_styling() {
        assert_eq!(decode_u_plus_escapes("R\\U+00D8\\U+70b9"), "R\u{00D8}\u{70B9}");
        assert_eq!(decode_u_plus_escapes("\\U+D83D\\U+DE00"), "\u{1F600}");
        assert_eq!(plain_editable_mtext("C:\\\\Plans\\Pend\\~\\{\\}"), Some("C:\\Plans\nend\u{00A0}{}".to_owned()));
        assert_eq!(plain_editable_mtext("one^Jtwo^M^Ithree 2^ 3"), Some("one\ntwo three 2^3".to_owned()));
        assert_eq!(plain_editable_mtext("2^16 + 10^12"), Some("2^16 + 10^12".to_owned()));
        assert_eq!(plain_editable_mtext("A-1 / M-20"), Some("A-1 / M-20".to_owned()));
        assert_eq!(plain_editable_mtext("{\\fArial;Hello}"), None);
        assert_eq!(plain_editable_mtext("a\\S1/2;"), None);
        assert_eq!(plain_editable_mtext("bad\x07ctrl"), None);
        // #1032: `\\` is a literal backslash, the `U+XXXX` after it is text, and a decoded
        // character never becomes a code.
        assert_eq!(plain_editable_mtext(r"C:\\U+0041B"), Some(r"C:\U+0041B".to_owned()));
        assert_eq!(plain_editable_mtext(r"X\\u+0042Y"), Some(r"X\u+0042Y".to_owned()));
        assert_eq!(plain_editable_mtext(r"\\\\U+0041"), Some(r"\\U+0041".to_owned()));
        assert_eq!(plain_editable_mtext(r"50\\\U+00B0"), Some("50\\\u{00B0}".to_owned()));
        assert_eq!(plain_editable_mtext(r"a\U+005CPb"), Some(r"a\Pb".to_owned()));
        assert_eq!(plain_editable_mtext(r"\U+007Bx\U+007D"), Some("{x}".to_owned()));
        assert_eq!(plain_editable_mtext(r"x\u+d83d\u+de00y"), Some("x\u{1F600}y".to_owned()));
        assert_eq!(plain_editable_mtext(r"\U+0041"), Some("A".to_owned()));
        assert_eq!(plain_editable_mtext(r"\U+0007"), None);
        assert_eq!(plain_editable_mtext(r"\U+00G1"), None);
        let many = r"\\U+0041".repeat(2048);
        assert_eq!(plain_editable_mtext(&many), Some(r"\U+0041".repeat(2048)));
    }

    #[test]
    fn extract_web_sheet_properties_and_layer_table_match_wire_contract() {
        let (mut doc, wrap_ins): (_, fn(Insert) -> EntityType) = (CadDocument::new(), |i| EntityType::Insert(Box::new(i)));
        (doc.version, doc.header.lineweight_display, doc.header.current_dimstyle_name) = (DxfVersion::AC1032, true, "Plan 100".to_owned());
        let _ = doc.line_types.add(LineType::new("HIDDEN"));
        let mut ds = DimStyle::new("Plan 100");
        (ds.dimtxt, ds.dimscale, ds.dimdec, ds.dimdsep, ds.dimtih) = (3.5, -100.0, 30, i16::from(b','), true);
        let mut ds_zero = DimStyle::new("Annotative");
        (ds_zero.dimtxt, ds_zero.dimscale, ds_zero.dimdec, ds_zero.dimtih) = (2.5, 0.0, -2, false);
        let mut ds_bad = DimStyle::new("ZeroHeight");
        ds_bad.dimtxt = 0.0;
        for s in [ds, ds_zero, ds_bad] { let _ = doc.dim_styles.add(s); }
        let mut ly_walls = Layer::new("Walls");
        ly_walls.color = Color::Index(1);
        ly_walls.turn_off();
        let _ = doc.layers.add(ly_walls);

        let mut ln_bylayer = Line::from_coords(0.0, 0.0, 0.0, 5.0, 0.0, 0.0);
        (ln_bylayer.common.color, ln_bylayer.common.linetype, ln_bylayer.common.line_weight) = (Color::ByLayer, "ByLayer".to_owned(), LineWeight::ByLayer);
        doc.add_entity(EntityType::Line(ln_bylayer)).unwrap();
        let mut ln_own = Line::from_coords(0.0, 1.0, 0.0, 5.0, 1.0, 0.0);
        (ln_own.common.color, ln_own.common.linetype, ln_own.common.line_weight) = (Color::Rgb { r: 0, g: 0, b: 255 }, "hidden".to_owned(), LineWeight::Value(50));
        let h_ln = doc.add_entity(EntityType::Line(ln_own)).unwrap();
        let mut txt = Text::default();
        txt.value = "Dia \\U+00D8 12".to_owned();
        let h_txt = doc.add_entity(EntityType::Text(Box::new(txt))).unwrap();
        let mut mtxt_plain = MText::new();
        mtxt_plain.value = "A\\PB".to_owned();
        let h_mtxt_plain = doc.add_entity(EntityType::MText(Box::new(mtxt_plain))).unwrap();
        let mut mtxt_styled = MText::new();
        mtxt_styled.value = "{\\C1;Red}".to_owned();
        let h_mtxt_styled = doc.add_entity(EntityType::MText(Box::new(mtxt_styled))).unwrap();

        let mut ins = Insert::new("TITLE", Vector3::ZERO);
        (ins.common.color, ins.common.line_weight) = (Color::ByBlock, LineWeight::ByBlock);
        let mut a_const = AttributeEntity::new("LOGO".to_owned(), "FIXED".to_owned());
        a_const.flags.constant = true;
        ins.attributes = vec![
            AttributeEntity::new("DATE".to_owned(), "2026\\U+002D01".to_owned()),
            a_const,
            AttributeEntity::new("DATE".to_owned(), "IGNORED".to_owned()),
            AttributeEntity::new(String::new(), "SKIP".to_owned()),
            AttributeEntity::new("NOTE".to_owned(), String::new()),
        ];
        let h_ins = doc.add_entity(wrap_ins(ins)).unwrap();

        let cached = make_cached(doc);
        let props = extract_web_sheet_properties(&cached, "Model").unwrap();
        assert!(props.show_weights && props.inch_patterns && props.line_types.iter().any(|l| l == "HIDDEN") && props.dim_style == "Plan 100");
        assert_eq!(serde_json::to_value(&props).unwrap()["inchPatterns"], serde_json::json!(true));
        let plan = props.dim_styles.iter().find(|d| d.name == "Plan 100").unwrap();
        assert_eq!((plan.height, plan.decimals, plan.comma, plan.is_level), (350.0, 8, true, true));
        let anno = props.dim_styles.iter().find(|d| d.name == "Annotative").unwrap();
        assert_eq!((anno.height, anno.decimals, anno.is_level), (2.5, 0, false));
        // DIMTIH reaches the page as `isLevel`, as the Node host sends it, and only when it is on.
        assert_eq!(serde_json::to_value(plan).unwrap()["isLevel"], serde_json::json!(true));
        assert!(serde_json::to_value(anno).unwrap().get("isLevel").is_none());
        assert!(!props.dim_styles.iter().any(|d| d.name == "ZeroHeight") && props.own.len() == 5);
        assert_eq!(props.own[&format!("{:X}", h_ln.value())], WebOwnProperties { color: Some(WebOwnColor::Rgb("#0000ff".to_owned())), line_type: Some("HIDDEN".to_owned()), weight: Some(50), ..Default::default() });
        assert_eq!(props.own[&format!("{:X}", h_txt.value())].text.as_deref(), Some("Dia \u{00D8} 12"));
        assert_eq!(props.own[&format!("{:X}", h_mtxt_plain.value())].text.as_deref(), Some("A\nB"));
        assert_eq!(props.own[&format!("{:X}", h_mtxt_styled.value())].styled, Some(true));
        let ins_own = &props.own[&format!("{:X}", h_ins.value())];
        assert_eq!((ins_own.color.clone(), ins_own.weight), (Some(WebOwnColor::Index(0)), Some(-2)));
        assert_eq!(ins_own.fields.as_deref(), Some(&[WebBlockField { tag: "DATE".to_owned(), value: "2026-01".to_owned() }, WebBlockField { tag: "NOTE".to_owned(), value: String::new() }][..]));

        let layers = extract_web_layer_table(&cached);
        let walls = layers.iter().find(|l| l.name == "Walls").unwrap();
        assert_eq!((walls.color, walls.hidden), (1, true));

        let mut old_doc = CadDocument::new();
        old_doc.version = DxfVersion::AC1014;
        old_doc.header.measurement = 1;
        let mut old_ln = Line::from_coords(0.0, 0.0, 0.0, 1.0, 0.0, 0.0);
        (old_ln.common.color, old_ln.common.line_weight) = (Color::Index(3), LineWeight::Value(35));
        let h_old = old_doc.add_entity(EntityType::Line(old_ln)).unwrap();
        let old_props = extract_web_sheet_properties(&make_cached(old_doc), "Model").unwrap();
        assert!(!old_props.inch_patterns);
        assert!(serde_json::to_value(&old_props).unwrap().get("inchPatterns").is_none());
        assert_eq!(old_props.own[&format!("{:X}", h_old.value())].weight, None);
    }

    #[test]
    fn extract_web_sheet_properties_filtered_skips_scan_and_filters_handles_per_layout() {
        let mut doc = CadDocument::new();
        let mut model_ln = Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
        model_ln.common.color = Color::Index(1);
        let h_model = doc.add_entity(EntityType::Line(model_ln)).unwrap();
        let mut model_ln2 = Line::from_coords(0.0, 1.0, 0.0, 10.0, 1.0, 0.0);
        model_ln2.common.color = Color::Index(2);
        let h_model2 = doc.add_entity(EntityType::Line(model_ln2)).unwrap();
        let cached = make_cached(doc);

        let meta_only = extract_web_sheet_properties_filtered(&cached, "Model", Some(&[])).unwrap();
        assert!(meta_only.own.is_empty());

        let one = extract_web_sheet_properties_filtered(&cached, "Model", Some(&[format!("{:X}", h_model.value())])).unwrap();
        assert_eq!(one.own.len(), 1);
        assert!(one.own.contains_key(&format!("{:X}", h_model.value())));
        assert!(!one.own.contains_key(&format!("{:X}", h_model2.value())));
    }

    #[test]
    fn raw_model_has_entities_detects_hidden_unsupported_and_empty_docs() {
        use acadrust::entities::UnknownEntity;

        let empty = CadDocument::new();
        assert!(!raw_model_has_entities(&empty));

        // Entities only in PaperSpace or an uninserted block definition do not count as Model entities.
        let mut non_model = CadDocument::new();
        let ps_h = non_model.header.paper_space_block_handle;
        let mut ps_line = Line::from_coords(0.0, 0.0, 0.0, 5.0, 0.0, 0.0);
        ps_line.common.owner_handle = ps_h;
        non_model.add_entity(EntityType::Line(ps_line)).unwrap();
        let (mut br, br_h) = (BlockRecord::new("UNINSERTED"), non_model.allocate_handle());
        br.handle = br_h;
        non_model.block_records.add(br).unwrap();
        let mut blk_line = Line::from_coords(0.0, 0.0, 0.0, 2.0, 0.0, 0.0);
        blk_line.common.owner_handle = br_h;
        non_model.add_entity(EntityType::Line(blk_line)).unwrap();
        assert!(!raw_model_has_entities(&non_model));

        // Hidden-layer entity in *Model_Space must report true.
        let mut hidden_doc = CadDocument::new();
        let mut hidden_ly = Layer::new("WALL_OFF");
        hidden_ly.turn_off();
        let _ = hidden_doc.layers.add(hidden_ly);
        let mut hidden_line = Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
        hidden_line.common.layer = "WALL_OFF".to_owned();
        hidden_doc.add_entity(EntityType::Line(hidden_line)).unwrap();
        assert!(raw_model_has_entities(&hidden_doc));

        // Unsupported entity in *Model_Space must report true.
        let mut unknown_doc = CadDocument::new();
        unknown_doc
            .add_entity(EntityType::Unknown(Box::new(UnknownEntity::new("CUSTOM_ENTITY"))))
            .unwrap();
        assert!(raw_model_has_entities(&unknown_doc));

        // Owner-handle fallback when block record entity_handles is empty must still report true.
        let mut fallback_doc = CadDocument::new();
        fallback_doc
            .add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 1.0, 0.0, 0.0)))
            .unwrap();
        if let Some(ms) = fallback_doc.block_records.get_mut("*Model_Space") {
            ms.entity_handles.clear();
        }
        assert!(raw_model_has_entities(&fallback_doc));
    }

    #[test]
    fn build_web_sheet_index_preserves_exact_geometry_grouping_and_snap_binary_roundtrip() {
        let (mut doc, wrap_ins): (_, fn(Insert) -> EntityType) = (CadDocument::new(), |i| EntityType::Insert(Box::new(i)));
        for name in ["L1", "L2", "L3"] { let _ = doc.layers.add(Layer::new(name)); }
        let mut line = Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
        line.common.layer = "L1".to_owned();
        let h_line = doc.add_entity(EntityType::Line(line)).unwrap();
        let mut circle = Circle::from_center_radius(Vector3::new(50.0, 50.0, 0.0), 10.0);
        circle.common.layer = "L2".to_owned();
        let h_circle = doc.add_entity(EntityType::Circle(circle)).unwrap();
        let mut mir_arc = CadArc::from_center_radius_angles(Vector3::new(20.0, 20.0, 0.0), 5.0, 0.0, FRAC_PI_2);
        (mir_arc.normal, mir_arc.common.layer) = (Vector3::new(0.0, 0.0, -1.0), "L1".to_owned());
        let h_mir_arc = doc.add_entity(EntityType::Arc(mir_arc)).unwrap();
        let mut bulge_poly = LwPolyline::new();
        bulge_poly.common.layer = "L2".to_owned();
        for (x, y, b) in [(0.0, 30.0, 0.0), (10.0, 30.0, 1.0), (20.0, 30.0, 0.0)] {
            bulge_poly.add_vertex(LwVertex::with_bulge(Vector2::new(x, y), b));
        }
        let h_poly = doc.add_entity(EntityType::LwPolyline(bulge_poly)).unwrap();
        let mut spline = Spline::from_control_points(3, vec![Vector3::new(0.0, 60.0, 0.0), Vector3::new(4.0, 65.0, 0.0), Vector3::new(8.0, 65.0, 0.0), Vector3::new(12.0, 60.0, 0.0)]);
        spline.common.layer = "0".to_owned();
        let h_spline = doc.add_entity(EntityType::Spline(Box::new(spline))).unwrap();

        let (mut br, br_h) = (BlockRecord::new("SQUASH"), doc.allocate_handle());
        br.handle = br_h;
        doc.block_records.add(br).unwrap();
        let mut blk_circle = Circle::from_center_radius(Vector3::ZERO, 5.0);
        (blk_circle.common.owner_handle, blk_circle.common.layer) = (br_h, "L1".to_owned());
        doc.add_entity(EntityType::Circle(blk_circle)).unwrap();
        let mut blk_line = Line::from_coords(-5.0, 0.0, 0.0, 5.0, 0.0, 0.0);
        (blk_line.common.owner_handle, blk_line.common.layer) = (br_h, "L2".to_owned());
        doc.add_entity(EntityType::Line(blk_line)).unwrap();
        let mut ins = Insert::new("SQUASH", Vector3::new(100.0, 0.0, 0.0));
        ins.common.layer = "L3".to_owned();
        ins.set_x_scale(2.0);
        ins.set_y_scale(1.0);
        let h_ins = doc.add_entity(wrap_ins(ins)).unwrap();
        let mut ell = Ellipse::from_center_axes(Vector3::new(0.0, 80.0, 0.0), Vector3::new(5.0, 0.0, 0.0), 0.5);
        (ell.start_parameter, ell.end_parameter, ell.common.layer) = (0.0, PI, "0".to_owned());
        doc.add_entity(EntityType::Ellipse(Box::new(ell))).unwrap();

        let scene = crate::scene_ir::build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
        let idx = build_web_sheet_index(&scene).unwrap();
        assert!(idx.query_at([-100.0, -100.0, 200.0, 200.0], 0).unwrap().truncated);

        let picked = idx.query_at([99.0, -1.0, 101.0, 1.0], 10).unwrap();
        assert_eq!(picked.entities.len(), 1);
        assert_eq!(picked.entities[0].handle_hex, format!("{:X}", h_ins.value()));
        assert_eq!((picked.entities[0].etype.as_str(), picked.entities[0].block.as_deref(), picked.entities[0].layer.as_str()), ("INSERT", Some("SQUASH"), "L3"));
        assert_eq!((picked.entities[0].length, picked.entities[0].area, picked.entities[0].parts.len()), (0.0, 0.0, 2));

        let by_h = idx.query_handles(&[format!("{:X}", h_circle.value()), "NOPE".to_owned(), format!("{:X}", h_line.value())]).unwrap();
        assert!(!by_h.truncated && by_h.entities.len() == 2);
        assert!(serde_json::to_string(&by_h.entities[0]).unwrap().contains("\"text\":null"));

        let snap_json = idx.to_snap_json().unwrap();
        let owner_of = |h: acadrust::Handle| snap_json.objects.iter().position(|o| o.handle_hex == format!("{:X}", h.value())).unwrap() as u32;
        let c_own = owner_of(h_circle);
        assert!(snap_json.objects[c_own as usize].closed);
        assert!(snap_json.edges.iter().any(|e| matches!(e, WebSnapEdge::Arc { owner, center, radius, sweep, .. } if *owner == c_own && (center[0] - 50.0).abs() < 1e-9 && (center[1] - 50.0).abs() < 1e-9 && (*radius - 10.0).abs() < 1e-9 && (*sweep - TAU).abs() < 1e-9)));
        let m_own = owner_of(h_mir_arc);
        assert!(snap_json.edges.iter().any(|e| matches!(e, WebSnapEdge::Arc { owner, center, radius, start, sweep, .. } if *owner == m_own && (center[0] + 20.0).abs() < 1e-9 && (center[1] - 20.0).abs() < 1e-9 && (*radius - 5.0).abs() < 1e-9 && (*start - PI).abs() < 1e-9 && (*sweep + FRAC_PI_2).abs() < 1e-9)));
        let p_own = owner_of(h_poly);
        let p_edges: Vec<_> = snap_json.edges.iter().filter(|e| matches!(e, WebSnapEdge::Segment { owner, .. } | WebSnapEdge::Arc { owner, .. } if *owner == p_own)).collect();
        assert_eq!(p_edges.len(), 2);
        assert!(matches!(p_edges[1], WebSnapEdge::Arc { center, radius, start, sweep, .. } if (center[0] - 15.0).abs() < 1e-9 && (center[1] - 30.0).abs() < 1e-9 && (*radius - 5.0).abs() < 1e-9 && (start.cos() + 1.0).abs() < 1e-9 && start.sin().abs() < 1e-9 && (*sweep - PI).abs() < 1e-9));

        let i_own = owner_of(h_ins);
        assert_eq!(snap_json.edges.iter().filter(|e| matches!(e, WebSnapEdge::Segment { owner, .. } | WebSnapEdge::Arc { owner, .. } if *owner == i_own)).count(), 1);
        assert_eq!(snap_json.ends.iter().filter(|e| e.owner == owner_of(h_spline)).count(), 2);

        let (seg_off, decoded) = parse_snap_binary_roundtrip(idx.snap_binary());
        assert_eq!((seg_off % 8, &decoded.layers, &decoded.objects, &decoded.ends), (0, &snap_json.layers, &snap_json.objects, &snap_json.ends));
        let split_edges = |edges: &[WebSnapEdge]| -> (Vec<_>, Vec<_>) {
            (edges.iter().filter(|e| matches!(e, WebSnapEdge::Segment { .. })).cloned().collect(), edges.iter().filter(|e| matches!(e, WebSnapEdge::Arc { .. })).cloned().collect())
        };
        assert_eq!(split_edges(&decoded.edges), split_edges(&snap_json.edges));
    }

    #[test]
    fn multi_viewport_paperspace_does_not_merge_entities_across_viewports() {
        let mut doc = CadDocument::new();
        let mut line = Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
        line.common.layer = "0".to_owned();
        doc.add_entity(EntityType::Line(line)).unwrap();
        let mut scene = crate::scene_ir::build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
        let mut vp_a = scene.entities[0].clone();
        vp_a.handle_hex = "2DA".to_owned();
        vp_a.space = "Layout1:VP2".to_owned();
        vp_a.bbox = [0.0, 0.0, 10.0, 1.0];
        vp_a.points = vec![[0.0, 0.0], [10.0, 0.0]];
        let mut vp_b = vp_a.clone();
        vp_b.space = "Layout1:VP3".to_owned();
        vp_b.bbox = [100.0, 0.0, 110.0, 1.0];
        vp_b.points = vec![[100.0, 0.0], [110.0, 0.0]];
        scene.entities = vec![vp_a, vp_b];
        let idx = build_web_sheet_index(&scene).unwrap();
        assert_eq!(idx.entity_count(), 2);
        let left = idx.query_at_with_mode([-5.0, -5.0, 20.0, 5.0], 10, true).unwrap();
        assert_eq!(left.entities.len(), 1);
        assert_eq!(left.entities[0].parts.len(), 1);
        assert_eq!(left.entities[0].space.as_deref(), Some("Layout1:VP2"));
        let right = idx.query_at_with_mode([95.0, -5.0, 115.0, 5.0], 10, true).unwrap();
        assert_eq!(right.entities.len(), 1);
        assert_eq!(right.entities[0].parts.len(), 1);
        assert_eq!(right.entities[0].space.as_deref(), Some("Layout1:VP3"));
        let partial = idx.query_at_with_mode([-5.0, -5.0, 5.0, 5.0], 10, true).unwrap();
        assert!(partial.entities.is_empty());
    }

    /// #1775: `/at` window (`inside=1`) needs every block part inside; crossing (`inside=0`) tests exact segments.
    #[test]
    fn query_at_window_needs_all_block_parts_and_crossing_uses_exact_segments() {
        let mut doc = CadDocument::new();
        let (mut br, br_h) = (BlockRecord::new("BIG_BLK"), doc.allocate_handle());
        br.handle = br_h;
        doc.block_records.add(br).unwrap();
        for (x0, y0, x1, y1) in [(5.0, 5.0, 15.0, 15.0), (900.0, 900.0, 1000.0, 1000.0)] {
            let mut part = Line::from_coords(x0, y0, 0.0, x1, y1, 0.0);
            (part.common.owner_handle, part.common.layer) = (br_h, "0".to_owned());
            doc.add_entity(EntityType::Line(part)).unwrap();
        }
        let h_ins = doc.add_entity(EntityType::Insert(Box::new(Insert::new("BIG_BLK", Vector3::ZERO)))).unwrap();
        let h_short = doc.add_entity(EntityType::Line(Line::from_coords(5.0, 10.0, 0.0, 15.0, 10.0, 0.0))).unwrap();
        let h_diag = doc.add_entity(EntityType::Line(Line::from_coords(0.0, 100.0, 0.0, 100.0, 0.0, 0.0))).unwrap();
        let scene = crate::scene_ir::build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
        let idx = build_web_sheet_index(&scene).unwrap();
        let hex = |h: acadrust::Handle| format!("{:X}", h.value());
        let picked = |bbox: [f64; 4], inside_only: bool| -> Vec<String> {
            let mut hs: Vec<String> =
                idx.query_at_with_mode(bbox, 10, inside_only).unwrap().entities.into_iter().map(|e| e.handle_hex).collect();
            hs.sort();
            hs
        };
        assert_eq!(picked([0.0, 0.0, 20.0, 20.0], true), vec![hex(h_short)]);
        let mut crossing = vec![hex(h_ins), hex(h_short)];
        crossing.sort();
        assert_eq!(picked([0.0, 0.0, 10.0, 10.0], false), crossing);
        assert_eq!(picked([45.0, 45.0, 55.0, 55.0], false), vec![hex(h_diag)]);
        assert!(picked([20.0, 20.0, 30.0, 30.0], false).is_empty());
    }

    #[test]
    fn canonical_hex_handle_and_snap_decode_guards() {
        assert_eq!(parse_canonical_hex_handle("0"), Some(0));
        assert_eq!(parse_canonical_hex_handle("A1F"), Some(0xA1F));
        assert_eq!(parse_canonical_hex_handle("00"), None);
        assert_eq!(parse_canonical_hex_handle("0A"), None);
        assert_eq!(parse_canonical_hex_handle("a1"), None);
        assert_eq!(parse_canonical_hex_handle(""), None);
        assert_eq!(parse_canonical_hex_handle("10000000000000000"), None);
        assert_eq!(parse_canonical_hex_handle("FFFFFFFFFFFFFFFF"), Some(u64::MAX));

        // Corrupt string table length (trailing byte inside declared string blob).
        let mut buf = encode_snap_binary_v1(&["0".to_owned()], &[], &[], &[]).unwrap();
        let bad_sl = (buf.len() - SNAP_HEADER_BYTES - 4 + 1) as u32;
        buf[28..32].copy_from_slice(&bad_sl.to_le_bytes());
        buf.push(0);
        assert!(decode_snap_binary_v1(&buf).is_err());

        // Large-coordinate directed rounding never admits a bbox that extends past the window.
        let mut pbuf = Vec::new();
        let rtc = 1.0e8_f64;
        pick_binary::push_rtc_bbox_for_test(&mut pbuf, [rtc + 10.0, 0.0, rtc + 10.3, 1.0], rtc, 0.0);
        let lo = f64::from(pick_binary::read_f32_le(&pbuf, 0, "test").unwrap()) + rtc;
        let hi = f64::from(pick_binary::read_f32_le(&pbuf, 8, "test").unwrap()) + rtc;
        assert!(lo <= rtc + 10.0 && hi >= rtc + 10.3);
    }
}
