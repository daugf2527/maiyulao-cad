//! AEC Double-Line Wall Virtual Doorway Closure & Room Usable Floor Area (D1).
//!
//! Solves architectural room area takeoff on real-world double-line walls with open
//! `500..2600 mm` doorway/window gaps:
//! 1. Detects parallel double-line wall pairs (`w ∈ [60, 500] mm`, overlap `>= 1.5 w`).
//! 2. Bridges colinear facing doorway gaps (corroborated by parallel track gaps, jamb caps,
//!    door swing `ARC`s, or door/window `INSERT`/TArch openings) with virtual closure segments.
//! 3. Nodes the combined wall + virtual-bridge planar graph, extracts minimal bounded interior
//!    room faces via a planar half-edge rotation system, filters out wall-thickness strips,
//!    subtracts interior column/shaft islands via `scene_ir::polygon_difference_components`,
//!    and binds interior room labels and `AxisGrid` engineering coordinates.

#[cfg(test)]
mod annotations;
mod room_name;

use crate::domains::aec::AxisGrid;
use crate::domains::aec_rooms_bridges::{
    cluster_heavy_lineweight_indices, detect_geometric_opening_hints, dist_pt_seg,
    filter_overhanging_gridlines, gap_crosses_confirmed_wall, has_col_seg_near,
    door_piers, has_opening_hint_near, quant_dir, single_line_door_bridges, OpeningHint, RawSeg, WallStrip,
};
use crate::domains::takeoff_defaults::{
    classify_entity_role, effective_room_closure_rules, is_segment_in_excluded_box,
    is_segment_on_axis_grid, opening_name_kind, read_insert_opening, read_opening_name,
    EntityRole, OpeningNameKind,
};
use crate::domains::tarch::{decode_tarch_entities, TarchDecodedEntity, TarchEntityKind};
use crate::doc_loader::load_cached_doc;
use crate::rot_xy;
use crate::rule_pack_ctx::MeasureUnits;
use crate::scene_ir::{
    contour_signed_area as poly_signed_area, polygon_centroid,
    boolean_polygons_i_overlay, polygon_difference_components, polygon_intersection_shapes,
    BooleanPolygonsResult, OverlayPolygon, PolygonBoolOp, polyline_perimeter, NormalizedScene,
};
use acadrust::CadDocument;
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use serde::Serialize;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

#[derive(Debug, Clone, Serialize)]
pub struct VirtualRoom {
    pub id: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub labels: Vec<String>,
    pub area_cad: f64,
    /// Sum of the final exterior areas, before deducting enclosed holes. An embedded
    /// column changes an exterior, while a freestanding column only changes net area.
    pub gross_area_cad: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area_m2: Option<f64>,
    pub perimeter_cad: f64,
    pub centroid: [f64; 2],
    pub bbox: [f64; 4],
    /// Largest component for single-polygon clients. Use net_polygons for totals.
    pub vertices: Vec<[f64; 2]>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub net_polygons: Vec<OverlayPolygon>,
    /// Canonical net geometry shared by measurement, drawing, rendering evidence, and writeback.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub geometry: Option<cad_kernel::CanonicalGeometry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area_evidence: Option<Box<RoomAreaEvidence>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub holes: Vec<Vec<[f64; 2]>>,
    pub virtual_bridges_used: usize,
    pub subtracted_islands: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub axis_location: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_handles: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_layers: Vec<String>,
}

pub use crate::area_evidence::{RoomAreaEvidence, RoomEdgeSource, RingSources};
use crate::area_evidence::{canonical_hatch_entities, GeneratedBoundary};

impl RingSources {
    fn entity(row: usize) -> Self {
        Self { scene_rows: BTreeSet::from([row]), ..Self::default() }
    }

    fn strip(strip: &WallStrip) -> Self {
        Self {
            scene_rows: strip.source_pair.into_iter().flatten().flatten().collect(),
            generated: Some(if strip.source_pair.is_some() { GeneratedBoundary::WallPair } else { GeneratedBoundary::VirtualBridge }),
            strip: Some(Box::new(strip.geometry())),
            ..Self::default()
        }
    }
}

impl VirtualRoom {
    /// Validate that all serialized geometry projections are derived from the
    /// same canonical result before a report leaves the extraction pipeline.
    pub(crate) fn validate_geometry_contract(&self) -> bool {
        let Some(geometry) = self.geometry.as_ref() else {
            return false;
        };
        let Some(evidence) = self.area_evidence.as_deref() else {
            return false;
        };
        if evidence.canonical() != geometry {
            return false;
        }
        let polygons = RoomAreaEvidence::overlay_polygons_from_canonical(geometry);
        if polygons.is_empty() || polygons != self.net_polygons {
            return false;
        }
        let Some(components) = geometry.polygon_components() else {
            return false;
        };
        let Some(primary) = components.first() else {
            return false;
        };
        if primary.exterior != self.vertices || primary.holes != self.holes {
            return false;
        }
        let (perimeter, area) = cad_kernel::canonical_geometry_metrics(geometry);
        let gross = canonical_gross_area(components);
        if !area.is_finite()
            || !perimeter.is_finite()
            || !gross.is_finite()
            || r2(area) != self.area_cad
            || r2(perimeter) != self.perimeter_cad
            || r2(gross) != self.gross_area_cad
        {
            return false;
        }
        true
    }

    /// A drawing batch returns these IDs alongside the verified output handles.
    /// The identifiers are local to this report and ordered like net_polygons.
    pub fn hatch_entities(&self, layer: &str) -> Vec<serde_json::Value> {
        self.geometry
            .as_ref()
            .map_or_else(Vec::new, |geometry| canonical_hatch_entities(self.id, geometry, layer, 1.))
    }

    pub(super) fn contains(&self, pt: [f64; 2]) -> bool {
        self.geometry
            .as_ref()
            .and_then(cad_kernel::CanonicalGeometry::polygon_components)
            .is_some_and(|polygons| polygons.iter().any(|polygon| {
                point_in_poly(pt, &polygon.exterior)
                    && !polygon.holes.iter().any(|hole| point_in_poly(pt, hole))
            }))
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DoorOpeningItem {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
    pub clear_width_mm: f64,
    pub source: &'static str,
    pub xy: [f64; 2],
}

fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

#[derive(Debug, Clone, Serialize)]
pub struct VirtualRoomsReport {
    pub unit_to_mm: f64,
    pub unit_inferred: bool,
    /// Scale source from `scale_consensus` (or `"insunits"` / `"inferred"`), kept off the wire
    /// so `measure --rooms` can exclude `explicit_override` from `base_unit` elicitation.
    #[serde(skip)]
    pub scale_source: String,
    pub area_m2_unavailable_reason: Option<&'static str>,
    pub wall_pairs_detected: usize,
    pub virtual_bridges_inserted: usize,
    pub virtual_rooms: Vec<VirtualRoom>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub virtual_rooms_total_area_m2: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub door_openings: Vec<DoorOpeningItem>,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub segments_filtered: usize,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub door_openings_truncated: bool,
    #[serde(flatten)]
    pub degradation: cad_kernel::DegradationMeta,
}

fn r2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn r3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

/// Gross area of a room's canonical net geometry: every component's exterior contour with its
/// enclosed holes filled. An embedded column notches an exterior and reduces it; a freestanding
/// column only opens a hole, so it changes the net area and leaves the gross area unchanged.
fn canonical_gross_area(polygons: &[cad_kernel::CanonicalPolygon]) -> f64 {
    polygons
        .iter()
        .map(|polygon| cad_kernel::geom2d::contour_signed_area(&polygon.exterior).abs())
        .sum()
}

#[derive(Clone)]
struct DoorArc {
    center: [f64; 2],
    radius: f64,
    start_pt: [f64; 2],
    end_pt: [f64; 2],
}

#[derive(Clone)]
struct RoomText {
    text: String,
    name_line: Option<Box<str>>,
    name_score: i32,
    xy: [f64; 2],
}

// `inside` is sorted best first. Compare whole annotations, not the line chosen
// as a name: BEDROOM / HRWD FLOOR and BEDROOM / CARPET name the same kind of
// room, but they are two annotations competing for one face.
fn has_competing_annotation(inside: &[(&RoomText, i32, f64)]) -> bool {
    inside.first().is_some_and(|best| {
        inside.iter().any(|other| other.1 == best.1 && other.0.text.trim() != best.0.text.trim())
    })
}

fn ensure_ccw(mut pts: Vec<[f64; 2]>) -> Vec<[f64; 2]> {
    if poly_signed_area(&pts) < 0.0 {
        pts.reverse();
    }
    pts
}

/// Net area of the largest connected part of a `polygon_difference_components` result.
///
/// That producer ranks its parts by `cad_kernel::geom2d::shape_net_area` in its local frame
/// (`origin` subtracted), largest first, and `net_sample` and the published `vertices` take
/// `polygons[0]` as the room's primary part. The gate takes that same `polygons[0]` without
/// re-ranking, and measures it with the same function on the world-coordinate rings the
/// producer returns. The shoelace sum there is anchored at each ring's first vertex, so the
/// value agrees with the producer's local-frame score to roundoff at any world offset.
///
/// A room is a connected region, so the minimum room area is a per-part gate: disjoint parts
/// that each fall short of it (the t x t wall flesh left at trimmed double-line wall junctions
/// and outside corners, #1276) are not a room however many of them one face carries.
fn largest_part_area(result: &BooleanPolygonsResult) -> f64 {
    match result.polygons.as_slice() {
        [] => 0.0,
        [_] => result.area,
        [part, ..] => {
            let rings: Vec<Vec<[f64; 2]>> = std::iter::once(part.exterior.clone())
                .chain(part.holes.iter().cloned())
                .collect();
            cad_kernel::geom2d::shape_net_area(&rings)
        }
    }
}

/// Whether a face dropped by the per-part area gate carries a room-name text in one of its
/// parts (inside the part's exterior, outside its holes). Dropping such a face loses a name
/// the drawing gave it, so the caller reports it in `degradation` instead of only tracing it.
/// Texts that could not name a room (dimensions, numbers, column tags: `name_score <= 0`)
/// are left out, the same bar a kept room's `name` uses.
fn parts_carry_room_name(
    result: &BooleanPolygonsResult,
    room_texts: &[RoomText],
    text_tree: &RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
) -> bool {
    result.polygons.iter().any(|part| {
        let bb = poly_bbox(&part.exterior);
        text_tree
            .locate_in_envelope_intersecting(AABB::from_corners([bb[0], bb[1]], [bb[2], bb[3]]))
            .map(|nb| &room_texts[nb.data])
            .any(|rt| {
                rt.name_score > 0
                    && point_in_poly(rt.xy, &part.exterior)
                    && !part.holes.iter().any(|hole| point_in_poly(rt.xy, hole))
            })
    })
}

fn net_sample(result: &BooleanPolygonsResult, origin: [f64; 2]) -> Option<[f64; 2]> {
    let shape = result.polygons.first()?;
    let local = |ring: &Vec<[f64; 2]>| geo::LineString::from_iter(
        ring.iter().map(|p| [p[0] - origin[0], p[1] - origin[1]]),
    );
    let polygon = geo::Polygon::new(local(&shape.exterior), shape.holes.iter().map(local).collect());
    room_sample(&polygon).map(|p| [p.x() + origin[0], p.y() + origin[1]])
}

#[cfg(test)]
fn is_room_name_candidate(s: &str) -> i32 {
    room_label_score(s, LabelUse::Name(None))
}

const EXPLICIT_NAME_SCORE: i32 = 100;

#[derive(Clone, Copy)]
enum LabelUse<'a> {
    Name(Option<&'a cad_plugin_api::RoomLabelRules>),
    PlanEvidence,
}

const ROOM_ATTRIBUTE_SUFFIXES: &[&str] = &[
    "净高度", "净高", "面积", "做法", "层高", "编号", "名称", "高度", "体积",
    "备注", "说明", "统计", "合计", "小计", "净空", "数量", "序号", "类别",
    "等级", "系数", "限值", "指标",
];

const EN_ROOM_WORDS: &[&str] = &[
    "BEDROOM", "LIVING", "KITCHEN", "BATH", "TOILET", "WC", "OFFICE", "MEETING", "CONF",
    "CORRIDOR", "HALL", "LOBBY", "BALCONY", "STUDY", "DINING", "STORAGE", "CLOSET",
    "ROOM", "STAIR", "ELEV", "MECH", "GARAGE", "FOYER", "LOUNGE", "SHOP",
    // Whole words behind the abbreviations above. A single annotation line is
    // matched word by word, so CONF must not stand in for CONFERENCE (and ELEV
    // must not admit ELEVATION) the way a substring would.
    "CONFERENCE", "MECHANICAL", "ELEVATOR", "BATHROOM",
];

fn is_room_word(token: &str) -> bool {
    let singular = token.strip_suffix(['S', 's']).filter(|stem| !stem.is_empty());
    EN_ROOM_WORDS.iter().any(|word| {
        token.eq_ignore_ascii_case(word) || singular.is_some_and(|stem| stem.eq_ignore_ascii_case(word))
    })
}

// ROOM alone completes the name on the line before it: CONFERENCE / ROOM is
// one wrapped name, not a room called ROOM.
fn is_room_head_line(line: &str) -> bool {
    let mut words = line.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty());
    words.next().is_some_and(|word| {
        word.eq_ignore_ascii_case("ROOM") || word.eq_ignore_ascii_case("ROOMS")
    }) && words.next().is_none()
}

// Words that make a line an instruction or a location note rather than a name:
// PROVIDE GRAB BARS AT EVERY TOILET ends in a room word but names no room.
const NOTE_WORDS: &[&str] = &[
    "AT", "ON", "IN", "TO", "BY", "FOR", "FROM", "WITH", "ALL", "EVERY", "EACH", "ANY",
    "PROVIDE", "PROVIDED", "INSTALL", "INSTALLED", "REQUIRED", "VERIFY", "SHALL", "MUST",
    "TYP", "NOTE", "NOTES",
];

// Whitespace words with surrounding punctuation removed, so WALK-IN stays one
// word and TYP. reads as TYP.
fn reads_as_note(line: &str) -> bool {
    line.split_whitespace()
        .map(|word| word.trim_matches(|c: char| !c.is_alphanumeric()))
        .any(|word| NOTE_WORDS.iter().any(|note| word.eq_ignore_ascii_case(note)))
}

// A line wrapped above a room word that only qualifies it, such as MASTER or
// WALK-IN: it has letters, is neither a name by itself nor a number, an area,
// an attribute or a note.
fn is_name_qualifier(line: &str, usage: LabelUse<'_>) -> bool {
    line.chars().any(char::is_alphabetic)
        && line.chars().all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '\'' | '&' | '/'))
        && !reads_as_note(line)
        && (1..EXPLICIT_NAME_SCORE).contains(&score_room_text(line, usage, true))
}

// Names keep the 24-character limit of single-line labels; CR is not counted.
fn fits_room_name(name: &str) -> bool {
    name.chars().filter(|&c| c != '\r').count() <= 24
}

// The lines are trimmed slices of `text`; return the text that spans both.
fn span_lines<'a>(text: &'a str, first: &str, last: &str) -> &'a str {
    let start = first.as_ptr() as usize - text.as_ptr() as usize;
    let end = last.as_ptr() as usize - text.as_ptr() as usize + last.len();
    &text[start..end]
}

// Drawing references can wrap across MTEXT lines. Ignore the reference and
// its continuation, but keep a room name that preceded it.
fn starts_room_reference(line: &str) -> bool {
    let mut words = line
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty());
    let Some(first) = words.next() else {
        return false;
    };
    first.eq_ignore_ascii_case("SEE")
        || (first.eq_ignore_ascii_case("REFER")
            && words.clone().next().is_none_or(|word| word.eq_ignore_ascii_case("TO")))
        || words
            .next_back()
            .unwrap_or(first)
            .eq_ignore_ascii_case("SCHEDULE")
}

// Keep the decoded entity in labels. A strong line can name the room without
// admitting arbitrary fragments of a long note via the short-label fallback.
fn room_label_candidate<'a>(s: &'a str, usage: LabelUse<'_>) -> (&'a str, i32) {
    let text = s.trim();
    if text.contains('\n') {
        if let LabelUse::Name(Some(rules)) = usage {
            match rules.name_preference(text) {
                Some(false) => return (text, -5),
                Some(true) if text.chars().count() <= 24 => return (text, EXPLICIT_NAME_SCORE),
                _ => {}
            }
        }
        // First match wins ties. Project choices take precedence over built-in words.
        let mut first = None;
        let mut excluded = false;
        let use_lexicon = !crate::domain_lexicons_disabled();
        // A schedule title can wrap before the word that identifies it.
        let mut heading = text.split_whitespace();
        let mut in_reference = use_lexicon
            && ["ROOM", "FINISH", "SCHEDULE"].iter().all(|word| {
                heading.next().is_some_and(|token| token.eq_ignore_ascii_case(word))
            });
        let lines: Vec<&str> = text.lines().map(str::trim).filter(|s| !s.is_empty()).collect();
        // The kept line just before the current one, which a bare ROOM completes.
        let mut previous: Option<&str> = None;
        for (index, &line) in lines.iter().enumerate() {
            let preference = match usage {
                LabelUse::Name(Some(rules)) => rules.name_preference(line),
                _ => None,
            };
            if use_lexicon && !in_reference && starts_room_reference(line) {
                in_reference = true;
            }
            if preference == Some(false) || (in_reference && preference.is_none()) {
                excluded = true;
                previous = None;
                continue;
            }
            let score = score_room_text(line, usage, true);
            if score == EXPLICIT_NAME_SCORE {
                if preference == Some(true) {
                    return (line, score);
                }
                if first.is_none() {
                    let (mut start, mut end) = (line, line);
                    if use_lexicon {
                        // CONFERENCE / ROOM: a name takes the bare ROOM wrapped below it.
                        if !is_room_head_line(line) {
                            if let Some(&after) = lines.get(index + 1).filter(|l| is_room_head_line(l)) {
                                end = after;
                            }
                        }
                        // MASTER / BEDROOM and GUEST / BEDROOM are two rooms, not two
                        // called BEDROOM, and STAFF / ROOM is not a room called ROOM: keep
                        // the qualifier wrapped onto the line above. A bare ROOM takes the
                        // same qualifier, never a note, a number, an area or an attribute,
                        // and never past the label length.
                        if let Some(before) = previous.filter(|l| is_name_qualifier(l, usage)) {
                            if fits_room_name(span_lines(text, before, end)) {
                                start = before;
                            }
                        }
                    }
                    first = Some((span_lines(text, start, end), score));
                }
            }
            previous = Some(line);
        }
        // Wrapping a column header must not turn its first line into a room name.
        // A numeric area or a finish description is not a standalone attribute.
        if !crate::domain_lexicons_disabled()
            && text.lines().next_back().is_some_and(|last| ROOM_ATTRIBUTE_SUFFIXES.contains(&last.trim()))
        {
            return (text, -5);
        }
        if let Some(candidate) = first {
            return candidate;
        }
        if excluded {
            return (text, -5);
        }
    }
    (text, room_label_score(text, usage))
}

// A level or finish can support single-line room detection without
// becoming the name of the room. Evidence never consults project rules.
fn room_label_score(s: &str, usage: LabelUse<'_>) -> i32 {
    score_room_text(s, usage, false)
}

fn score_room_text(s: &str, usage: LabelUse<'_>, split_line: bool) -> i32 {
    let t = s.trim();
    if t.is_empty() {
        return -10;
    }
    if t.chars().count() > 24 {
        // Only a short noun phrase ending in a complete room word may name a room,
        // never a substring such as ROOM in MUSHROOM or a keyword in a sentence:
        // SEE ENLARGED PLAN FOR TOILET and PROVIDE GRAB BARS AT EVERY TOILET are notes.
        // Long text is never wall evidence, so the geometric gate stays as it was.
        let mut words = t.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty());
        let terminal = words.next_back().unwrap_or_default();
        let word_count = t.split_whitespace().filter(|w| w.chars().any(char::is_alphabetic)).count();
        let cites_reference = || {
            starts_room_reference(t)
                || t.split(|c: char| !c.is_alphanumeric())
                    .any(|w| w.eq_ignore_ascii_case("SEE") || w.eq_ignore_ascii_case("REFER"))
        };
        if t.contains('\n') || crate::domain_lexicons_disabled()
            || matches!(usage, LabelUse::PlanEvidence)
            || word_count > 5 || !is_room_word(terminal) || reads_as_note(t) || cites_reference()
        {
            return -10;
        }
    }
    // Project rules are explicit, so they run before the built-in shape heuristics
    // below: a declared name such as `WC`, `B1` or `101` must not be dropped by them.
    // Never use a name preference to admit or discard room geometry.
    if let LabelUse::Name(Some(rules)) = usage {
        if let Some(prefer) = rules.name_preference(t) {
            return if prefer { EXPLICIT_NAME_SCORE } else { -5 };
        }
    }
    // Reject pure numbers, dimensions, area strings like "12.5m2", or axis single letters
    if t.chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | ' ' | '×' | 'x' | 'X' | '°'))
    {
        return -10;
    }
    let up = t.to_ascii_uppercase();
    if up.ends_with("M2") || up.ends_with("M²") || up.ends_with("MM") || t.contains('㎡') {
        return -5;
    }
    if t.len() <= 2 && t.chars().all(|c| c.is_ascii_alphanumeric()) {
        return -4;
    }
    // Ablatable architectural room keyword boost (Tier 4)
    if !crate::domain_lexicons_disabled() {
        if ROOM_ATTRIBUTE_SUFFIXES.iter().any(|sf| t.ends_with(sf)) {
            return -5;
        }
        // A line taken out of a longer annotation must not be a sentence fragment
        // such as GRAB BARS AT / EVERY TOILET.
        if split_line && reads_as_note(t) {
            return -5;
        }
        let cn_specific = [
            "卧", "客厅", "起居", "餐厅", "厨房", "厨", "卫", "浴", "阳台", "书房", "储藏",
            "玄关", "过道", "走道", "走廊", "门厅", "大堂", "办公", "会议", "电梯", "楼梯",
            "机房", "配电", "设备", "茶水", "衣帽", "车库", "教室", "病房", "大厅",
        ];
        if cn_specific.iter().any(|k| t.contains(k)) {
            crate::rule_telemetry::record_hit("aec_rooms.room_name_keyword");
            return EXPLICIT_NAME_SCORE;
        }
        // Generic single-char room nouns must terminate the room name (allowing only trailing
        // ASCII qualifiers or parenthetical tags like "(男)" / "（大）"), never matching mid-word
        // inside column headers such as "空间净高度" or "房间面积".
        let cn_generic_suffix = ["间", "室", "厅", "房", "库"];
        let matches_generic_suffix = cn_generic_suffix.iter().any(|k| {
            t.match_indices(k).any(|(idx, matched)| {
                let rest = t[idx + matched.len()..].trim_start();
                rest.is_empty()
                    || rest.starts_with('(')
                    || rest.starts_with('（')
                    || rest.chars().all(|c| {
                        c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ' ' | '#')
                    })
            })
        });
        if matches_generic_suffix {
            crate::rule_telemetry::record_hit("aec_rooms.room_name_keyword");
            return EXPLICIT_NAME_SCORE;
        }
        // Match whole English room words in both single-line and multi-line labels so
        // substrings such as SHALLOW/BROOM/MUSHROOM/SHOPPING never score as room keywords.
        if t.split(|c: char| !c.is_alphanumeric()).any(is_room_word) {
            crate::rule_telemetry::record_hit("aec_rooms.room_name_keyword");
            return EXPLICIT_NAME_SCORE;
        }
        // Prevent bare single-char generic nouns followed by non-ASCII words (e.g. "空间净高度",
        // "房间类型") from leaking through the structural fallback below.
        let has_midword_generic = cn_generic_suffix.iter().any(|k| {
            t.match_indices(k).any(|(idx, matched)| {
                let rest = t[idx + matched.len()..].trim_start();
                !rest.is_empty()
                    && !rest.starts_with('(')
                    && !rest.starts_with('（')
                    && rest.chars().any(|c| !c.is_ascii())
            })
        });
        if has_midword_generic {
            return -5;
        }
    }
    // Structural fallback (lexicon-free): short non-numeric CJK or multi-letter word
    if t.chars().any(|c| !c.is_ascii()) {
        return 25;
    }
    if t.chars().filter(|c| c.is_ascii_alphabetic()).count() >= 3 {
        return 15;
    }
    0
}

fn poly_bbox(pts: &[[f64; 2]]) -> [f64; 4] {
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    for p in pts {
        x0 = x0.min(p[0]);
        y0 = y0.min(p[1]);
        x1 = x1.max(p[0]);
        y1 = y1.max(p[1]);
    }
    [x0, y0, x1, y1]
}

fn poly_centroid(pts: &[[f64; 2]]) -> [f64; 2] {
    if poly_signed_area(pts).abs() <= 1e-12 {
        let bb = poly_bbox(pts);
        return [0.5 * (bb[0] + bb[2]), 0.5 * (bb[1] + bb[3])];
    }
    polygon_centroid(pts)
}

#[inline]
fn point_in_poly(pt: [f64; 2], poly: &[[f64; 2]]) -> bool {
    crate::scene_ir::point_in_polygon(pt[0], pt[1], poly)
}

// Use the centroid when it belongs to the net room. A shaft or a concave
// wall can exclude it, even when it lies inside the exterior ring.
fn room_sample(poly: &geo::Polygon<f64>) -> Option<geo::Point<f64>> {
    use geo::{BoundingRect, Centroid, Contains, InteriorPoint, MapCoords};
    poly.centroid().filter(|p| poly.contains(p))
        .or_else(|| {
            // Equal scanline spans can swap order after a UCS round trip.
            // Stabilize only the fallback probe, then check the original net polygon.
            let bb = poly.bounding_rect()?;
            let step = bb.width().max(bb.height()) * 1e-10;
            if !(step > 0.0) { return None; }
            let snapped = poly.map_coords(|c| geo::Coord {
                x: ((c.x - bb.min().x) / step).round(),
                y: ((c.y - bb.min().y) / step).round(),
            });
            let p = snapped.interior_point()?;
            let probe = geo::Point::new(p.x() * step + bb.min().x, p.y() * step + bb.min().y);
            poly.contains(&probe).then_some(probe)
        })
        .or_else(|| poly.interior_point().filter(|p| poly.contains(p)))
}

fn poly_interior_point(poly: &[[f64; 2]]) -> [f64; 2] {
    let c = poly_centroid(poly);
    if point_in_poly(c, poly) {
        return c;
    }
    let ring = geo::LineString::from_iter(poly.iter().copied());
    room_sample(&geo::Polygon::new(ring, vec![])).map_or(c, |p| [p.x(), p.y()])
}

/// A connected box that misses the complete ring boundary lies on just one side
/// of the ring. A single vertex is then sufficient to classify the whole island.
/// Keep uncertain contacts (including edge-only crossings) for the real overlay.
fn island_outside_net_room(
    face: &[[f64; 2]],
    children: &[&[[f64; 2]]],
    vertex: [f64; 2],
    bbox: [f64; 4],
) -> bool {
    use crate::scene_ir::polygon_edges_intersect_bbox;
    if !point_in_poly(vertex, face) && !polygon_edges_intersect_bbox(face, bbox) {
        return true;
    }
    children.iter().any(|child| {
        point_in_poly(vertex, child) && !polygon_edges_intersect_bbox(child, bbox)
    })
}

/// A sloping wall can cut the island's axis-aligned box without touching the island.
/// When exactly one ring edge meets the box, that edge is a chord of the box and no other
/// part of the ring enters it, so each side of the chord within the box lies wholly inside
/// or wholly outside the ring. The ring's winding names the outer side, so an island strictly
/// beyond the chord is outside even in a concave room, and the test costs one edge scan
/// instead of one orientation per ring vertex. A corner or jog (two edges) keeps clipping.
fn separated_by_room_edge(face: &[[f64; 2]], face_ccw: bool, island: &PrecompIsland<'_>) -> bool {
    use cad_kernel::orient2d;
    use geo::Intersects;

    let [x0, y0, x1, y1] = island.bb;
    let rect = geo::Rect::new([x0, y0], [x1, y1]);
    let mut chord = None;
    for (&a, &b) in face.iter().zip(face.iter().cycle().skip(1)) {
        if rect.intersects(&geo::Line::new(a, b)) && chord.replace((a, b)).is_some() {
            return false;
        }
    }
    let Some((a, b)) = chord else { return false };
    // The room lies left of every edge of a counter-clockwise ring. Strict separation keeps
    // even a single touching corner, and a degenerate edge separates nothing.
    let outward = if face_ccw { -1.0 } else { 1.0 };
    !island.poly.is_empty()
        && island.poly.iter().all(|&q| {
            let d = orient2d(a, b, q) * outward;
            d.is_finite() && d > 0.0
        })
}

/// Only a child that already removes the *whole* island can own it. A column may
/// cross the child's wall even when its interior point is well inside that child.
fn covered_by_child(
    children: &[&[[f64; 2]]],
    ring: &[[f64; 2]],
    sample: [f64; 2],
    bounds: [f64; 4],
) -> bool {
    use geo::Contains;
    children.iter().any(|&child| {
        if !point_in_poly(sample, child) {
            return false;
        }
        if !crate::scene_ir::polygon_edges_intersect_bbox(child, bounds) {
            return true;
        }
        // Most crossings protrude past the child's box. For a concave child, or a
        // column flush with the wall, check the ring including the intervening edges.
        let [x0, y0, x1, y1] = poly_bbox(child);
        if bounds[0] < x0 || bounds[1] < y0 || bounds[2] > x1 || bounds[3] > y1 {
            return false;
        }
        let polygon = |pts: &[[f64; 2]]| geo::Polygon::new(
            geo::LineString::from_iter(pts.iter().copied()), vec![],
        );
        polygon(child).contains(&polygon(ring))
    })
}

/// Decide whether a column/shaft island that crosses room ring `face` (embedded in, straddling,
/// or at the corner of a wall) is an interior obstacle of this room.
///
/// The island is clipped to the room only to measure its in-room part; the caller subtracts
/// the unmodified source ring. The canonical difference `face \ island` already confines the
/// subtraction to the room, and the room's area evidence must replay and verify against the
/// exact source ring (see `RoomAreaEvidence::verify_island_inputs`), so a clipped copy would
/// detach the hole from its provenance.
///
/// Returns the area of the in-face part when the island obstructs the room, and `None` when the
/// mean thickness `2A/P` of that part does not exceed `snap_tol` (a column merely flush with, or
/// overlapping the wall face by drafting noise), or that part lies wholly inside a direct child
/// face that is already subtracted.
fn island_obstructs_room(
    ipoly: &[[f64; 2]],
    face: &[[f64; 2]],
    origin: [f64; 2],
    snap_tol: f64,
    child_polys: &[&[[f64; 2]]],
) -> Option<f64> {
    let inside = polygon_intersection_shapes(ipoly, face, origin);
    let inside_perim: f64 = inside
        .shapes
        .iter()
        .flat_map(|sh| sh.iter())
        .map(|ring| polyline_perimeter(ring, true))
        .sum();
    if !(inside.net_area > 0.0 && 2.0 * inside.net_area > snap_tol * inside_perim) {
        return None;
    }
    let obstructs = child_polys.is_empty()
        || !inside.shapes.iter().all(|sh| {
            let pc = poly_interior_point(&sh[0]);
            covered_by_child(child_polys, &sh[0], pc, poly_bbox(&sh[0]))
        });
    obstructs.then_some(inside.net_area)
}

/// Whether an island's in-room part (`in_room_area`) covers the whole room face up to a boundary
/// band no thicker than `snap_tol`, i.e. `area(face \ island) <= snap_tol * perimeter(face)`.
///
/// Such an island is the room's own outline rather than an obstacle inside it: a closed
/// wall-layer ring drawn on (or around) a small room, a fill of the whole room, or an
/// unconfirmed-wall face of the same cell. Subtracting it would erase the room. This is a
/// coincidence test at the drawing's snap tolerance, not a size cap: every other island already
/// admitted by `[min_island_area_m2, max_island_area_m2]` is subtracted by its in-room part
/// whatever its share of the room, so the net area never jumps back to the gross area as an
/// obstacle grows (#1249).
fn island_coincides_with_room(
    gross_area: f64,
    in_room_area: f64,
    room_perim: f64,
    snap_tol: f64,
) -> bool {
    gross_area - in_room_area <= snap_tol * room_perim
}

const ISLAND_DEDUP_REL_AREA_TOL: f64 = 1e-3;

struct PrecompIsland<'a> {
    poly: &'a [[f64; 2]],
    sources: Option<&'a RingSources>,
    area: f64,
    bb: [f64; 4],
    centroid: [f64; 2],
    ic: [f64; 2],
}

/// Whether every vertex of `src` lies within `tol` of the closed ring `target`.
///
/// Consecutive vertices of two copies of one ring sit on the same or neighbouring edges of the
/// other (either winding), so each search starts at the previous hit and widens both ways. A
/// matching pair therefore costs about `O(|src| + |target|)` and a mismatch stops after one full
/// sweep, which keeps the check exact for densified (arc / spline) rings of any vertex count.
fn poly_vertices_near_boundary(src: &[[f64; 2]], target: &[[f64; 2]], tol: f64) -> bool {
    let n = target.len();
    if n < 2 {
        return false;
    }
    let near = |p: [f64; 2], i: usize| dist_pt_seg(p, target[i], target[(i + 1) % n]) <= tol;
    let mut hint = 0usize;
    src.iter().all(|&p| {
        let hit = (0..=n / 2).find_map(|k| {
            let fwd = (hint + k) % n;
            if near(p, fwd) {
                return Some(fwd);
            }
            let back = (hint + n - k) % n;
            near(p, back).then_some(back)
        });
        match hit {
            Some(i) => {
                hint = i;
                true
            }
            None => false,
        }
    })
}

fn is_duplicate_island(a: &PrecompIsland<'_>, b: &PrecompIsland<'_>, pos_tol: f64) -> bool {
    let dist = (a.centroid[0] - b.centroid[0]).hypot(a.centroid[1] - b.centroid[1]);
    if !dist.is_finite() || dist > pos_tol {
        return false;
    }
    if (0..4).any(|k| (a.bb[k] - b.bb[k]).abs() > pos_tol) {
        return false;
    }
    let area_ref = a.area.max(b.area);
    if (a.area - b.area).abs() > area_ref * ISLAND_DEDUP_REL_AREA_TOL {
        return false;
    }
    // Centroid, bbox and area are only a signature: distinct shapes (e.g. orthogonal bars at
    // 45 deg) can share all three, so a copy is confirmed on the boundaries themselves.
    poly_vertices_near_boundary(a.poly, b.poly, pos_tol)
        && poly_vertices_near_boundary(b.poly, a.poly, pos_tol)
}

/// Shared continuous-tolerance deduplication core used by both source-tracked
/// room islands and the geometric unit tests.
fn dedup_island_entries<'a>(
    entries: impl IntoIterator<Item = (&'a [f64; 2], &'a [[f64; 2]], Option<&'a RingSources>)>,
    min_island_area_cad: f64,
    snap_tol: f64,
) -> Vec<PrecompIsland<'a>> {
    let pos_tol = if snap_tol.is_finite() && snap_tol > 0.0 {
        snap_tol
    } else {
        0.0
    };
    let mut kept: Vec<PrecompIsland<'a>> = Vec::new();
    let mut centroid_tree: RTree<GeomWithData<Rectangle<[f64; 2]>, usize>> = RTree::new();
    for (_first, ipoly, sources) in entries {
        if ipoly.len() < 3
            || ipoly
                .iter()
                .any(|p| !p[0].is_finite() || !p[1].is_finite())
        {
            continue;
        }
        let iarea = poly_signed_area(ipoly).abs();
        if !iarea.is_finite() || iarea < min_island_area_cad {
            continue;
        }
        let ibb = poly_bbox(ipoly);
        let centroid = poly_centroid(ipoly);
        if !ibb.iter().all(|v| v.is_finite())
            || !centroid[0].is_finite()
            || !centroid[1].is_finite()
        {
            continue;
        }
        let ic = if point_in_poly(centroid, ipoly) {
            centroid
        } else {
            poly_interior_point(ipoly)
        };
        let cand = PrecompIsland {
            poly: ipoly,
            sources,
            area: iarea,
            bb: ibb,
            centroid,
            ic,
        };
        let coord_ulp = centroid[0].abs().max(centroid[1].abs()).max(1.0) * (16.0 * f64::EPSILON);
        let query_pad = (pos_tol * 1.5).max(coord_ulp);
        let env = AABB::from_corners(
            [centroid[0] - query_pad, centroid[1] - query_pad],
            [centroid[0] + query_pad, centroid[1] + query_pad],
        );
        let duplicate = centroid_tree
            .locate_in_envelope_intersecting(env)
            .any(|nb| is_duplicate_island(&kept[nb.data], &cand, pos_tol));
        if duplicate {
            continue;
        }
        let idx = kept.len();
        kept.push(cand);
        centroid_tree.insert(GeomWithData::new(
            Rectangle::from_corners(centroid, centroid),
            idx,
        ));
    }
    kept
}

/// Filter valid islands and deduplicate multi-source copies (closed polylines, solid hatches,
/// stitched `col_segs` faces) by continuous geometric tolerances instead of `round()` bucketing.
#[cfg(test)]
fn build_deduped_islands<'a>(
    island_polys: &'a [(Vec<[f64; 2]>, bool)],
    min_island_area_cad: f64,
    snap_tol: f64,
) -> Vec<PrecompIsland<'a>> {
    dedup_island_entries(
        island_polys.iter().filter_map(|(p, _)| Some((p.first()?, p.as_slice(), None))),
        min_island_area_cad,
        snap_tol,
    )
}

#[inline]
fn canonical_dir(a: [f64; 2], b: [f64; 2]) -> Option<([f64; 2], [f64; 2], f64)> {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len = dx.hypot(dy);
    if !len.is_finite() || len <= 1e-6 {
        return None;
    }
    let (mut ux, mut uy) = (dx / len, dy / len);
    if uy < -1e-9 || (uy.abs() <= 1e-9 && ux < 0.0) {
        ux = -ux;
        uy = -uy;
    }
    Some(([ux, uy], [-uy, ux], len))
}

use crate::area_evidence::curves::{sample_projected_arc, wall_points};

/// Estimate CAD-unit search scale from `NormalizedScene` extents & text heights ONLY when
/// authoritative scale calibration is unavailable (`unit_inferred = true`, `area_m2 = None`).
fn estimate_geometric_unit_to_mm(scene: &NormalizedScene, note_to_m: Option<f64>) -> f64 {
    if let Some(m) = note_to_m.filter(|v| v.is_finite() && *v > 0.0) {
        return m * 1000.0;
    }
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    let mut text_heights: Vec<f64> = Vec::new();
    for e in &scene.entities {
        if e.occluded_by_wipeout || e.nonplot_in_source {
            continue;
        }
        if e.bbox[0].is_finite()
            && e.bbox[1].is_finite()
            && e.bbox[2].is_finite()
            && e.bbox[3].is_finite()
        {
            x0 = x0.min(e.bbox[0]);
            y0 = y0.min(e.bbox[1]);
            x1 = x1.max(e.bbox[2]);
            y1 = y1.max(e.bbox[3]);
        }
        if e.text.is_some() && e.height.is_finite() && e.height > 0.0 {
            text_heights.push(e.height);
        }
    }
    let sheet_diag = if x0.is_finite() && x1 >= x0 && y1 >= y0 {
        (x1 - x0).hypot(y1 - y0)
    } else {
        10_000.0
    };
    let has_real_texts = !text_heights.is_empty();
    let median_text_h = if text_heights.is_empty() {
        sheet_diag * 0.015
    } else {
        text_heights.sort_by(f64::total_cmp);
        text_heights[text_heights.len() / 2]
    };
    if sheet_diag <= 400.0 && median_text_h <= 2.0 {
        1000.0
    } else if has_real_texts && sheet_diag <= 1500.0 && median_text_h <= 15.0 {
        if median_text_h >= 2.0 { 10.0 } else { 1000.0 }
    } else {
        1.0
    }
}

/// Resolve authoritative room-takeoff scale via the single L2 scale consensus resolver
/// (`crate::scale_consensus::resolve_m_per_cad_with_scene_evidence`), returning `(unit_to_mm, unit_inferred, scale_source, context_conflict)`.
/// A unit in `units` goes before the one saved in the drawing context (`units.context_to_m`,
/// parsed like `--unit` when `units` was built); its scale is part of `unit_to_mm`.
///
/// The saved-unit check compares against the same whole-scene resolution this function
/// applies: room extraction calibrates on the whole scene and windows rooms afterwards, so a
/// region never changes which calibration the saved unit is measured against here.
fn resolve_scene_unit_to_mm(
    scene: &NormalizedScene,
    pack: Option<&cad_plugin_api::RulePack>,
    units: MeasureUnits,
) -> (f64, bool, String, bool) {
    let context_to_m = units.context_to_m;
    let raw_unit_mismatch = crate::detect_unit_mismatch_from_texts(
        scene.units.insunits_code,
        scene.unit_note_texts(false),
    );
    let declared_unit_vote = crate::detect_declared_unit_vote_from_texts(
        scene.unit_note_texts(false),
        false,
    );
    let local_dim_samples = scene.dim_samples_view(None);
    let scene_evidence =
        scene.host_scale_evidence(None, false)
            .with_rule_pack(pack);
    let (resolved, applied_scale, context_conflict) = crate::scene_ir::resolve_with_unit_context(
        units.to_m,
        context_to_m,
        units.scale,
        units.scale_from_context,
        scene.is_model_space,
        |unit, scale| crate::scale_consensus::resolve_m_per_cad_with_scene_evidence(
            unit,
            scale,
            scene.units.insunits_code,
            scene.units.to_meters,
            raw_unit_mismatch.as_ref(),
            &declared_unit_vote,
            &local_dim_samples,
            scene.pdf_scale_provenance.as_ref(),
            &scene_evidence,
        ),
    );
    let (resolved_to_m, _, source, reason, emit_conflict) = resolved;
    if let Some(m) = resolved_to_m.filter(|v| v.is_finite() && *v > 0.0) {
        return (m * 1000.0 * applied_scale.unwrap_or(1.0), false, source, context_conflict);
    }
    // Synthetic / dimension-free drawings with an explicit non-zero `$INSUNITS` header and
    // zero unit-note conflicts remain calibrated via `$INSUNITS` (while drawings with conflicting
    // dimensions, `$INSUNITS = 0`, or NTS notes fail closed with `unit_inferred = true`).
    let note_to_m = declared_unit_vote
        .verified_len_to_m()
        .or_else(|| raw_unit_mismatch.as_ref().map(|w| w.declared_scale_to_m));
    if reason.as_deref() == Some("no_calibrating_dimensions")
        && !emit_conflict
        && scene.units.insunits_code != 0
    {
        if let Some(hm) = scene.units.to_meters.filter(|v| v.is_finite() && *v > 0.0) {
            let note_conflicts = note_to_m.is_some_and(|nm| (nm - hm).abs() / hm > 0.02);
            if !note_conflicts {
                return (hm * 1000.0, false, "insunits".to_string(), context_conflict);
            }
        }
    }
    (estimate_geometric_unit_to_mm(scene, note_to_m), true, "inferred".to_string(), context_conflict)
}

type RoomSegment<'a> = ([f64; 2], [f64; 2], bool, Option<usize>, Option<&'a RawSeg>);
type ObstacleSegment = ([f64; 2], [f64; 2], Option<usize>);
type RoomFace = (Vec<[f64; 2]>, usize, RingSources);

fn extract_planar_minimal_faces(
    segments: &[RoomSegment<'_>],
    snap_tol: f64,
    min_seg_len: f64,
) -> Result<(Vec<RoomFace>, Option<String>), String> {
    let input: Vec<_> = segments.iter().map(|&(a, b, tag, _, _)| (a, b, tag)).collect();
    let (faces, abort) =
        crate::scene_ir::extract_tagged_faces_with_sources(&input, snap_tol, min_seg_len);
    if abort.as_deref().is_some_and(|r| r == "cancelled" || r.starts_with("Cancelled:")) {
        crate::cache_version::check_cancelled()?;
    }
    let faces = faces.into_iter().map(|face| {
        let mut sources = RingSources::default();
        for (edge, segment, interval) in face.contributors {
            let (a, b, virtual_bridge, scene_row, decoded) = segments[segment];
            sources.scene_rows.extend(scene_row);
            sources.edges.push(RoomEdgeSource {
                edge, scene_row, input: [a, b], interval, virtual_bridge,
                decoded: decoded.map(|s| (s.handle_hex.clone(), s.layer.clone())),
            });
        }
        (face.points, face.tagged_edge_count, sources)
    }).collect();
    Ok((faces, abort))
}

fn format_room_axis_location(
    grid: &AxisGrid,
    centroid: [f64; 2],
    bbox: [f64; 4],
    mm_to_unit: f64,
) -> Option<String> {
    if !grid.has_grid() {
        return None;
    }
    // Prefer exact bracketed grid span if axes bracket the room bbox cleanly,
    // e.g. "1-2轴 × A-B轴".
    let find_span = |axes: &[crate::domains::aec::AxisLine], lo: f64, hi: f64| -> Option<String> {
        if axes.len() < 2 {
            return None;
        }
        let mut sorted: Vec<&crate::domains::aec::AxisLine> = axes.iter().collect();
        sorted.sort_by(|a, b| a.coord.total_cmp(&b.coord));
        let tol = ((hi - lo) * 0.25).max(300.0 * mm_to_unit);
        let left = sorted
            .iter()
            .rev()
            .find(|ax| ax.coord <= lo + tol)
            .or_else(|| sorted.first());
        let right = sorted
            .iter()
            .find(|ax| ax.coord >= hi - tol)
            .or_else(|| sorted.last());
        match (left, right) {
            (Some(l), Some(r)) if l.label != r.label => Some(format!("{}-{}", l.label, r.label)),
            (Some(l), _) => Some(l.label.clone()),
            _ => None,
        }
    };
    if let (Some(xs), Some(ys)) = (
        find_span(&grid.x_axes, bbox[0], bbox[2]),
        find_span(&grid.y_axes, bbox[1], bbox[3]),
    ) {
        return Some(format!("{xs}轴 × {ys}轴"));
    }
    grid.locate_point(centroid[0], centroid[1])
        .map(|l| l.description)
}

/// Deterministic operation-count limits for [`extract_rooms_on_layers_with_context`].
///
/// All bounds are pure deterministic counters (never wall-clock timers) so identical inputs
/// always produce identical outputs and `degradation` metadata across environments.
#[derive(Debug, Clone, Copy)]
pub struct AecRoomsBudget {
    /// Maximum candidate segments admitted into Step 1 parallel-wall detection.
    pub max_cand_segments: usize,
    /// Optional stricter input limit. By default the noder bounds pairs, splits and memory.
    pub max_aux_segments: usize,
    /// Maximum segments admitted into primary room-graph planar face extraction.
    pub max_graph_segments: usize,
    /// Maximum R*-tree neighbor checks across Step 1 (wall pairs + short nibs + jamb caps).
    pub max_step1_checks: u64,
    /// Maximum accumulated `WallStrip` rectangles before capping.
    pub max_wall_strips: usize,
    /// Maximum comparison steps across Step 2 (track clustering, gap corroboration, T-junctions).
    pub max_step2_ops: u64,
    /// Maximum positive-area candidate faces retained in Step 3.
    pub max_candidate_faces: usize,
    /// Maximum containment-hierarchy checks across Step 3 DAG construction.
    pub max_containment_checks: u64,
    /// Optional stricter per-face count limit. By default the work budget bounds input size.
    pub max_clips_per_face: usize,
    /// Total deterministic work budget across all per-face Boolean difference calls.
    pub max_overlay_work: u64,
}

impl Default for AecRoomsBudget {
    fn default() -> Self {
        Self {
            max_cand_segments: 12_000,
            max_aux_segments: usize::MAX,
            max_graph_segments: 16_000,
            max_step1_checks: 1_500_000,
            max_wall_strips: 8_000,
            max_step2_ops: 1_000_000,
            max_candidate_faces: 4_000,
            max_containment_checks: 1_500_000,
            max_clips_per_face: usize::MAX,
            max_overlay_work: 20_000,
        }
    }
}

/// Charge each unordered pair of potentially interacting clips exactly once per pass.
/// Query before inserting so neither self-pairs nor traversal order affect the cost.
fn overlay_remaining(clips: &[&[[f64; 2]]], remaining: u64) -> Option<u64> {
    let verts = clips.iter().try_fold(0u64, |n, c| n.checked_add(c.len() as u64))?;
    let mut left = remaining.checked_sub(1)?.checked_sub(clips.len() as u64)?.checked_sub(verts / 4)?;
    let mut tree = RTree::new();
    for clip in clips {
        let [x0, y0, x1, y1] = poly_bbox(clip);
        let env = AABB::from_corners([x0, y0], [x1, y1]);
        for _ in tree.locate_in_envelope_intersecting(env) {
            left = left.checked_sub(1)?;
        }
        tree.insert(Rectangle::from_corners([x0, y0], [x1, y1]));
    }
    Some(left)
}

const NUM_ANGLE_BUCKETS: i32 = 60; // 3° buckets over [0, π)

#[inline]
fn angle_bucket(u: [f64; 2]) -> i32 {
    let mut theta = u[1].atan2(u[0]);
    if theta < 0.0 {
        theta += std::f64::consts::PI;
    }
    let b = ((theta / std::f64::consts::PI) * (NUM_ANGLE_BUCKETS as f64)).floor() as i32;
    b.rem_euclid(NUM_ANGLE_BUCKETS)
}

#[inline]
fn angle_bucket_neighbors(b: i32) -> [i32; 3] {
    [
        (b - 1).rem_euclid(NUM_ANGLE_BUCKETS),
        b.rem_euclid(NUM_ANGLE_BUCKETS),
        (b + 1).rem_euclid(NUM_ANGLE_BUCKETS),
    ]
}

mod obstacles;
mod spaces;

/// Optional context for [`extract_rooms_on_layers_with_context`].
pub(crate) struct RoomExtractContext<'a> {
    pub scene: Option<&'a NormalizedScene>,
    pub axis_grid: Option<&'a AxisGrid>,
    pub excluded_table_bboxes: &'a [[f64; 4]],
    pub selected: &'a std::collections::HashSet<String>,
    pub predecoded_tarch: Option<&'a crate::domains::tarch::TarchDecodeReport>,
    pub pack: Option<&'a cad_plugin_api::RulePack>,
    pub units: MeasureUnits,
}

/// Extract virtual enclosed rooms from parallel double-line walls with open doorways
/// directly from an already-loaded `CadDocument`.
pub fn extract_virtual_rooms_from_doc(
    doc: &CadDocument,
    file_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    axis_grid: Option<&AxisGrid>,
) -> Result<VirtualRoomsReport, String> {
    extract_virtual_rooms_from_doc_with_pack(doc, file_str, layout_arg, auto_rotate, axis_grid, None)
}

/// Explicit-budget variant of [`extract_virtual_rooms_from_doc`] for deterministic
/// bounded-execution verification and callers needing tighter operation caps.
pub fn extract_virtual_rooms_from_doc_with_budget(
    doc: &CadDocument,
    file_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    budget: AecRoomsBudget,
) -> Result<VirtualRoomsReport, String> {
    let empty = std::collections::HashSet::new();
    extract_room_spaces(
        doc,
        file_str,
        layout_arg,
        auto_rotate,
        &RoomExtractContext {
            scene: None,
            axis_grid: None,
            excluded_table_bboxes: &[],
            selected: &empty,
            predecoded_tarch: None,
            pack: None,
            units: MeasureUnits::default(),
        },
        budget,
    )
}

/// Explicit-RulePack variant of [`extract_virtual_rooms_from_doc`] (zero TLS dependency).
pub fn extract_virtual_rooms_from_doc_with_pack(
    doc: &CadDocument,
    file_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    axis_grid: Option<&AxisGrid>,
    pack: Option<&cad_plugin_api::RulePack>,
) -> Result<VirtualRoomsReport, String> {
    let empty = std::collections::HashSet::new();
    extract_rooms_on_layers_with_context(
        doc,
        file_str,
        layout_arg,
        auto_rotate,
        &RoomExtractContext {
            scene: None,
            axis_grid,
            excluded_table_bboxes: &[],
            selected: &empty,
            predecoded_tarch: None,
            pack,
            units: MeasureUnits::from_saved(pack)?,
        },
    )
}

pub(crate) fn extract_rooms_on_layers_with_context(
    doc: &CadDocument,
    file_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    ctx: &RoomExtractContext<'_>,
) -> Result<VirtualRoomsReport, String> {
    extract_room_spaces(
        doc,
        file_str,
        layout_arg,
        auto_rotate,
        ctx,
        AecRoomsBudget::default(),
    )
}

/// Two faces of the same unclassified architectural wall share a pen class; reject pairing a
/// heavy wall stroke against a hairline background grid/hatch stroke.
#[inline]
fn pen_weight_mismatch(lwi: Option<f64>, lwj: Option<f64>) -> bool {
    match (lwi, lwj) {
        (Some(a), Some(b)) if a > 0.0 && b > 0.0 => a.max(b) / a.min(b) > 2.5,
        _ => false,
    }
}

/// Pure CAD-property bimodal pen-weight gate for unclassified double-line wall pairs: when no
/// explicit wall layers exist and confirmed candidate pairs span heavy wall pens (`>= 0.30 mm`)
/// and hairline grid/dimension pens (`<= 0.18 mm`, ratio `>= 2.0`), keep the heavy pen class
/// (`>= 0.55 * max_lw`) if at least 4 heavy wall pairs exist.
fn compute_bimodal_heavy_pen_wall_cutoff(
    explicit_wall_count: usize,
    primary_pair_cands: &[(usize, usize, f64, [f64; 2], [f64; 2], f64, f64, f64, f64)],
    is_comb_hatch: &[bool],
    cand_segs: &[RawSeg],
) -> Option<f64> {
    if explicit_wall_count != 0 {
        return None;
    }
    let mut min_lw = f64::INFINITY;
    let mut max_lw = 0.0_f64;
    for &(i, j, _, _, _, _, _, _, _) in primary_pair_cands {
        if is_comb_hatch[i] || is_comb_hatch[j] {
            continue;
        }
        if let (Some(lwi), Some(lwj)) = (cand_segs[i].lineweight_mm, cand_segs[j].lineweight_mm) {
            if lwi > 0.0 && lwj > 0.0 {
                min_lw = min_lw.min(lwi).min(lwj);
                max_lw = max_lw.max(lwi).max(lwj);
            }
        }
    }
    if !(max_lw >= 0.30 && min_lw <= 0.18 && max_lw / min_lw.max(1e-6) >= 2.0) {
        return None;
    }
    let cut = max_lw * 0.55;
    let heavy_pairs = primary_pair_cands
        .iter()
        .filter(|&&(i, j, _, _, _, _, _, _, _)| {
            !is_comb_hatch[i]
                && !is_comb_hatch[j]
                && cand_segs[i].lineweight_mm.is_some_and(|w| w >= cut)
                && cand_segs[j].lineweight_mm.is_some_and(|w| w >= cut)
        })
        .count();
    (heavy_pairs >= 4).then_some(cut)
}

#[inline]
fn pair_below_heavy_pen_cutoff(cutoff: Option<f64>, si: &RawSeg, sj: &RawSeg) -> bool {
    let Some(cut) = cutoff else {
        return false;
    };
    si.lineweight_mm.is_some_and(|w| w > 0.0 && w < cut)
        || sj.lineweight_mm.is_some_and(|w| w > 0.0 && w < cut)
}

struct HatchSegSink<'a> {
    scene_row: usize,
    all_segs: &'a mut Vec<RawSeg>,
    col_segs: &'a mut Vec<ObstacleSegment>,
    island_polys: &'a mut Vec<(Vec<[f64; 2]>, RingSources)>,
    excluded_table_bboxes: &'a [[f64; 4]],
}

struct HatchSegParams {
    role: EntityRole,
    w_min: f64,
    min_island_area_cad: f64,
    max_island_area_cad: f64,
    in_small_repeated_block: bool,
}

struct DecodedTarchSpace {
    pts: Vec<[f64; 2]>,
    bb: [f64; 4],
    label_point: [f64; 2],
    poly_area_cad: f64,
    area_m2: f64,
    perimeter_mm: f64,
    handle: String,
    layer: String,
}

struct TarchIngestCtx<'a> {
    selected: &'a HashSet<String>,
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
    w_min: f64,
    unit_to_mm: f64,
    area_to_m2: f64,
    unit_inferred: bool,
}

struct TarchIngestSink<'a> {
    all_segs: &'a mut Vec<RawSeg>,
    opening_hints: &'a mut Vec<OpeningHint>,
    tarch_spaces: &'a mut Vec<DecodedTarchSpace>,
    sheet_table_bboxes: &'a mut Vec<[f64; 4]>,
    /// Extents of TArch window openings, for door-opening pruning (#1342, #1359 review).
    window_spans: &'a mut Vec<[f64; 4]>,
    /// Layers (lowercase) that carry a TArch door.
    door_layers: &'a mut HashSet<String>,
}

/// A TArch opening is a window (door) when its class says so (`TCH_WINDOW`, corner windows), or
/// when the class is generic (`TCH_OPENING`) and its schedule code says so (`C1515`, `M1021`).
/// The layer is never read: TArch puts doors on `WINDOW` layers too. The code is re-read without
/// a telemetry hit, since it makes no opening decision here.
fn tarch_opening_kind(te: &TarchDecodedEntity) -> OpeningNameKind {
    let class = te.dxf_class.to_ascii_uppercase();
    match (class.contains("WINDOW"), class.contains("DOOR")) {
        (true, false) => OpeningNameKind::Window,
        (false, true) => OpeningNameKind::Door,
        _ => te
            .label
            .as_deref()
            .and_then(read_opening_name)
            .map_or(OpeningNameKind::Generic, |(k, _)| k),
    }
}

struct TarchReconcileCtx<'a> {
    scene: &'a NormalizedScene,
    axis_grid: Option<&'a AxisGrid>,
    mm_to_unit: f64,
    unit_inferred: bool,
}

fn transform_tarch_pt(p: [f64; 2], ctx: &TarchIngestCtx<'_>) -> [f64; 2] {
    if ctx.do_rot {
        let (rx, ry) = rot_xy(p[0], p[1], ctx.cos_a, ctx.sin_a);
        [rx, ry]
    } else {
        p
    }
}

fn parse_tarch_space(te: &TarchDecodedEntity, ctx: &TarchIngestCtx<'_>) -> Option<DecodedTarchSpace> {
    if !te.dxf_class.eq_ignore_ascii_case("TCH_SPACE")
        || te.points.len() < 3
        || te.points.iter().any(|p| !p[0].is_finite() || !p[1].is_finite())
    {
        return None;
    }
    let parse_prop = |key: &str| -> Option<f64> {
        te.properties
            .get(key)
            .and_then(|v| v.as_deref())
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
    };
    let area_m2 = parse_prop("area_m2")?;
    let perimeter_mm = parse_prop("perimeter_mm")?;
    let mut pts: Vec<[f64; 2]> = te.points.iter().map(|&p| transform_tarch_pt(p, ctx)).collect();
    if pts.len() > 3 {
        if let (Some(&first), Some(&last)) = (pts.first(), pts.last()) {
            if (first[0] - last[0]).hypot(first[1] - last[1]) <= 1e-6 {
                pts.pop();
            }
        }
    }
    if pts.len() < 3 {
        return None;
    }
    let pts = ensure_ccw(pts);
    let poly_area_cad = poly_signed_area(&pts).abs();
    let poly_perim_cad = polyline_perimeter(&pts, true);
    if !poly_area_cad.is_finite() || poly_area_cad <= 1e-6 || !poly_perim_cad.is_finite() {
        return None;
    }
    // Conservation self-check: decoded `area_m2` and `perimeter_mm` must match the polygon.
    let (calc_area_m2, calc_perim_mm) = if ctx.unit_inferred {
        (poly_area_cad * 1e-6, poly_perim_cad)
    } else {
        (poly_area_cad * ctx.area_to_m2, poly_perim_cad * ctx.unit_to_mm)
    };
    let area_tol = 0.05_f64.max(0.02 * area_m2.max(calc_area_m2));
    let perim_tol = 5.0_f64.max(0.02 * perimeter_mm.max(calc_perim_mm));
    if (area_m2 - calc_area_m2).abs() > area_tol || (perimeter_mm - calc_perim_mm).abs() > perim_tol {
        return None;
    }
    let label_point = te
        .center
        .filter(|p| p[0].is_finite() && p[1].is_finite())
        .map(|p| transform_tarch_pt(p, ctx))
        .unwrap_or_else(|| poly_interior_point(&pts));
    Some(DecodedTarchSpace {
        bb: poly_bbox(&pts),
        pts,
        label_point,
        poly_area_cad,
        area_m2,
        perimeter_mm,
        handle: te.handle.clone(),
        layer: te.layer.clone(),
    })
}

fn collect_tarch_entities(
    tarch: &crate::domains::tarch::TarchDecodeReport,
    ctx: &TarchIngestCtx<'_>,
    sink: &mut TarchIngestSink<'_>,
) {
    for te in &tarch.entities {
        if te.dxf_class.eq_ignore_ascii_case("TCH_SHEET") {
            if te.points.len() >= 2
                && te.points.iter().all(|p| p[0].is_finite() && p[1].is_finite())
            {
                let xpts: Vec<[f64; 2]> =
                    te.points.iter().map(|&p| transform_tarch_pt(p, ctx)).collect();
                let bb = poly_bbox(&xpts);
                if bb[2] > bb[0] && bb[3] > bb[1] {
                    sink.sheet_table_bboxes.push(bb);
                }
            } else if let (Some(c), Some(w), Some(h)) = (
                te.center.filter(|p| p[0].is_finite() && p[1].is_finite()),
                te.width.filter(|v| v.is_finite() && *v > 0.0),
                te.height.filter(|v| v.is_finite() && *v > 0.0),
            ) {
                let p = transform_tarch_pt(c, ctx);
                sink.sheet_table_bboxes.push([
                    p[0] - 0.5 * w,
                    p[1] - 0.5 * h,
                    p[0] + 0.5 * w,
                    p[1] + 0.5 * h,
                ]);
            }
            continue;
        }
        if !ctx.selected.is_empty() && !ctx.selected.contains(&te.layer.to_ascii_lowercase()) {
            continue;
        }
        if te.dxf_class.eq_ignore_ascii_case("TCH_SPACE") {
            if let Some(sp) = parse_tarch_space(te, ctx) {
                sink.tarch_spaces.push(sp);
            }
            continue;
        }
        match te.kind {
            TarchEntityKind::Wall => {
                let valid_outline = te.points.len() >= 3
                    && te.points.iter().all(|p| p[0].is_finite() && p[1].is_finite());
                if valid_outline {
                    let curved = te.properties.contains_key("sweep_angle_rad");
                    let pts: Vec<[f64; 2]> =
                        te.points.iter().map(|&p| transform_tarch_pt(p, ctx)).collect();
                    let n = pts.len();
                    for i in 0..n {
                        let a = pts[i];
                        let b = pts[(i + 1) % n];
                        let len = (b[0] - a[0]).hypot(b[1] - a[1]);
                        if (curved && len > 1e-6) || (!curved && len >= ctx.w_min * 0.4) {
                            sink.all_segs.push(RawSeg {
                                a,
                                b,
                                layer: te.layer.clone(),
                                scene_row: None,
                                handle_hex: te.handle.clone(),
                                lineweight_mm: None,
                                in_small_repeated_block: false,
                                is_wall_layer: true,
                                from_line: false,
                                curved_wall: curved,
                            });
                        }
                    }
                } else if let (Some(st), Some(en)) = (te.start, te.end) {
                    let a = transform_tarch_pt(st, ctx);
                    let b = transform_tarch_pt(en, ctx);
                    let Some(thick) = te.thickness.filter(|v| v.is_finite() && *v > 0.0) else {
                        continue;
                    };
                    if let Some((_, n, _)) = canonical_dir(a, b) {
                        let hw = 0.5 * thick;
                        for sign in [1.0_f64, -1.0_f64] {
                            sink.all_segs.push(RawSeg {
                                a: [a[0] + sign * n[0] * hw, a[1] + sign * n[1] * hw],
                                b: [b[0] + sign * n[0] * hw, b[1] + sign * n[1] * hw],
                                layer: te.layer.clone(),
                                scene_row: None,
                                handle_hex: te.handle.clone(),
                                lineweight_mm: None,
                                in_small_repeated_block: false,
                                is_wall_layer: true,
                                from_line: false,
                                curved_wall: false,
                            });
                        }
                    }
                }
            }
            TarchEntityKind::Opening => {
                let Some(c) = te.center.filter(|p| p[0].is_finite() && p[1].is_finite()) else {
                    continue;
                };
                let Some(width) = te.width.filter(|v| v.is_finite() && *v > 0.0) else {
                    continue;
                };
                let hw = 0.5 * width;
                let (center, bbox, seg) = match te.rotation_deg.filter(|v| v.is_finite()) {
                    Some(rot_deg) => {
                        let rad = rot_deg.to_radians();
                        let (dx, dy) = (hw * rad.cos(), hw * rad.sin());
                        let a = transform_tarch_pt([c[0] - dx, c[1] - dy], ctx);
                        let b = transform_tarch_pt([c[0] + dx, c[1] + dy], ctx);
                        let mid = [0.5 * (a[0] + b[0]), 0.5 * (a[1] + b[1])];
                        (
                            mid,
                            [
                                a[0].min(b[0]),
                                a[1].min(b[1]),
                                a[0].max(b[0]),
                                a[1].max(b[1]),
                            ],
                            Some((a, b)),
                        )
                    }
                    None => {
                        let p = transform_tarch_pt(c, ctx);
                        (p, [p[0] - hw, p[1] - hw, p[0] + hw, p[1] + hw], None)
                    }
                };
                match tarch_opening_kind(te) {
                    OpeningNameKind::Window => sink.window_spans.push(bbox),
                    OpeningNameKind::Door => {
                        sink.door_layers.insert(te.layer.to_ascii_lowercase());
                    }
                    OpeningNameKind::Generic => {}
                }
                sink.opening_hints.push(OpeningHint {
                    bbox,
                    center,
                    radius: hw,
                    seg,
                    span: Some(width),
                });
            }
            _ => {}
        }
    }
}

fn build_room_text_tree(
    room_texts: &[RoomText],
) -> RTree<GeomWithData<Rectangle<[f64; 2]>, usize>> {
    RTree::bulk_load(
        room_texts
            .iter()
            .enumerate()
            .map(|(i, rt)| GeomWithData::new(Rectangle::from_corners(rt.xy, rt.xy), i))
            .collect::<Vec<_>>(),
    )
}

fn bind_room_texts_in_poly(
    pts: &[[f64; 2]],
    anchor: [f64; 2],
    room_texts: &[RoomText],
    text_tree: &RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
) -> (Option<String>, Vec<String>) {
    let bb = poly_bbox(pts);
    let bb_env = AABB::from_corners([bb[0], bb[1]], [bb[2], bb[3]]);
    let mut text_indices: Vec<usize> = text_tree
        .locate_in_envelope_intersecting(bb_env)
        .map(|nb| nb.data)
        .collect();
    text_indices.sort_unstable();
    let mut inside: Vec<(&RoomText, i32, f64)> = Vec::new();
    for ti in text_indices {
        let rt = &room_texts[ti];
        if !point_in_poly(rt.xy, pts) {
            continue;
        }
        let sc = rt.name_score;
        let dist = (rt.xy[0] - anchor[0]).hypot(rt.xy[1] - anchor[1]);
        inside.push((rt, sc, dist));
    }
    inside.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.2.total_cmp(&b.2)));
    let name = inside.first().filter(|t| t.1 > 0).map(|t| t.0.name().to_owned());
    let mut labels = Vec::new();
    let mut seen = HashSet::new();
    for (rt, _, _) in &inside {
        if seen.insert(rt.text.clone()) {
            labels.push(rt.text.clone());
        }
    }
    (name, labels)
}

fn space_bbox_overlap_ratios(a: [f64; 4], b: [f64; 4]) -> (f64, f64) {
    let inter = crate::scene_ir::bbox_intersection_area(a, b);
    if inter <= 0.0 {
        return (0.0, 0.0);
    }
    let area_a = ((a[2] - a[0]).max(0.0) * (a[3] - a[1]).max(0.0)).max(1e-12);
    let area_b = ((b[2] - b[0]).max(0.0) * (b[3] - b[1]).max(0.0)).max(1e-12);
    (inter / area_a, inter / area_b)
}

fn decoded_evidence(sp: &DecodedTarchSpace, ctx: &TarchReconcileCtx<'_>) -> Box<RoomAreaEvidence> {
    let canonical_geometry = cad_kernel::CanonicalGeometry::Polygons {
        polygons: vec![cad_kernel::CanonicalPolygon {
            exterior: sp.pts.clone(),
            holes: Vec::new(),
        }],
    };
    Box::new(RoomAreaEvidence {
        subject: sp.pts.clone(),
        origin: [sp.bb[0], sp.bb[1]],
        children: Vec::new(),
        wall_strips: Vec::new(),
        islands: Vec::new(),
        layout: ctx.scene.active_layout.clone(),
        doc_id: ctx.scene.doc_id().map(str::to_owned),
        ucs_deg: ctx.scene.ucs_deg,
        unit_to_mm: (!ctx.unit_inferred).then(|| ctx.mm_to_unit.recip()),
        subject_sources: RingSources {
            decoded_handle: Some(sp.handle.clone()),
            ..RingSources::default()
        },
        child_sources: Vec::new(),
        wall_sources: Vec::new(),
        island_sources: Vec::new(),
        instances: Vec::new(),
        canonical_geometry,
    })
}

fn build_tarch_space_room(
    sp: &DecodedTarchSpace,
    room_texts: &[RoomText],
    text_tree: &RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    ctx: &TarchReconcileCtx<'_>,
) -> VirtualRoom {
    let (name, labels) = bind_room_texts_in_poly(&sp.pts, sp.label_point, room_texts, text_tree);
    let axis_location = ctx
        .axis_grid
        .and_then(|g| format_room_axis_location(g, sp.label_point, sp.bb, ctx.mm_to_unit));
    let perim_cad = if ctx.unit_inferred {
        sp.perimeter_mm
    } else {
        sp.perimeter_mm * ctx.mm_to_unit
    };
    let source_handles = if sp.handle.is_empty() {
        Vec::new()
    } else {
        vec![sp.handle.clone()]
    };
    let source_layers = if sp.layer.is_empty() {
        Vec::new()
    } else {
        vec![sp.layer.clone()]
    };
    let geometry = cad_kernel::CanonicalGeometry::Polygons {
        polygons: vec![cad_kernel::CanonicalPolygon {
            exterior: sp.pts.clone(),
            holes: Vec::new(),
        }],
    };
    let net_polygons = crate::area_evidence::RoomAreaEvidence::overlay_polygons_from_canonical(&geometry);
    VirtualRoom {
        space: None,
        id: 0,
        name,
        labels,
        area_cad: r2(sp.poly_area_cad),
        gross_area_cad: r2(sp.poly_area_cad),
        area_m2: Some(r3(sp.area_m2)),
        perimeter_cad: r2(perim_cad),
        centroid: [r2(sp.label_point[0]), r2(sp.label_point[1])],
        bbox: [r2(sp.bb[0]), r2(sp.bb[1]), r2(sp.bb[2]), r2(sp.bb[3])],
        vertices: sp.pts.clone(),
        net_polygons,
        geometry: Some(geometry),
        area_evidence: Some(decoded_evidence(sp, ctx)),
        holes: Vec::new(),
        virtual_bridges_used: 0,
        subtracted_islands: 0,
        axis_location,
        source_handles,
        source_layers,
    }
}

fn reconcile_rooms_with_tarch_spaces(
    mut rooms: Vec<VirtualRoom>,
    tarch_spaces: &[DecodedTarchSpace],
    room_texts: &[RoomText],
    text_tree: &RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    ctx: &TarchReconcileCtx<'_>,
) -> Vec<VirtualRoom> {
    let mut room_order: Vec<usize> = (0..rooms.len()).collect();
    room_order.sort_by(|&a, &b| rooms[a].area_cad.total_cmp(&rooms[b].area_cad).then_with(|| a.cmp(&b)));
    let mut room_consumed = vec![false; rooms.len()];
    let mut space_consumed = vec![false; tarch_spaces.len()];
    let mut out: Vec<VirtualRoom> = Vec::with_capacity(rooms.len().max(tarch_spaces.len()));

    // Pass 1 (1:N): one geometric room enclosing >= 2 TCH_SPACE polygons is replaced by them.
    for &ri in &room_order {
        let enclosed: Vec<usize> = tarch_spaces
            .iter()
            .enumerate()
            .filter(|(si, sp)| {
                if space_consumed[*si] {
                    return false;
                }
                let (ov_sp, _) = space_bbox_overlap_ratios(sp.bb, rooms[ri].bbox);
                ov_sp >= 0.60 && rooms[ri].contains(sp.label_point)
            })
            .map(|(si, _)| si)
            .collect();
        if enclosed.len() >= 2 {
            room_consumed[ri] = true;
            for si in enclosed {
                space_consumed[si] = true;
                out.push(build_tarch_space_room(&tarch_spaces[si], room_texts, text_tree, ctx));
            }
        }
    }

    // Pass 2 (1:1): upgrade matched geometric room with decoded TCH_SPACE truth & union handles.
    for &ri in &room_order {
        if room_consumed[ri] {
            continue;
        }
        let mut best: Option<(usize, f64)> = None;
        for (si, sp) in tarch_spaces.iter().enumerate() {
            if space_consumed[si] {
                continue;
            }
            let (ov_sp, ov_r) = space_bbox_overlap_ratios(sp.bb, rooms[ri].bbox);
            if ov_sp <= 0.0 && ov_r <= 0.0 {
                continue;
            }
            let label_in_room = rooms[ri].contains(sp.label_point);
            let centroid_in_space = point_in_poly(rooms[ri].centroid, &sp.pts);
            let matched = (label_in_room && ov_sp >= 0.45)
                || (centroid_in_space && ov_r >= 0.45)
                || (ov_sp >= 0.50 && ov_r >= 0.50);
            if matched {
                let quality = ov_sp.min(ov_r);
                if best.is_none_or(|(bi, bq)| {
                    quality.total_cmp(&bq).is_gt() || (quality == bq && si < bi)
                }) {
                    best = Some((si, quality));
                }
            }
        }
        if let Some((si, _)) = best {
            let sp = &tarch_spaces[si];
            room_consumed[ri] = true;
            space_consumed[si] = true;
            let mut upgraded = rooms[ri].clone();
            upgraded.vertices.clone_from(&sp.pts);
            let geometry = cad_kernel::CanonicalGeometry::Polygons {
                polygons: vec![cad_kernel::CanonicalPolygon {
                    exterior: sp.pts.clone(),
                    holes: Vec::new(),
                }],
            };
            upgraded.net_polygons = crate::area_evidence::RoomAreaEvidence::overlay_polygons_from_canonical(&geometry);
            upgraded.geometry = Some(geometry);
            upgraded.area_evidence = Some(decoded_evidence(sp, ctx));
            upgraded.virtual_bridges_used = 0;
            upgraded.bbox = [r2(sp.bb[0]), r2(sp.bb[1]), r2(sp.bb[2]), r2(sp.bb[3])];
            upgraded.centroid = [r2(sp.label_point[0]), r2(sp.label_point[1])];
            upgraded.area_cad = r2(sp.poly_area_cad);
            upgraded.gross_area_cad = r2(sp.poly_area_cad);
            upgraded.area_m2 = Some(r3(sp.area_m2));
            upgraded.perimeter_cad = r2(if ctx.unit_inferred {
                sp.perimeter_mm
            } else {
                sp.perimeter_mm * ctx.mm_to_unit
            });
            upgraded.holes.clear();
            upgraded.subtracted_islands = 0;
            let mut handles: BTreeSet<String> = upgraded.source_handles.into_iter().collect();
            if !sp.handle.is_empty() {
                handles.insert(sp.handle.clone());
            }
            upgraded.source_handles = handles.into_iter().collect();
            let mut layers: BTreeSet<String> = upgraded.source_layers.into_iter().collect();
            if !sp.layer.is_empty() {
                layers.insert(sp.layer.clone());
            }
            upgraded.source_layers = layers.into_iter().collect();
            if upgraded.name.is_none() {
                let (name, labels) =
                    bind_room_texts_in_poly(&sp.pts, sp.label_point, room_texts, text_tree);
                if name.is_some() || upgraded.labels.is_empty() {
                    upgraded.name = name;
                    upgraded.labels = labels;
                }
            }
            out.push(upgraded);
        }
    }

    // Pass 3: keep remaining unmatched geometric rooms & emit unmatched TCH_SPACE rooms directly.
    for (ri, r) in rooms.drain(..).enumerate() {
        if !room_consumed[ri] {
            out.push(r);
        }
    }
    for (si, sp) in tarch_spaces.iter().enumerate() {
        if !space_consumed[si] {
            out.push(build_tarch_space_room(sp, room_texts, text_tree, ctx));
        }
    }
    out.sort_by(|a, b| {
        b.area_cad.total_cmp(&a.area_cad).then_with(|| {
            b.centroid[1]
                .total_cmp(&a.centroid[1])
                .then_with(|| a.centroid[0].total_cmp(&b.centroid[0]))
        })
    });
    for (idx, r) in out.iter_mut().enumerate() {
        r.id = idx + 1;
    }
    out
}

impl VirtualRoomsReport {
    /// Measure and audit both select whole rooms, without clipping their areas.
    pub(super) fn retain_in_window(&mut self, [x0, y0, x1, y1]: [f64; 4]) {
        self.virtual_rooms.retain(|room| {
            let [a, b, c, d] = room.area_evidence.as_ref()
                .map_or(room.bbox, |e| poly_bbox(&e.subject));
            a >= x0 && b >= y0 && c <= x1 && d <= y1
        });
        self.door_openings.retain(|d| {
            d.xy[0] >= x0 && d.xy[0] <= x1 && d.xy[1] >= y0 && d.xy[1] <= y1
        });
        if self.virtual_rooms_total_area_m2.is_some() || !self.virtual_rooms.is_empty() {
            (self.virtual_rooms_total_area_m2, self.area_m2_unavailable_reason) =
                compute_rooms_total_m2(&self.virtual_rooms, self.unit_inferred);
        }
    }
}

fn compute_rooms_total_m2(
    rooms: &[VirtualRoom],
    unit_inferred: bool,
) -> (Option<f64>, Option<&'static str>) {
    if let Some(first) = rooms.first() {
        if rooms.iter().any(|r| r.space != first.space) {
            return (None, Some("multiple_room_spaces"));
        }
    }
    let all_have_area_m2 = !rooms.is_empty() && rooms.iter().all(|r| r.area_m2.is_some());
    let total_m2 = if rooms.is_empty() || (unit_inferred && !all_have_area_m2) {
        None
    } else {
        Some(r3(rooms.iter().filter_map(|r| r.area_m2).sum::<f64>()))
    };
    let reason = if total_m2.is_some() {
        None
    } else {
        unit_inferred.then_some("unit_inferred")
    };
    (total_m2, reason)
}

/// Angle within which two wall face lines count as parallel tracks of one wall.
const TRACK_PARALLEL_TOL_DEG: f64 = 2.5;

struct DoorOpeningCollectCtx {
    unit_to_mm: f64,
    mm_to_unit: f64,
    door_min_mm: f64,
    door_max_mm: f64,
    /// Thickest wall, in drawing units: the farthest apart two face lines of one wall can be.
    wall_max: f64,
    /// Extents of window inserts and loose window-layer frames (#1342).
    window_spans: Vec<[f64; 4]>,
}

/// Unit direction and length of a bridge, or `None` when it has no length.
fn bridge_axis(a: [f64; 2], b: [f64; 2]) -> Option<([f64; 2], f64)> {
    let len = (b[0] - a[0]).hypot(b[1] - a[1]);
    (len.is_finite() && len > 0.0).then(|| ([(b[0] - a[0]) / len, (b[1] - a[1]) / len], len))
}

/// Interval covered by `pts` in the bridge frame: along the bridge from `a`, and across it.
fn bridge_frame_extent(a: [f64; 2], u: [f64; 2], pts: &[[f64; 2]]) -> ([f64; 2], [f64; 2]) {
    let (mut t, mut n) = ([f64::INFINITY, f64::NEG_INFINITY], [f64::INFINITY, f64::NEG_INFINITY]);
    for p in pts {
        let d = [p[0] - a[0], p[1] - a[1]];
        let (tp, np) = (d[0] * u[0] + d[1] * u[1], d[1] * u[0] - d[0] * u[1]);
        t = [t[0].min(tp), t[1].max(tp)];
        n = [n[0].min(np), n[1].max(np)];
    }
    (t, n)
}

/// `pts` covers at least half of the bridge `(a, b)` along it and lies within `reach` across it.
fn spans_bridge(a: [f64; 2], b: [f64; 2], pts: &[[f64; 2]], reach: f64) -> bool {
    let Some((u, len)) = bridge_axis(a, b) else { return false };
    let (t, n) = bridge_frame_extent(a, u, pts);
    let along = t[1].min(len) - t[0].max(0.0);
    let across = n[0].max(0.0) - n[1].min(0.0); // 0 when the span straddles the bridge line
    along >= 0.5 * len && across <= reach
}

/// One opening cuts every face line of a double- or triple-line wall, and each cut gets its
/// own virtual bridge. Group the parallel bridges of one opening (#1342) without transitive
/// chaining: every grouped bridge must directly overlap its canonical representative in both
/// directions so adjacent distinct openings (A-B, B-C matching while A-C do not) stay apart.
fn cluster_opening_bridges(bridges: &[([f64; 2], [f64; 2])], wall_max: f64) -> Vec<Vec<usize>> {
    let par_cos = TRACK_PARALLEL_TOL_DEG.to_radians().cos();
    let tree = RTree::bulk_load(
        bridges
            .iter()
            .enumerate()
            .map(|(i, &(a, b))| {
                GeomWithData::new(
                    Rectangle::from_corners(
                        [a[0].min(b[0]), a[1].min(b[1])],
                        [a[0].max(b[0]), a[1].max(b[1])],
                    ),
                    i,
                )
            })
            .collect::<Vec<_>>(),
    );
    let mut order: Vec<usize> = (0..bridges.len()).collect();
    order.sort_by(|&i, &j| {
        let key = |&(a, b): &([f64; 2], [f64; 2])| {
            let len = (b[0] - a[0]).hypot(b[1] - a[1]);
            let (p0, p1) = if (a[0], a[1]) <= (b[0], b[1]) { (a, b) } else { (b, a) };
            (len, p0, p1)
        };
        let (li, pi0, pi1) = key(&bridges[i]);
        let (lj, pj0, pj1) = key(&bridges[j]);
        li.total_cmp(&lj)
            .then_with(|| pi0[0].total_cmp(&pj0[0]))
            .then_with(|| pi0[1].total_cmp(&pj0[1]))
            .then_with(|| pi1[0].total_cmp(&pj1[0]))
            .then_with(|| pi1[1].total_cmp(&pj1[1]))
    });
    let mut rank = vec![0usize; bridges.len()];
    for (r, &i) in order.iter().enumerate() {
        rank[i] = r;
    }
    let mut rep_group: Vec<Option<usize>> = vec![None; bridges.len()];
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for i in order {
        let (a, b) = bridges[i];
        let Some((u, _)) = bridge_axis(a, b) else {
            let gi = groups.len();
            rep_group[i] = Some(gi);
            groups.push(vec![i]);
            continue;
        };
        let env = AABB::from_corners(
            [a[0].min(b[0]) - wall_max, a[1].min(b[1]) - wall_max],
            [a[0].max(b[0]) + wall_max, a[1].max(b[1]) + wall_max],
        );
        let mut best: Option<(usize, usize)> = None;
        for nb in tree.locate_in_envelope_intersecting(env) {
            let j = nb.data;
            let Some(gi) = rep_group[j] else { continue };
            let (c, d) = bridges[j];
            let Some((v, _)) = bridge_axis(c, d) else { continue };
            if (u[0] * v[0] + u[1] * v[1]).abs() < par_cos {
                continue;
            }
            if spans_bridge(a, b, &[c, d], wall_max) && spans_bridge(c, d, &[a, b], wall_max) {
                let cand = (rank[j], gi);
                if best.is_none_or(|b| cand.0 < b.0) {
                    best = Some(cand);
                }
            }
        }
        if let Some((_, gi)) = best {
            groups[gi].push(i);
        } else {
            let gi = groups.len();
            rep_group[i] = Some(gi);
            groups.push(vec![i]);
        }
    }
    groups
}

/// Window spans indexed for [`spans_bridge`] lookups. `spans_bridge` reads a span through its
/// extent in the bridge's own frame, which for a slanted bridge reaches past the span itself: a
/// span that passes lies within its own diagonal of the bridge's reach box. Each span is stored
/// grown by its diagonal, so an envelope query on the bridge's reach box misses none of them.
fn window_span_tree(spans: &[[f64; 4]]) -> RTree<GeomWithData<Rectangle<[f64; 2]>, usize>> {
    RTree::bulk_load(
        spans
            .iter()
            .enumerate()
            .filter(|(_, s)| s.iter().all(|v| v.is_finite()))
            .map(|(i, s)| {
                let lo = [s[0].min(s[2]), s[1].min(s[3])];
                let hi = [s[0].max(s[2]), s[1].max(s[3])];
                let d = (hi[0] - lo[0]).hypot(hi[1] - lo[1]);
                GeomWithData::new(
                    Rectangle::from_corners([lo[0] - d, lo[1] - d], [hi[0] + d, hi[1] + d]),
                    i,
                )
            })
            .collect::<Vec<_>>(),
    )
}

fn collect_door_openings(
    door_arcs: &[DoorArc],
    virtual_bridges: &[([f64; 2], [f64; 2])],
    ctx: &DoorOpeningCollectCtx,
) -> Vec<DoorOpeningItem> {
    let mut door_openings: Vec<DoorOpeningItem> = Vec::new();
    for da in door_arcs {
        let w_mm = da.radius * ctx.unit_to_mm;
        if w_mm.is_finite() && (ctx.door_min_mm..=ctx.door_max_mm).contains(&w_mm) {
            door_openings.push(DoorOpeningItem {
                space: None,
                clear_width_mm: r2(w_mm),
                source: "door_arc",
                xy: [r2(da.center[0]), r2(da.center[1])],
            });
        }
    }
    if !virtual_bridges.is_empty() {
        let arc_opening_tree = RTree::bulk_load(
            door_openings
                .iter()
                .enumerate()
                .map(|(i, d)| GeomWithData::new(Rectangle::from_corners(d.xy, d.xy), i))
                .collect::<Vec<_>>(),
        );
        let mut bridge_openings: Vec<DoorOpeningItem> = Vec::new();
        // A bridge narrower than the narrowest door is never a door's clear width. Drop it
        // before clustering, so it cannot join a door-wide bridge and then veto the whole hole
        // as its narrowest member (#1359 review).
        let door_bridges: Vec<([f64; 2], [f64; 2])> = virtual_bridges
            .iter()
            .copied()
            .filter(|&(a, b)| {
                (b[0] - a[0]).hypot(b[1] - a[1]) * ctx.unit_to_mm >= ctx.door_min_mm
            })
            .collect();
        let virtual_bridges = door_bridges.as_slice();
        let bridge_len = |i: usize| {
            let (a, b) = virtual_bridges[i];
            (b[0] - a[0]).hypot(b[1] - a[1])
        };
        let window_tree = window_span_tree(&ctx.window_spans);
        for members in cluster_opening_bridges(virtual_bridges, ctx.wall_max) {
            let near_arc = members.iter().any(|&i| {
                let (a, b) = virtual_bridges[i];
                let w_mm = bridge_len(i) * ctx.unit_to_mm;
                let mid = [0.5 * (a[0] + b[0]), 0.5 * (a[1] + b[1])];
                let tol_cad = w_mm.max(600.0) * ctx.mm_to_unit;
                let env = AABB::from_corners(
                    [mid[0] - tol_cad, mid[1] - tol_cad],
                    [mid[0] + tol_cad, mid[1] + tol_cad],
                );
                arc_opening_tree.locate_in_envelope_intersecting(env).any(|nb| {
                    let d = &door_openings[nb.data];
                    ((d.xy[0] - mid[0]).hypot(d.xy[1] - mid[1]) * ctx.unit_to_mm)
                        < w_mm.max(600.0)
                })
            });
            // A door swing arc wins over a window frame drawn in the same hole.
            let in_window = !near_arc
                && members.iter().any(|&i| {
                    let (a, b) = virtual_bridges[i];
                    let env = AABB::from_corners(
                        [a[0].min(b[0]) - ctx.wall_max, a[1].min(b[1]) - ctx.wall_max],
                        [a[0].max(b[0]) + ctx.wall_max, a[1].max(b[1]) + ctx.wall_max],
                    );
                    window_tree.locate_in_envelope_intersecting(env).any(|nb| {
                        let s = ctx.window_spans[nb.data];
                        let corners = [[s[0], s[1]], [s[2], s[1]], [s[2], s[3]], [s[0], s[3]]];
                        spans_bridge(a, b, &corners, ctx.wall_max)
                    })
                });
            if near_arc || in_window {
                continue;
            }
            // The narrowest face of the hole is its clear width.
            let Some(&i) = members.iter().min_by(|&&i, &&j| {
                bridge_len(i).total_cmp(&bridge_len(j)).then(i.cmp(&j))
            }) else {
                continue;
            };
            let (a, b) = virtual_bridges[i];
            let w_mm = bridge_len(i) * ctx.unit_to_mm;
            if w_mm.is_finite() && (ctx.door_min_mm..=ctx.door_max_mm).contains(&w_mm) {
                let mid = [0.5 * (a[0] + b[0]), 0.5 * (a[1] + b[1])];
                bridge_openings.push(DoorOpeningItem {
                    space: None,
                    clear_width_mm: r2(w_mm),
                    source: "virtual_bridge",
                    xy: [r2(mid[0]), r2(mid[1])],
                });
            }
        }
        door_openings.extend(bridge_openings);
    }
    // Window selection runs later. A global width prefix can hide every door in a window.
    door_openings.sort_by(|a, b| a.clear_width_mm.total_cmp(&b.clear_width_mm)
        .then_with(|| a.xy[0].total_cmp(&b.xy[0]))
        .then_with(|| a.xy[1].total_cmp(&b.xy[1]))
        .then_with(|| a.source.cmp(b.source)));
    door_openings
}

/// Inputs for pruning door-swing symbol geometry from room boundary candidates (#1117 item 1).
struct DoorSwingPruneOpts<'a> {
    all_segs: &'a mut Vec<RawSeg>,
    geo_leaf_cands: &'a mut Vec<([f64; 2], [f64; 2], String)>,
    door_arcs: &'a [DoorArc],
    wall_arc_candidates: &'a [DoorArc],
    rules: &'a cad_plugin_api::RoomClosureRules,
    w_min: f64,
    mm_to_unit: f64,
}

/// Door-swing reading of an ARC entity: radius inside the door-width band and a swing-like sweep.
/// Single source of truth for both Candidate-layer `door_arcs` and explicit-wall-layer candidates.
fn door_arc_from_entity(e: &crate::scene_ir::SceneEntity, g_min: f64, g_max: f64) -> Option<DoorArc> {
    let pa = e.projected_arc.as_deref()?;
    let r = 0.5 * (pa.u.0.hypot(pa.u.1) + pa.v.0.hypot(pa.v.1));
    let sweep_deg = pa.sweep.abs().to_degrees();
    (r >= g_min * 0.4 && r <= g_max * 1.25 && (40.0..=190.0).contains(&sweep_deg)).then(|| DoorArc {
        center: [pa.center.0, pa.center.1],
        radius: r,
        start_pt: pa.point(pa.start).into(),
        end_pt: pa.point(pa.start + pa.sweep).into(),
    })
}

/// A short pier abuts a continuous wall at one end and has a return line at
/// the other. That line can itself have paired with the wall. Counting those
/// two segments as independent wall faces would reject both sides of the pier.
fn is_capped_corner_pier(
    faces: [&RawSeg; 2],
    [a, b]: [&RawSeg; 2],
    max_width: f64,
    snap: f64,
) -> bool {
    let length = |s: &RawSeg| (s.b[0] - s.a[0]).hypot(s.b[1] - s.a[1]);
    let (cap, wall) = if length(a) < length(b) { (a, b) } else { (b, a) };
    if length(cap) > max_width || length(wall) <= max_width {
        return false;
    }
    // Both ends of the return must terminate on the candidate faces, not
    // merely cross them. The far ends must land on the same supporting wall.
    let joins = |p: [f64; 2], face: &RawSeg| {
        let near = |v: [f64; 2]| (p[0] - v[0]).hypot(p[1] - v[1]) <= snap;
        (near(face.a) && dist_pt_seg(face.b, wall.a, wall.b) <= snap)
            || (near(face.b) && dist_pt_seg(face.a, wall.a, wall.b) <= snap)
    };
    let [left, right] = faces;
    (joins(cap.a, left) && joins(cap.b, right)) || (joins(cap.b, left) && joins(cap.a, right))
}

fn padded_seg_envelope(a: [f64; 2], b: [f64; 2], pad: f64) -> AABB<[f64; 2]> {
    AABB::from_corners(
        [a[0].min(b[0]) - pad, a[1].min(b[1]) - pad],
        [a[0].max(b[0]) + pad, a[1].max(b[1]) + pad],
    )
}

fn build_door_arc_tree(
    arcs: &[DoorArc],
    pad: f64,
) -> RTree<GeomWithData<Rectangle<[f64; 2]>, usize>> {
    RTree::bulk_load(
        arcs.iter()
            .enumerate()
            .map(|(i, da)| {
                // Bound the full swing circle: the center/endpoint box misses the arc's
                // quadrant extremes once the sweep crosses an axis (180-deg swings, rotated plans).
                let reach = da.radius + pad;
                let [cx, cy] = da.center;
                GeomWithData::new(
                    Rectangle::from_corners([cx - reach, cy - reach], [cx + reach, cy + reach]),
                    i,
                )
            })
            .collect::<Vec<_>>(),
    )
}

fn door_swing_line_matches(a: [f64; 2], b: [f64; 2], da: &DoorArc, end_tol: f64) -> bool {
    let seg_len = (b[0] - a[0]).hypot(b[1] - a[1]);
    (seg_len - da.radius).abs() <= end_tol
        && dist_pt_seg(da.center, a, b) <= end_tol
        && (dist_pt_seg(da.start_pt, a, b) <= end_tol
            || dist_pt_seg(da.end_pt, a, b) <= end_tol)
}

/// An explicit-wall-layer arc is a door symbol only when a matching door leaf LINE exists, which
/// keeps genuine curved walls in the boundary. One R-tree pass over the segments (not N x M).
fn confirmed_wall_layer_swings(all_segs: &[RawSeg], cands: &[DoorArc], end_tol: f64) -> Vec<DoorArc> {
    if cands.is_empty() {
        return Vec::new();
    }
    let tree = build_door_arc_tree(cands, end_tol);
    let mut has_leaf = vec![false; cands.len()];
    for s in all_segs.iter().filter(|s| s.from_line) {
        for nb in tree.locate_in_envelope_intersecting(padded_seg_envelope(s.a, s.b, end_tol)) {
            if !has_leaf[nb.data] && door_swing_line_matches(s.a, s.b, &cands[nb.data], end_tol) {
                has_leaf[nb.data] = true;
            }
        }
    }
    cands.iter().zip(has_leaf).filter(|(_, ok)| *ok).map(|(da, _)| da.clone()).collect()
}

/// Remove door-swing arc samples and door-leaf LINEs from boundary/opening-hint candidates.
/// `door_arcs` itself is kept intact for opening width diagnostics (#1117 item 1).
fn prune_door_swing_geometry(opts: &mut DoorSwingPruneOpts<'_>) -> usize {
    if !opts.rules.ignore_door_swings
        || (opts.door_arcs.is_empty() && opts.wall_arc_candidates.is_empty())
    {
        return 0;
    }
    let arc_tol = (opts.w_min * 0.5).max(10.0 * opts.mm_to_unit);
    let end_tol = opts.w_min.max(100.0 * opts.mm_to_unit);
    let mut swings: Vec<DoorArc> = opts.door_arcs.to_vec();
    swings.extend(confirmed_wall_layer_swings(opts.all_segs, opts.wall_arc_candidates, end_tol));
    if swings.is_empty() {
        return 0;
    }
    let pad = arc_tol.max(end_tol);
    let tree = build_door_arc_tree(&swings, pad);
    let arc_sample_matches = |a: [f64; 2], b: [f64; 2]| -> bool {
        let env = padded_seg_envelope(a, b, pad);
        let seg_len = (b[0] - a[0]).hypot(b[1] - a[1]);
        tree.locate_in_envelope_intersecting(env).any(|nb| {
            let da = &swings[nb.data];
            let d0 = ((a[0] - da.center[0]).hypot(a[1] - da.center[1]) - da.radius).abs();
            let d1 = ((b[0] - da.center[0]).hypot(b[1] - da.center[1]) - da.radius).abs();
            d0 <= arc_tol && d1 <= arc_tol && seg_len <= da.radius * 0.6
        })
    };
    let leaf_matches = |a: [f64; 2], b: [f64; 2]| -> bool {
        tree.locate_in_envelope_intersecting(padded_seg_envelope(a, b, pad))
            .any(|nb| door_swing_line_matches(a, b, &swings[nb.data], end_tol))
    };
    let before = opts.all_segs.len();
    opts.all_segs.retain(|s| {
        if s.curved_wall && arc_sample_matches(s.a, s.b) {
            return false;
        }
        if s.from_line && leaf_matches(s.a, s.b) {
            return false;
        }
        true
    });
    opts.geo_leaf_cands
        .retain(|(a, b, _)| !leaf_matches(*a, *b));
    before.saturating_sub(opts.all_segs.len())
}

fn push_solid_hatch_wall_segs(
    e: &crate::scene_ir::SceneEntity,
    sink: &mut HatchSegSink<'_>,
    params: &HatchSegParams,
) {
    if matches!(params.role, EntityRole::AxisGridline | EntityRole::NonWall) {
        return;
    }
    let Some(hgeom) = e.hatch.as_deref().filter(|h| h.pattern.is_solid) else {
        return;
    };
    let is_wall_ly = params.role == EntityRole::ExplicitWall;
    let is_col = params.role == EntityRole::ColumnObstacle;
    if !is_wall_ly && !is_col && params.in_small_repeated_block {
        return;
    }
    for lp in &hgeom.boundary_loops {
        if !lp.closed || lp.points.len() < 3 {
            continue;
        }
        if lp.area >= params.min_island_area_cad
            && lp.area <= params.max_island_area_cad
            && (is_wall_ly || is_col)
        {
            sink.island_polys.push((lp.points.clone(), RingSources::entity(sink.scene_row)));
        }
        let n = lp.points.len();
        for i in 0..n {
            let a = lp.points[i];
            let b = lp.points[(i + 1) % n];
            if is_col {
                if (b[0] - a[0]).hypot(b[1] - a[1]) >= params.w_min * 0.25 {
                    sink.col_segs.push((a, b, Some(sink.scene_row)));
                }
            } else if (is_wall_ly
                || !is_segment_in_excluded_box(a, b, sink.excluded_table_bboxes))
                && (b[0] - a[0]).hypot(b[1] - a[1]) >= params.w_min * 0.4
            {
                sink.all_segs.push(RawSeg {
                    a,
                    b,
                    layer: e.layer.clone(),
                    scene_row: Some(sink.scene_row),
                    handle_hex: e.handle_hex.clone(),
                    lineweight_mm: e.lineweight_mm,
                    in_small_repeated_block: params.in_small_repeated_block,
                    is_wall_layer: is_wall_ly,
                    from_line: false,
                    curved_wall: false,
                });
            }
        }
    }
}

fn extract_room_spaces(
    doc: &CadDocument,
    file_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    ctx: &RoomExtractContext<'_>,
    budget: AecRoomsBudget,
) -> Result<VirtualRoomsReport, String> {
    crate::cache_version::check_cancelled()?;
    // Single L2 geometry truth: consume caller's cached `NormalizedScene` or build once from `doc`
    // (automatically inheriting XREF, XCLIP, WIPEOUT, nonplot exclusion, and handle provenance).
    let owned_scene;
    let scene_ref: &NormalizedScene = match ctx.scene {
        Some(s) => s,
        None => {
            let parent_path = Path::new(file_str);
            let parent = parent_path.is_file().then(|| parent_path.parent()).flatten();
            owned_scene = crate::scene_ir::build_normalized_scene_with_opts(
                doc,
                parent,
                layout_arg,
                auto_rotate,
                &[],
            )?;
            &owned_scene
        }
    };

    spaces::extract(doc, scene_ref, ctx, budget).map_err(String::from)
}

/// Block inserts of one partition, sorted by what they mean to room closure.
#[derive(Default)]
struct InsertIndex {
    /// Small or repeated fixture/furniture inserts: never walls.
    fixture: HashSet<Arc<[String]>>,
    /// Door, window and generic opening inserts.
    opening: HashSet<Arc<[String]>>,
    /// Opening inserts whose name says window (#1342).
    window: HashSet<Arc<[String]>>,
    /// Extents of the window inserts.
    window_spans: Vec<[f64; 4]>,
    /// Opening inserts that only their layer calls a window, by insert path (#1359 review).
    layer_window: HashMap<Arc<[String]>, usize>,
    /// Window readings that rest on a layer name alone: layer-only window inserts and, once the
    /// entity walk adds them, loose frames on window layers.
    layer_windows: Vec<LayerWindowSpan>,
    /// Layers (lowercase) that carry a door: door-named inserts here, door swing arcs and
    /// TArch doors later.
    door_layers: HashSet<String>,
}

/// A window reading that rests on a layer name alone (#1359 review). TArch draws doors on its
/// `WINDOW` layer too, so such a reading counts only while no door is drawn on that layer.
struct LayerWindowSpan {
    bbox: [f64; 4],
    /// Lowercase layer name.
    layer: String,
}

/// Window spans plus the layer-only window readings whose layer carries no door. A layer with
/// a door on it is a shared door/window layer (TArch's `WINDOW`), and saying which of its
/// openings are windows is left to names and swing arcs.
fn settle_layer_windows(
    mut window_spans: Vec<[f64; 4]>,
    layer_windows: Vec<LayerWindowSpan>,
    door_layers: &HashSet<String>,
) -> Vec<[f64; 4]> {
    window_spans.extend(
        layer_windows
            .into_iter()
            .filter(|w| w.bbox.iter().all(|v| v.is_finite()) && !door_layers.contains(&w.layer))
            .map(|w| w.bbox),
    );
    window_spans
}

/// Index block instances from `NormalizedScene`, and push an opening hint for each opening
/// insert on a selected layer:
/// 1. Identify opening blocks (Tier 1 RulePack or Tier 4 ablatable lexicon).
/// 2. Identify small repeated fixture blocks (Tier 3 pure geometry: >= 2 placements,
///    bbox max side <= 1200mm) so furniture blocks like CHAIR_STD don't pollute single-line
///    walls even when `MAIYULAO_DISABLE_DOMAIN_LEXICONS=1`.
fn index_block_inserts(
    scene_ref: &NormalizedScene,
    ctx: &RoomExtractContext<'_>,
    part: &spaces::Partition<'_>,
    mm_to_unit: f64,
    g_min: f64,
    g_max: f64,
    opening_hints: &mut Vec<OpeningHint>,
) -> InsertIndex {
    let RoomExtractContext { selected, pack, .. } = *ctx;
    let mut block_name_counts: HashMap<String, usize> = HashMap::new();
    for &index in &part.blocks {
        let bi = &scene_ref.block_instances[index];
        let key = bi
            .canonical_block
            .as_deref()
            .unwrap_or(&bi.block_name)
            .to_ascii_lowercase();
        *block_name_counts.entry(key).or_insert(0) += 1;
    }
    let small_fixture_max_side = (1800.0 * mm_to_unit).min(g_max);
    let repeated_fixture_max_side = (4500.0 * mm_to_unit).max(g_max * 1.5);
    let mut idx = InsertIndex::default();
    for &index in &part.blocks {
        let bi = &scene_ref.block_instances[index];
        let key = bi
            .canonical_block
            .as_deref()
            .unwrap_or(&bi.block_name)
            .to_ascii_lowercase();
        let bw = (bi.bbox[2] - bi.bbox[0]).abs();
        let bh = (bi.bbox[3] - bi.bbox[1]).abs();
        let max_side = bw.max(bh);
        let count = block_name_counts.get(&key).copied().unwrap_or(0);
        // Tier 3 pure geometry (0 lexicons): non-XREF small fixture/furniture/equipment blocks
        // (any block <= 1.8m, or repeated block >= 2x with side <= 4.5m) are fixtures, never walls.
        if bi.referenced_document_id.is_none()
            && max_side > 0.0
            && (max_side <= small_fixture_max_side
                || (count >= 2 && max_side <= repeated_fixture_max_side))
        {
            idx.fixture.insert(Arc::clone(&bi.insert_handle_path));
        }
        let eff_bname = bi.canonical_block.as_deref().unwrap_or(&bi.block_name);
        let bi_role = classify_entity_role(
            pack,
            &bi.layer,
            None,
            None,
            None,
            Some(eff_bname),
            false,
        );
        // Each name is read once, and the insert counts at most one opening-name hit beyond
        // the one its role already counted (#1359 review).
        let reading = read_insert_opening(
            bi_role == EntityRole::OpeningHint,
            &bi.block_name,
            bi.canonical_block.as_deref(),
            &bi.layer,
        );
        if let Some(rule) = reading.rule {
            crate::rule_telemetry::record_hit(rule);
        }
        if reading.is_opening {
            idx.opening.insert(Arc::clone(&bi.insert_handle_path));
            let has_extent = bi.bbox.iter().all(|v| v.is_finite()) && max_side > 0.0;
            // The block name says door or window; the insert layer decides only a generic name.
            // Both are read before the `on_layer` check on purpose: a window insert off the
            // `--layers` selection still marks its hole as a window, so a selected wall layer
            // never reports that hole as a door. Loose window frames have no such reach, since
            // only selected layers are read at all (#1359 review).
            match (reading.kind, reading.kind_from_layer) {
                (Some(OpeningNameKind::Window), false) => {
                    idx.window.insert(Arc::clone(&bi.insert_handle_path));
                    if has_extent {
                        idx.window_spans.push(bi.bbox);
                    }
                }
                // Only the layer says window: not a window block, so its swing arc stays a
                // door's, and its extent waits on whether the layer also carries a door.
                (Some(OpeningNameKind::Window), true) => {
                    idx.layer_window
                        .insert(Arc::clone(&bi.insert_handle_path), idx.layer_windows.len());
                    idx.layer_windows.push(LayerWindowSpan {
                        bbox: if has_extent { bi.bbox } else { [f64::NAN; 4] },
                        layer: bi.layer.to_ascii_lowercase(),
                    });
                }
                (Some(OpeningNameKind::Door), false) => {
                    idx.door_layers.insert(bi.layer.to_ascii_lowercase());
                }
                _ => {}
            }
            let on_layer =
                selected.is_empty() || selected.contains(&bi.layer.to_ascii_lowercase());
            if on_layer {
                let p = [bi.x, bi.y];
                let pad = g_min * 0.5;
                opening_hints.push(OpeningHint {
                    bbox: [p[0] - pad, p[1] - pad, p[0] + pad, p[1] + pad],
                    center: p,
                    radius: pad,
                    seg: None,
                    span: None,
                });
            }
        }
    }
    idx
}

fn extract_rooms_on_layers_with_budget(
    doc: &CadDocument,
    scene_ref: &NormalizedScene,
    ctx: &RoomExtractContext<'_>,
    part: &spaces::Partition<'_>,
    budget: AecRoomsBudget,
) -> Result<VirtualRoomsReport, crate::CadError> {
    let RoomExtractContext { axis_grid, excluded_table_bboxes, selected, predecoded_tarch, pack, .. } = *ctx;
    let ucs_deg = scene_ref.ucs_deg;
    let do_rot = ucs_deg.abs() > 1.0;
    let rad = -ucs_deg.to_radians();
    let (cos_a, sin_a) = (rad.cos(), rad.sin());

    let (unit_to_mm, unit_inferred) = part.units;
    let mm_to_unit = 1.0 / unit_to_mm.max(1e-9);
    let area_to_m2 = (unit_to_mm / 1000.0).powi(2);

    // Declarative physical thresholds from `RulePack.takeoff.room_closure` (zero scatter magic numbers)
    let rules = effective_room_closure_rules(pack);
    let w_min = rules.wall_min_mm * mm_to_unit;
    let w_max = rules.wall_max_mm * mm_to_unit;
    let g_min = rules.door_min_mm * mm_to_unit;
    let g_max = rules.door_max_mm * mm_to_unit;
    let col_pocket_max = rules.column_pocket_max_mm * mm_to_unit;
    let drafting_gap_max = rules.drafting_gap_max_mm * mm_to_unit;
    let min_room_area_cad = rules.min_room_area_m2 / area_to_m2.max(1e-12);
    let min_island_area_cad = rules.min_island_area_m2 / area_to_m2.max(1e-12);
    let max_island_area_cad = rules.max_island_area_m2 / area_to_m2.max(1e-12);
    let min_sl_len = (rules.min_single_line_wall_mm * mm_to_unit).max(w_min * 0.5);
    let sl_cos_face = rules.door_facing_angle_deg.to_radians().cos();

    let mut all_segs: Vec<RawSeg> = Vec::new();
    let mut wall_curves = std::collections::BTreeMap::new();
    let mut geo_leaf_cands: Vec<([f64; 2], [f64; 2], String)> = Vec::new();
    let mut col_segs: Vec<ObstacleSegment> = Vec::new();
    let mut door_arcs: Vec<DoorArc> = Vec::new();
    let mut wall_arc_candidates: Vec<DoorArc> = Vec::new();
    let mut opening_hints: Vec<OpeningHint> = Vec::new();
    let mut room_texts: Vec<RoomText> = Vec::new();
    let mut island_polys: Vec<(Vec<[f64; 2]>, RingSources)> = Vec::new();

    let InsertIndex {
        fixture: fixture_insert_paths,
        opening: opening_insert_paths,
        window: window_insert_paths,
        mut window_spans,
        layer_window: layer_window_inserts,
        mut layer_windows,
        mut door_layers,
    } = index_block_inserts(scene_ref, ctx, part, mm_to_unit, g_min, g_max, &mut opening_hints);

    // Precompute non-zero axis layers from geometric `AxisGrid` (Tier 3 pure geometry)
    let axis_grid_layers: HashSet<String> = axis_grid
        .map(|g| {
            g.x_axes
                .iter()
                .chain(g.y_axes.iter())
                .map(|ax| ax.layer.to_ascii_lowercase())
                .filter(|ly| !ly.is_empty() && ly != "0")
                .collect()
        })
        .unwrap_or_default();
    let axis_tol = (w_min * 0.25).max(15.0 * mm_to_unit);

    // Helper: check if an entity's insert path descends from any path in `path_set`
    let has_path_prefix = |path: &[String], set: &HashSet<Arc<[String]>>| -> bool {
        if path.is_empty() || set.is_empty() {
            return false;
        }
        for len in 1..=path.len() {
            if set.contains(&path[..len]) {
                return true;
            }
        }
        false
    };

    for &ei in &part.rows {
        let e = &scene_ref.entities[ei];
        if ei.is_multiple_of(1024) {
            crate::cache_version::check_cancelled()?;
        }
        if e.occluded_by_wipeout || e.nonplot_in_source {
            continue;
        }
        let on_layer = selected.is_empty() || selected.contains(&e.layer.to_ascii_lowercase());
        if !on_layer {
            continue;
        }
        let in_opening_insert = has_path_prefix(&e.insert_handle_path, &opening_insert_paths);
        let path_kind = if in_opening_insert {
            None
        } else {
            e.block_path.iter().find_map(|b| opening_name_kind(b))
        };
        let in_opening_block = in_opening_insert || path_kind.is_some();
        let in_window_block = has_path_prefix(&e.insert_handle_path, &window_insert_paths)
            || path_kind == Some(OpeningNameKind::Window);
        let in_small_repeated_block =
            has_path_prefix(&e.insert_handle_path, &fixture_insert_paths);
        // The layer-only window insert this entity sits in, if any (#1359 review).
        let layer_window_insert = if in_opening_insert && !layer_window_inserts.is_empty() {
            (1..=e.insert_handle_path.len())
                .find_map(|len| layer_window_inserts.get(&e.insert_handle_path[..len]).copied())
        } else {
            None
        };
        let role = classify_entity_role(
            pack,
            &e.layer,
            Some(e.aci as i16),
            e.lineweight_mm,
            e.linetype.as_deref(),
            e.block_path.last().map(String::as_str),
            in_opening_block,
        );

        // Room text binding (TEXT / MTEXT / ATTRIB / decoded proxy text)
        if matches!(
            e.etype.as_str(),
            "TEXT" | "MTEXT" | "ATTRIB" | "ACAD_PROXY_TEXT"
        ) {
            if let Some(txt) = e.text.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let xy = if e.bbox[0].is_finite()
                    && e.bbox[1].is_finite()
                    && e.bbox[2].is_finite()
                    && e.bbox[3].is_finite()
                {
                    [0.5 * (e.bbox[0] + e.bbox[2]), 0.5 * (e.bbox[1] + e.bbox[3])]
                } else if let Some(&pt) = e.points.first() {
                    pt
                } else {
                    continue;
                };
                if !is_segment_in_excluded_box(xy, xy, excluded_table_bboxes) {
                    let rules = pack.and_then(|p| p.takeoff.room_labels.as_ref());
                    room_texts.push(RoomText::from_label_with_raw(
                        txt,
                        e.raw_text.as_deref(),
                        e.etype == "MTEXT",
                        rules,
                        xy,
                    ));
                }
            }
            continue;
        }

        // ARC entities: curved walls (ExplicitWall) or door swing arcs
        if e.etype == "ARC" {
            if role == EntityRole::ExplicitWall {
                let sampled = match e.projected_arc.as_deref() {
                    Some(pa) => {
                        wall_curves.insert(ei, w_min);
                        sample_projected_arc(pa, w_min)
                    }
                    None => e.points.clone(),
                };
                for pair in sampled.windows(2) {
                    if (pair[1][0] - pair[0][0]).hypot(pair[1][1] - pair[0][1]) > 1e-6 {
                        all_segs.push(RawSeg {
                            a: pair[0],
                            b: pair[1],
                            layer: e.layer.clone(),
                            scene_row: Some(ei),
                            handle_hex: e.handle_hex.clone(),
                            lineweight_mm: e.lineweight_mm,
                            in_small_repeated_block,
                            is_wall_layer: true,
                            from_line: false,
                            curved_wall: true,
                        });
                    }
                }
                if !in_small_repeated_block { wall_arc_candidates.extend(door_arc_from_entity(e, g_min, g_max)); }
                continue;
            }
            // Door blocks are small enough to be tagged as fixtures, but their swing arc is
            // still the door's (#1342). A window block's arc is never a door swing.
            let door_block_arc = in_opening_block && !in_window_block;
            if (!in_small_repeated_block || door_block_arc)
                && !in_window_block
                && !matches!(
                    role,
                    EntityRole::AxisGridline | EntityRole::NonWall | EntityRole::ColumnObstacle
                )
            {
                let before = door_arcs.len();
                door_arcs.extend(door_arc_from_entity(e, g_min, g_max));
                // A swing arc puts a door on its layer and on the layer of the opening insert
                // it is drawn in, so neither layer reads as a window layer (#1359 review).
                if door_arcs.len() > before {
                    door_layers.insert(e.layer.to_ascii_lowercase());
                    if let Some(k) = layer_window_insert {
                        door_layers.insert(layer_windows[k].layer.clone());
                    }
                }
            }
            continue;
        }

        if e.etype == "HATCH" { push_solid_hatch_wall_segs(e, &mut HatchSegSink { scene_row: ei, all_segs: &mut all_segs, col_segs: &mut col_segs, island_polys: &mut island_polys, excluded_table_bboxes }, &HatchSegParams { role, w_min, min_island_area_cad, max_island_area_cad, in_small_repeated_block }); continue; }

        // Use the scene ring once. Stitching its chords via col_segs can duplicate the obstacle.
        if role == EntityRole::ColumnObstacle && e.closed
            && matches!(e.etype.as_str(), "CIRCLE" | "ELLIPSE" | "SPLINE")
        {
            let area = poly_signed_area(&e.points).abs();
            if e.points.len() >= 3 && (min_island_area_cad..=max_island_area_cad).contains(&area) {
                island_polys.push((e.points.clone(), RingSources::entity(ei)));
            }
            continue;
        }
        // Linear & polyline wall/column/opening geometry
        let is_line = e.etype == "LINE";
        let is_poly = matches!(
            e.etype.as_str(),
            "LWPOLYLINE" | "POLYLINE" | "POLYLINE2D" | "POLYLINE3D"
        );
        if !is_line && !is_poly {
            continue;
        }

        if matches!(role, EntityRole::AxisGridline | EntityRole::NonWall) {
            continue;
        }

        let is_wall_ly = role == EntityRole::ExplicitWall;
        let is_col = role == EntityRole::ColumnObstacle;
        let is_open_ly = role == EntityRole::OpeningHint;
        // An exploded window frame on a window layer marks its hole as a window (#1342), unless
        // that layer also carries a door (`settle_layer_windows`). The role above already
        // counted this layer's hit, so re-read it without counting.
        let loose_window_frame = is_open_ly
            && !in_opening_block
            && read_opening_name(&e.layer).map(|(k, _)| k) == Some(OpeningNameKind::Window);

        if is_line {
            if e.points.len() < 2 {
                continue;
            }
            let a = e.points[0];
            let b = e.points[1];
            let seg_len = (b[0] - a[0]).hypot(b[1] - a[1]);
            if is_col {
                if seg_len >= w_min * 0.25 {
                    col_segs.push((a, b, Some(ei)));
                }
                continue;
            }
            if is_open_ly {
                if seg_len >= g_min * 0.4 && seg_len <= g_max * 1.25 {
                    opening_hints.push(OpeningHint {
                        bbox: [
                            a[0].min(b[0]),
                            a[1].min(b[1]),
                            a[0].max(b[0]),
                            a[1].max(b[1]),
                        ],
                        center: [0.5 * (a[0] + b[0]), 0.5 * (a[1] + b[1])],
                        radius: 0.5 * seg_len,
                        seg: Some((a, b)),
                        span: Some(seg_len),
                    });
                    if loose_window_frame {
                        layer_windows.push(LayerWindowSpan {
                            bbox: [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])],
                            layer: e.layer.to_ascii_lowercase(),
                        });
                    }
                }
                continue;
            }
            // Tier 3 pure-geometry exclusions for unclassified Candidate segments:
            // schedule frames, geometric AxisGrid lines, and non-XREF fixture/equipment blocks.
            if !is_wall_ly {
                if is_segment_in_excluded_box(a, b, excluded_table_bboxes) {
                    continue;
                }
                if let Some(grid) = axis_grid {
                    if axis_grid_layers.contains(&e.layer.to_ascii_lowercase())
                        && is_segment_on_axis_grid(a, b, grid, axis_tol)
                    {
                        continue;
                    }
                }
                // Record candidate doorway-length LINEs BEFORE skipping small blocks so
                // INSERT door blocks (e.g. `d9`) are still recoverable geometrically when
                // layer/block lexicons are non-standard or ablated.
                if seg_len >= g_min * 0.45 && seg_len <= g_max * 1.25 {
                    geo_leaf_cands.push((a, b, e.layer.clone()));
                }
                if in_small_repeated_block {
                    continue;
                }
            }
            if seg_len >= w_min * 0.4 {
                all_segs.push(RawSeg {
                    a,
                    b,
                    layer: e.layer.clone(),
                    scene_row: Some(ei),
                    handle_hex: e.handle_hex.clone(),
                    lineweight_mm: e.lineweight_mm,
                    in_small_repeated_block,
                    is_wall_layer: is_wall_ly,
                    from_line: true,
                    curved_wall: false,
                });
            }
            continue;
        }

        // Polyline (LWPOLYLINE / POLYLINE / POLYLINE2D / POLYLINE3D)
        let has_bulge_curves = e.curve_segments.is_some();
        let curved_wall = is_wall_ly && has_bulge_curves;
        let pts = if let Some(segments) = e.curve_segments.as_deref().filter(|_| curved_wall) {
            wall_curves.insert(ei, w_min);
            wall_points(segments, e.closed, w_min)
        } else {
            e.points.clone()
        };

        if pts.len() < 2 {
            continue;
        }
        if is_open_ly && !is_col {
            let bb = poly_bbox(&pts);
            let p0 = pts[0];
            let p1 = pts[pts.len() - 1];
            let mut max_d = (p1[0] - p0[0]).hypot(p1[1] - p0[1]);
            let mut far_pair = (p0, p1);
            for i in 0..pts.len().min(16) {
                for j in (i + 1)..pts.len().min(16) {
                    let d = (pts[j][0] - pts[i][0]).hypot(pts[j][1] - pts[i][1]);
                    if d > max_d {
                        max_d = d;
                        far_pair = (pts[i], pts[j]);
                    }
                }
            }
            if max_d >= g_min * 0.4 && max_d <= g_max * 1.5 {
                opening_hints.push(OpeningHint {
                    bbox: bb,
                    center: [
                        0.5 * (far_pair.0[0] + far_pair.1[0]),
                        0.5 * (far_pair.0[1] + far_pair.1[1]),
                    ],
                    radius: 0.5 * max_d,
                    seg: Some(far_pair),
                    span: Some(max_d),
                });
                if loose_window_frame {
                    layer_windows.push(LayerWindowSpan { bbox: bb, layer: e.layer.to_ascii_lowercase() });
                }
            }
            continue;
        }
        if e.closed && pts.len() >= 3 {
            let area = poly_signed_area(&pts).abs();
            if area >= min_island_area_cad
                && area <= max_island_area_cad
                && (is_wall_ly || is_col)
            {
                island_polys.push((pts.clone(), RingSources::entity(ei)));
            }
            if is_col {
                let n = pts.len();
                for i in 0..n {
                    let a = pts[i];
                    let b = pts[(i + 1) % n];
                    if (b[0] - a[0]).hypot(b[1] - a[1]) >= w_min * 0.25 {
                        col_segs.push((a, b, Some(ei)));
                    }
                }
            }
        } else if is_col {
            for win in pts.windows(2) {
                if (win[1][0] - win[0][0]).hypot(win[1][1] - win[0][1]) >= w_min * 0.25 {
                    col_segs.push((win[0], win[1], Some(ei)));
                }
            }
        }
        if !is_col {
            if !is_wall_ly && in_small_repeated_block {
                continue;
            }
            let n = pts.len();
            let count = if e.closed { n } else { n - 1 };
            for i in 0..count {
                let a = pts[i];
                let b = pts[(i + 1) % n];
                if !is_wall_ly && is_segment_in_excluded_box(a, b, excluded_table_bboxes) {
                    continue;
                }
                if (b[0] - a[0]).hypot(b[1] - a[1]) >= w_min * 0.4 {
                    all_segs.push(RawSeg {
                        a,
                        b,
                        layer: e.layer.clone(),
                        scene_row: Some(ei),
                        handle_hex: e.handle_hex.clone(),
                        lineweight_mm: e.lineweight_mm,
                        in_small_repeated_block,
                        is_wall_layer: is_wall_ly,
                        from_line: false,
                        curved_wall,
                    });
                }
            }
        }
    }

    // Tier 2: Incorporate native TArch walls/openings/spaces/sheet bboxes (reusing caller's predecoded report when provided)
    let mut tarch_spaces: Vec<DecodedTarchSpace> = Vec::new();
    let mut sheet_table_bboxes: Vec<[f64; 4]> = Vec::new();
    if let Some(tarch) = predecoded_tarch {
    collect_tarch_entities(
        tarch,
        &TarchIngestCtx {
            selected,
            do_rot,
            cos_a,
            sin_a,
            w_min,
            unit_to_mm,
            area_to_m2,
            unit_inferred,
        },
        &mut TarchIngestSink {
            all_segs: &mut all_segs,
            opening_hints: &mut opening_hints,
            tarch_spaces: &mut tarch_spaces,
            sheet_table_bboxes: &mut sheet_table_bboxes,
            window_spans: &mut window_spans,
            door_layers: &mut door_layers,
        },
    );
    }
    let window_spans = settle_layer_windows(window_spans, layer_windows, &door_layers);
    if !sheet_table_bboxes.is_empty() {
        room_texts.retain(|rt| !is_segment_in_excluded_box(rt.xy, rt.xy, &sheet_table_bboxes));
        all_segs.retain(|s| {
            s.is_wall_layer || !is_segment_in_excluded_box(s.a, s.b, &sheet_table_bboxes)
        });
    }
    prune_door_swing_geometry(&mut DoorSwingPruneOpts {
        all_segs: &mut all_segs, geo_leaf_cands: &mut geo_leaf_cands, door_arcs: &door_arcs,
        wall_arc_candidates: &wall_arc_candidates, rules: &rules, w_min, mm_to_unit,
    });

    // If huge drawing with explicit wall layers, focus on explicit wall layers to keep runtime crisp,
    // and always record dropped segments in `degradation` so callers can distinguish truncation (#7.13).
    let mut degradation = cad_kernel::DegradationMeta::default();
    let total_raw_segs = all_segs.len();
    let explicit_wall_count = all_segs.iter().filter(|s| s.is_wall_layer).count();
    let mut segments_filtered = 0usize;
    let mut cand_segs: Vec<RawSeg> = if explicit_wall_count >= 4 && total_raw_segs > 4000 {
        let kept: Vec<RawSeg> = all_segs.into_iter().filter(|s| s.is_wall_layer).collect();
        segments_filtered = total_raw_segs.saturating_sub(kept.len());
        if segments_filtered > 0 {
            degradation.push(format!(
                "virtual_rooms_wall_layer_filter_applied(kept={},dropped={})",
                kept.len(),
                segments_filtered
            ));
        }
        kept
    } else {
        all_segs
    };
    let mut overflow_named_segs: Vec<RawSeg> = Vec::new();
    if cand_segs.len() > budget.max_cand_segments {
        let before = cand_segs.len();
        let mut indexed: Vec<(f64, RawSeg)> = cand_segs
            .into_iter()
            .map(|s| ((s.b[0] - s.a[0]).hypot(s.b[1] - s.a[1]), s))
            .collect();
        indexed.sort_by(|a, b| {
            b.0.total_cmp(&a.0)
                .then_with(|| a.1.a[0].total_cmp(&b.1.a[0]))
                .then_with(|| a.1.a[1].total_cmp(&b.1.a[1]))
                .then_with(|| a.1.b[0].total_cmp(&b.1.b[0]))
                .then_with(|| a.1.b[1].total_cmp(&b.1.b[1]))
        });
        let dropped = before.saturating_sub(budget.max_cand_segments);
        segments_filtered = segments_filtered.saturating_add(dropped);
        degradation.push(format!(
            "virtual_rooms_segment_cap_applied(kept={},dropped={dropped})",
            budget.max_cand_segments
        ));
        let mut iter = indexed.into_iter().map(|(_, s)| s);
        cand_segs = iter.by_ref().take(budget.max_cand_segments).collect();
        if explicit_wall_count == 0 {
            overflow_named_segs = iter
                .filter(|s| s.layer != "0")
                .take(budget.max_cand_segments)
                .collect();
        }
    }

    let door_ctx = DoorOpeningCollectCtx {
        unit_to_mm,
        mm_to_unit,
        door_min_mm: rules.door_min_mm,
        door_max_mm: rules.door_max_mm,
        wall_max: w_max,
        window_spans,
    };
    if cand_segs.len() < 4 {
        let virtual_rooms = if tarch_spaces.is_empty() {
            Vec::new()
        } else {
            let text_tree = build_room_text_tree(&room_texts);
            reconcile_rooms_with_tarch_spaces(
                Vec::new(),
                &tarch_spaces,
                &room_texts,
                &text_tree,
                &TarchReconcileCtx {
                    scene: scene_ref,
                    axis_grid,
                    mm_to_unit,
                    unit_inferred,
                },
            )
        };
        let (total_m2, area_m2_unavailable_reason) =
            compute_rooms_total_m2(&virtual_rooms, unit_inferred);
        return Ok(VirtualRoomsReport {
            unit_to_mm,
            unit_inferred,
            scale_source: String::new(),
            area_m2_unavailable_reason,
            wall_pairs_detected: 0,
            virtual_bridges_inserted: 0,
            virtual_rooms,
            virtual_rooms_total_area_m2: total_m2,
            door_openings: collect_door_openings(&door_arcs, &[], &door_ctx),
            segments_filtered,
            door_openings_truncated: false,
            degradation,
        });
    }

    // ========================================================================
    // Step 1: Parallel Double-Line Wall Pair Detector
    // ========================================================================
    crate::cache_version::check_cancelled()?;
    let cos_ang_tol = 3.0_f64.to_radians().cos();
    let comb_n_tol = (w_min * 0.25).max(10.0 * mm_to_unit);
    let mut step1_checks = 0u64;
    let mut step1_budget_hit = false;

    let mut seg_dirs: Vec<Option<([f64; 2], [f64; 2], f64)>>;
    let mut seg_tree: RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>;
    let mut primary_pair_cands: Vec<(usize, usize, f64, [f64; 2], [f64; 2], f64, f64, f64, f64)>;
    let mut short_pair_cands: Vec<(usize, usize, f64, [f64; 2], [f64; 2], f64, f64, f64, f64)>;
    let mut is_comb_hatch: Vec<bool>;
    let mut allowed_geo_wall_layers: Option<HashSet<String>> = None;

    let mut pass = 0u8;
    loop {
        seg_dirs = cand_segs.iter().map(|s| canonical_dir(s.a, s.b)).collect();
        seg_tree = RTree::bulk_load(
            cand_segs
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    GeomWithData::new(
                        Rectangle::from_corners(
                            [s.a[0].min(s.b[0]), s.a[1].min(s.b[1])],
                            [s.a[0].max(s.b[0]), s.a[1].max(s.b[1])],
                        ),
                        i,
                    )
                })
                .collect::<Vec<_>>(),
        );
        primary_pair_cands = Vec::new();
        short_pair_cands = Vec::new();
        // Track distinct parallel normal offsets per segment to reject exploded hatches / periodic
        // combs (>= 4 distinct parallel neighbors overlapping within [w_min, w_max]) purely geometrically.
        let mut seg_parallel_offsets: Vec<Vec<f64>> = vec![Vec::new(); cand_segs.len()];

        'step1_pairs: for i in 0..cand_segs.len() {
            if i.is_multiple_of(256) {
                crate::cache_version::check_cancelled()?;
            }
            let Some((u_i, n_i, _len_i)) = seg_dirs[i] else {
                continue;
            };
            let si = &cand_segs[i];
            let ti0 = si.a[0] * u_i[0] + si.a[1] * u_i[1];
            let ti1 = si.b[0] * u_i[0] + si.b[1] * u_i[1];
            let (ti_lo, ti_hi) = (ti0.min(ti1), ti0.max(ti1));
            let ni_off = si.a[0] * n_i[0] + si.a[1] * n_i[1];

            let env = AABB::from_corners(
                [si.a[0].min(si.b[0]) - w_max, si.a[1].min(si.b[1]) - w_max],
                [si.a[0].max(si.b[0]) + w_max, si.a[1].max(si.b[1]) + w_max],
            );
            for nb in seg_tree.locate_in_envelope_intersecting(env) {
                step1_checks += 1;
                if step1_checks > budget.max_step1_checks {
                    step1_budget_hit = true;
                    break 'step1_pairs;
                }
                if step1_checks.is_multiple_of(4096) {
                    crate::cache_version::check_cancelled()?;
                }
                let j = nb.data;
                if j <= i {
                    continue;
                }
                let Some((u_j, _n_j, _len_j)) = seg_dirs[j] else {
                    continue;
                };
                let dot = (u_i[0] * u_j[0] + u_i[1] * u_j[1]).abs();
                if dot < cos_ang_tol {
                    continue;
                }
                let sj = &cand_segs[j];
                // Unclassified candidate segments only pair within their own layer (0 pairs with 0;
                // named layers pair with themselves; explicit wall layers may pair across wall sub-layers).
                if !si.layer.eq_ignore_ascii_case(&sj.layer)
                    && !(si.is_wall_layer && sj.is_wall_layer)
                {
                    continue;
                }
                if !(si.is_wall_layer && sj.is_wall_layer) && pen_weight_mismatch(si.lineweight_mm, sj.lineweight_mm) { continue; }
                let nj_a = sj.a[0] * n_i[0] + sj.a[1] * n_i[1];
                let nj_b = sj.b[0] * n_i[0] + sj.b[1] * n_i[1];
                let nj_off = 0.5 * (nj_a + nj_b);
                let d_perp = (nj_off - ni_off).abs();
                if d_perp < w_min || d_perp > w_max {
                    continue;
                }
                let tj0 = sj.a[0] * u_i[0] + sj.a[1] * u_i[1];
                let tj1 = sj.b[0] * u_i[0] + sj.b[1] * u_i[1];
                let (tj_lo, tj_hi) = (tj0.min(tj1), tj0.max(tj1));
                let ov_lo = ti_lo.max(tj_lo);
                let ov_hi = ti_hi.min(tj_hi);
                let overlap = ov_hi - ov_lo;
                let min_overlap = if si.is_wall_layer && sj.is_wall_layer {
                    d_perp * 1.1
                } else {
                    d_perp * 1.5
                };
                if overlap >= min_overlap {
                    // Record distinct parallel normal offsets on both segments (capped at 5)
                    if seg_parallel_offsets[i].len() < 5
                        && !seg_parallel_offsets[i]
                            .iter()
                            .any(|&v| (v - nj_off).abs() <= comb_n_tol)
                    {
                        seg_parallel_offsets[i].push(nj_off);
                    }
                    if seg_parallel_offsets[j].len() < 5
                        && !seg_parallel_offsets[j]
                            .iter()
                            .any(|&v| (v - ni_off).abs() <= comb_n_tol)
                    {
                        seg_parallel_offsets[j].push(ni_off);
                    }
                    primary_pair_cands.push((i, j, d_perp, u_i, n_i, ov_lo, ov_hi, ni_off, nj_off));
                } else if overlap >= d_perp * 0.35
                    && short_pair_cands.len() < budget.max_wall_strips
                    && ((si.is_wall_layer && sj.is_wall_layer)
                        || si.layer.eq_ignore_ascii_case(&sj.layer))
                {
                    short_pair_cands.push((i, j, d_perp, u_i, n_i, ov_lo, ov_hi, ni_off, nj_off));
                }
            }
        }

        // Reject periodic parallel combs / exploded hatches (>= 4 distinct parallel neighbor tracks
        // on unclassified Candidate segments) before committing confirmed double-line walls.
        is_comb_hatch = (0..cand_segs.len())
            .map(|i| !cand_segs[i].is_wall_layer && seg_parallel_offsets[i].len() >= 4)
            .collect();

        // Tier 3 pure-geometry architectural wall-layer corroboration (ZERO lexicons):
        // On large cluttered multi-layer drawings (`cand_segs > 2000`) when no explicit wall layers
        // were provided (e.g. non-English/arbitrary layer names or `MAIYULAO_DISABLE_DOMAIN_LEXICONS=1`),
        // real architectural double-line wall layers exhibit BOTH:
        //   1) High clean double-line wall purity (`clean_paired / total >= 0.40`, `comb_ratio < 0.25`), AND
        //   2) Direct geometric contact with detected door swing ARCs (which terminate at wall openings,
        //      never inside unrelated facade elevations or hatch clutter on layer "0").
        // When at least one named non-"0" layer satisfies both geometric criteria, narrow `cand_segs`
        // to those geometrically corroborated wall layers (restoring any short door nibs / jamb caps
        // previously evicted by layer-"0" clutter under `max_cand_segments`) and re-run Step 1 cleanly.
        if pass == 0
            && explicit_wall_count == 0
            && cand_segs.len() > 2000
            && !primary_pair_cands.is_empty()
        {
            let mut layer_total: HashMap<String, usize> = HashMap::new();
            let mut layer_comb: HashMap<String, usize> = HashMap::new();
            for (i, s) in cand_segs.iter().enumerate() {
                let lk = s.layer.to_ascii_lowercase();
                *layer_total.entry(lk.clone()).or_insert(0) += 1;
                if is_comb_hatch[i] {
                    *layer_comb.entry(lk).or_insert(0) += 1;
                }
            }
            let mut layer_clean_segs: HashMap<String, HashSet<usize>> = HashMap::new();
            let mut layer_clean_pairs: HashMap<String, usize> = HashMap::new();
            for &(i, j, _, _, _, _, _, _, _) in &primary_pair_cands {
                if is_comb_hatch[i] || is_comb_hatch[j] {
                    continue;
                }
                let lk = cand_segs[i].layer.to_ascii_lowercase();
                *layer_clean_pairs.entry(lk.clone()).or_insert(0) += 1;
                let set = layer_clean_segs.entry(lk).or_default();
                set.insert(i);
                set.insert(j);
            }
            // Count how many door swing ARCs touch each clean double-line layer
            let mut layer_door_hits: HashMap<String, usize> = HashMap::new();
            if !door_arcs.is_empty() {
                let arc_tol = w_max * 1.5;
                for da in &door_arcs {
                    let mut touched: HashSet<String> = HashSet::new();
                    for pt in [da.center, da.start_pt, da.end_pt] {
                        let env = AABB::from_corners(
                            [pt[0] - arc_tol, pt[1] - arc_tol],
                            [pt[0] + arc_tol, pt[1] + arc_tol],
                        );
                        for nb in seg_tree.locate_in_envelope_intersecting(env) {
                            let k = nb.data;
                            if is_comb_hatch[k] {
                                continue;
                            }
                            let lk = cand_segs[k].layer.to_ascii_lowercase();
                            if layer_clean_segs.get(&lk).is_some_and(|s| s.contains(&k))
                                && dist_pt_seg(pt, cand_segs[k].a, cand_segs[k].b) <= arc_tol
                            {
                                touched.insert(lk);
                            }
                        }
                    }
                    for lk in touched {
                        *layer_door_hits.entry(lk).or_insert(0) += 1;
                    }
                }
            }
            let mut geo_wall_layers: HashSet<String> = HashSet::new();
            let mut has_corroborated_named_wall = false;
            for (lk, &tot) in &layer_total {
                if tot == 0 {
                    continue;
                }
                let clean_pairs = layer_clean_pairs.get(lk).copied().unwrap_or(0);
                let clean_segs = layer_clean_segs.get(lk).map(HashSet::len).unwrap_or(0);
                let comb_segs = layer_comb.get(lk).copied().unwrap_or(0);
                let door_hits = layer_door_hits.get(lk).copied().unwrap_or(0);
                let purity = clean_segs as f64 / tot as f64;
                let comb_ratio = comb_segs as f64 / tot as f64;
                if lk != "0" && clean_pairs >= 10 && purity >= 0.40 && comb_ratio < 0.25 && door_hits >= 1 {
                    has_corroborated_named_wall = true;
                }
                if lk != "0" && clean_pairs >= 4 && purity >= 0.40 && comb_ratio < 0.25 && door_hits >= 1 {
                    geo_wall_layers.insert(lk.clone());
                }
            }
            if has_corroborated_named_wall && !geo_wall_layers.is_empty() && !step1_budget_hit {
                let mut narrowed: Vec<RawSeg> = cand_segs
                    .iter()
                    .filter(|s| geo_wall_layers.contains(&s.layer.to_ascii_lowercase()))
                    .cloned()
                    .collect();
                for s in overflow_named_segs.drain(..) {
                    if narrowed.len() >= budget.max_cand_segments {
                        break;
                    }
                    if geo_wall_layers.contains(&s.layer.to_ascii_lowercase()) {
                        narrowed.push(s);
                    }
                }
                if narrowed.len() >= 4 {
                    for s in &mut narrowed {
                        s.is_wall_layer = true;
                    }
                    cand_segs = narrowed;
                    allowed_geo_wall_layers = Some(geo_wall_layers);
                    pass = 1;
                    continue;
                }
                allowed_geo_wall_layers = Some(geo_wall_layers);
            }
        }
        break;
    }

    let mut confirmed_wall: Vec<bool> = vec![false; cand_segs.len()];
    let mut wall_strips: Vec<WallStrip> = Vec::new();
    let mut seen_strip_keys: HashSet<(i32, i64, i64, i64, i64)> = HashSet::new();
    let strip_key_inv = 1.0 / (w_min * 0.05).max(1e-3);
    let mut wall_strip_cap_hit = false;
    let push_wall_strip = |ws: WallStrip,
                               strips: &mut Vec<WallStrip>,
                               seen: &mut HashSet<(i32, i64, i64, i64, i64)>,
                               cap_hit: &mut bool| {
        if strips.len() >= budget.max_wall_strips {
            *cap_hit = true;
            return;
        }
        let key = (
            angle_bucket(ws.u),
            (ws.n_min * strip_key_inv).round() as i64,
            (ws.n_max * strip_key_inv).round() as i64,
            (ws.t_min * strip_key_inv).round() as i64,
            (ws.t_max * strip_key_inv).round() as i64,
        );
        if seen.insert(key) {
            strips.push(ws);
        }
    };
    let mut wall_pairs_detected = 0usize;

    let heavy_pair_min_lw = compute_bimodal_heavy_pen_wall_cutoff(explicit_wall_count, &primary_pair_cands, &is_comb_hatch, &cand_segs);

    for (i, j, _d_perp, u_i, n_i, ov_lo, ov_hi, ni_off, nj_off) in primary_pair_cands {
        if is_comb_hatch[i] || is_comb_hatch[j] || pair_below_heavy_pen_cutoff(heavy_pair_min_lw, &cand_segs[i], &cand_segs[j]) { continue; }
        if let Some(ref allowed) = allowed_geo_wall_layers {
            if !allowed.contains(&cand_segs[i].layer.to_ascii_lowercase()) {
                continue;
            }
        }
        confirmed_wall[i] = true;
        confirmed_wall[j] = true;
        wall_pairs_detected += 1;
        push_wall_strip(
            WallStrip {
                source_pair: Some([cand_segs[i].scene_row, cand_segs[j].scene_row]),
                u: u_i,
                n: n_i,
                t_min: ov_lo,
                t_max: ov_hi,
                n_min: ni_off.min(nj_off),
                n_max: ni_off.max(nj_off),
            },
            &mut wall_strips,
            &mut seen_strip_keys,
            &mut wall_strip_cap_hit,
        );
    }

    // Second pass: promote short corner door nibs (>= 0.35 * d_perp) adjacent to corners/parallel walls,
    // while strictly excluding perpendicular jamb end-caps that span between two parallel faces of an
    // intersecting wall (which otherwise create phantom interior wall tracks and destroy `is_jamb_cap`).
    let jamb_snap = (w_min * 0.4).max(15.0 * mm_to_unit);
    if !short_pair_cands.is_empty() && !step1_budget_hit {
        let confirmed_primary = confirmed_wall.clone();
        let mut piers = Vec::new();
        let is_perpendicular_jamb_cap = |idx: usize, mate: usize, checks: &mut u64| -> bool {
            let Some((u_s, _, len_s)) = seg_dirs[idx] else {
                return false;
            };
            if len_s < w_min * 0.75 || len_s > w_max * 1.35 {
                return false;
            }
            let s = &cand_segs[idx];
            let tol = jamb_snap * 1.2;
            let collect_perp = |pt: [f64; 2], checks: &mut u64| -> Vec<(usize, [f64; 2], f64, f64)> {
                let mut hits = Vec::new();
                let env = AABB::from_corners([pt[0] - tol, pt[1] - tol], [pt[0] + tol, pt[1] + tol]);
                for nb in seg_tree.locate_in_envelope_intersecting(env) {
                    *checks += 1;
                    if *checks > budget.max_step1_checks {
                        break;
                    }
                    let k = nb.data;
                    if k == idx || !confirmed_primary[k] {
                        continue;
                    }
                    let sk = &cand_segs[k];
                    let Some((uk, _, klen)) = seg_dirs[k] else {
                        continue;
                    };
                    if klen < w_min * 0.9 || (u_s[0] * uk[0] + u_s[1] * uk[1]).abs() > 0.25 {
                        continue;
                    }
                    if dist_pt_seg(pt, sk.a, sk.b) <= tol {
                        let t0 = sk.a[0] * uk[0] + sk.a[1] * uk[1];
                        let t1 = sk.b[0] * uk[0] + sk.b[1] * uk[1];
                        hits.push((k, uk, t0.min(t1), t0.max(t1)));
                    }
                }
                hits
            };
            let perp_a = collect_perp(s.a, checks);
            if perp_a.is_empty() {
                return false;
            }
            let perp_b = collect_perp(s.b, checks);
            for &(ka, ua, ta0, ta1) in &perp_a {
                for &(kb, ub, tb0, tb1) in &perp_b {
                    *checks += 1;
                    if *checks > budget.max_step1_checks {
                        return true;
                    }
                    if ka == kb {
                        continue;
                    }
                    let dot = ua[0] * ub[0] + ua[1] * ub[1];
                    if dot.abs() < 0.95 {
                        continue;
                    }
                    let (b0, b1) = if dot >= 0.0 { (tb0, tb1) } else { (-tb1, -tb0) };
                    let ov = ta1.min(b1) - ta0.max(b0);
                    if ov >= w_min * 0.5 && !is_capped_corner_pier(
                        [s, &cand_segs[mate]], [&cand_segs[ka], &cand_segs[kb]],
                        w_max, 1.0 / strip_key_inv,
                    ) {
                        return true;
                    }
                }
            }
            false
        };
        let touches_confirmed_corner =
            |pt: [f64; 2], u_ref: [f64; 2], checks: &mut u64| -> bool {
                let env = AABB::from_corners(
                    [pt[0] - jamb_snap * 1.6, pt[1] - jamb_snap * 1.6],
                    [pt[0] + jamb_snap * 1.6, pt[1] + jamb_snap * 1.6],
                );
                for nb in seg_tree.locate_in_envelope_intersecting(env) {
                    *checks += 1;
                    if *checks > budget.max_step1_checks {
                        return false;
                    }
                    let k = nb.data;
                    if !confirmed_primary[k] {
                        continue;
                    }
                    let Some((uk, _, _)) = seg_dirs[k] else {
                        continue;
                    };
                    let sk = &cand_segs[k];
                    let d = dist_pt_seg(pt, sk.a, sk.b);
                    if d <= jamb_snap * 1.5
                        && ((uk[0] * u_ref[0] + uk[1] * u_ref[1]).abs() < 0.35
                            || (uk[0] * u_ref[0] + uk[1] * u_ref[1]).abs() > 0.95)
                    {
                        return true;
                    }
                }
                false
            };
        for (sc_idx, (i, j, _d_perp, u_i, n_i, ov_lo, ov_hi, ni_off, nj_off)) in
            short_pair_cands.into_iter().enumerate()
        {
            if sc_idx.is_multiple_of(256) {
                crate::cache_version::check_cancelled()?;
            }
            if is_comb_hatch[i] || is_comb_hatch[j] || pair_below_heavy_pen_cutoff(heavy_pair_min_lw, &cand_segs[i], &cand_segs[j]) { continue; }
            if let Some(ref allowed) = allowed_geo_wall_layers {
                if !allowed.contains(&cand_segs[i].layer.to_ascii_lowercase()) {
                    continue;
                }
            }
            if step1_checks > budget.max_step1_checks {
                step1_budget_hit = true;
                break;
            }
            if is_perpendicular_jamb_cap(i, j, &mut step1_checks)
                || is_perpendicular_jamb_cap(j, i, &mut step1_checks)
            {
                continue;
            }
            let si = &cand_segs[i];
            let sj = &cand_segs[j];
            let corner_adj = touches_confirmed_corner(si.a, u_i, &mut step1_checks)
                || touches_confirmed_corner(si.b, u_i, &mut step1_checks)
                || touches_confirmed_corner(sj.a, u_i, &mut step1_checks)
                || touches_confirmed_corner(sj.b, u_i, &mut step1_checks);
            let strip = WallStrip {
                source_pair: Some([si.scene_row, sj.scene_row]),
                u: u_i, n: n_i, t_min: ov_lo, t_max: ov_hi,
                n_min: ni_off.min(nj_off), n_max: ni_off.max(nj_off),
            };
            if corner_adj {
                confirmed_wall[i] = true;
                confirmed_wall[j] = true;
                wall_pairs_detected += 1;
                push_wall_strip(strip, &mut wall_strips, &mut seen_strip_keys, &mut wall_strip_cap_hit);
            } else if strip.pier_faces(si, sj, strip_key_inv) {
                piers.push((i, j, strip));
            }
        }
        step1_budget_hit |= step1_checks > budget.max_step1_checks;
        if !step1_budget_hit && !wall_strip_cap_hit && !piers.is_empty() {
            crate::cache_version::check_cancelled()?;
            let run = door_piers(piers, &wall_strips, &cand_segs, g_min..=g_max, strip_key_inv);
            wall_strip_cap_hit = run.len() > budget.max_wall_strips.saturating_sub(wall_strips.len());
            let count = if wall_strip_cap_hit { 0 } else { run.len() };
            for (i, j, strip) in run.into_iter().take(count) {
                confirmed_wall[i] = true;
                confirmed_wall[j] = true;
                wall_pairs_detected += 1;
                push_wall_strip(strip, &mut wall_strips, &mut seen_strip_keys, &mut wall_strip_cap_hit);
            }
        }
    }
    if step1_budget_hit {
        degradation.push(format!(
            "virtual_rooms_step1_budget_exceeded(checks={step1_checks},limit={})",
            budget.max_step1_checks
        ));
    }

    let snap_tol = (w_min * 0.15).clamp(2.0 * mm_to_unit, 20.0 * mm_to_unit);
    let min_seg_len = (1.0 * mm_to_unit).max(1e-5);
    let mut is_jamb_cap: Vec<bool> = vec![false; cand_segs.len()];
    let mut virtual_bridges: Vec<([f64; 2], [f64; 2])> = Vec::new();
    let mut single_line_mode = false;

    if wall_pairs_detected == 0 {
        let mut sl_indices: Vec<usize> = Vec::new();
        if !step1_budget_hit {
            let cand_explicit_wall_count = cand_segs.iter().filter(|s| s.is_wall_layer).count();
            let has_heavy_stroke = cand_segs
                .iter()
                .any(|s| s.lineweight_mm.is_some_and(|lw| lw >= 0.30));
            let has_arch_signal = cand_explicit_wall_count >= 3
                || room_texts
                    .iter()
                    .any(|rt| room_label_candidate(&rt.text, LabelUse::PlanEvidence).1 > 0)
                || !door_arcs.is_empty()
                || !opening_hints.is_empty()
                || has_heavy_stroke;
            if has_arch_signal {
                let use_only_wall_layer = cand_explicit_wall_count >= 3;
                for (i, s) in cand_segs.iter().enumerate() {
                    if use_only_wall_layer && !s.is_wall_layer {
                        continue;
                    }
                    if !s.is_wall_layer && s.in_small_repeated_block {
                        continue;
                    }
                    if (s.b[0] - s.a[0]).hypot(s.b[1] - s.a[1]) >= min_sl_len {
                        sl_indices.push(i);
                    }
                }
                // Tier 3 pure-geometry filters (ZERO lexicons):
                // 1) Bimodal heavy-lineweight wall clustering on 0-layer / ablated drawings.
                if !use_only_wall_layer {
                    if let Some(heavy) = cluster_heavy_lineweight_indices(&cand_segs, &sl_indices) {
                        sl_indices = heavy;
                    }
                }
                // 2) Exclude overhanging structural gridlines crossing >= 2 walls on both sides.
                let grid_overhang = (300.0 * mm_to_unit).max(w_min);
                sl_indices =
                    filter_overhanging_gridlines(&cand_segs, &sl_indices, snap_tol, grid_overhang);
            }
        }
        if sl_indices.len() >= 3 || cand_segs.iter().filter(|s| s.curved_wall).count() >= 3 {
            for &i in &sl_indices {
                confirmed_wall[i] = true;
            }
            single_line_door_bridges(
                &cand_segs,
                &sl_indices,
                snap_tol,
                g_min,
                g_max,
                sl_cos_face,
                &mut virtual_bridges,
            );
            single_line_mode = true;
        } else {
            let virtual_rooms = if tarch_spaces.is_empty() {
                Vec::new()
            } else {
                let text_tree = build_room_text_tree(&room_texts);
                reconcile_rooms_with_tarch_spaces(
                    Vec::new(),
                    &tarch_spaces,
                    &room_texts,
                    &text_tree,
                    &TarchReconcileCtx {
                        scene: scene_ref,
                        axis_grid,
                        mm_to_unit,
                        unit_inferred,
                    },
                )
            };
            let (total_m2, area_m2_unavailable_reason) =
                compute_rooms_total_m2(&virtual_rooms, unit_inferred);
            let door_openings = collect_door_openings(&door_arcs, &[], &door_ctx);
            return Ok(VirtualRoomsReport {
                unit_to_mm,
                unit_inferred,
                scale_source: String::new(),
                area_m2_unavailable_reason,
                wall_pairs_detected: 0,
                virtual_bridges_inserted: 0,
                virtual_rooms,
                virtual_rooms_total_area_m2: total_m2,
                door_openings,
                segments_filtered,
                door_openings_truncated: false,
                degradation,
            });
        }
    }

    let confirmed_indices: Vec<usize> = (0..cand_segs.len()).filter(|&i| confirmed_wall[i]).collect();
    let jamb_tree = if !single_line_mode {
        // Identify jamb caps (short perpendicular end-caps connecting paired wall ends)
        let mut jamb_tree_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = Vec::new();
        for i in 0..cand_segs.len() {
            if i.is_multiple_of(512) {
                crate::cache_version::check_cancelled()?;
            }
            if step1_checks > budget.max_step1_checks {
                break;
            }
            if confirmed_wall[i] {
                continue;
            }
            let Some((u_i, _, len_i)) = seg_dirs[i] else {
                continue;
            };
            if len_i < w_min * 0.75 || len_i > w_max * 1.35 {
                continue;
            }
            let si = &cand_segs[i];
            let env = AABB::from_corners(
                [si.a[0].min(si.b[0]) - jamb_snap, si.a[1].min(si.b[1]) - jamb_snap],
                [si.a[0].max(si.b[0]) + jamb_snap, si.a[1].max(si.b[1]) + jamb_snap],
            );
            let mut touches_a = false;
            let mut touches_b = false;
            for nb in seg_tree.locate_in_envelope_intersecting(env) {
                step1_checks += 1;
                if step1_checks > budget.max_step1_checks {
                    break;
                }
                let j = nb.data;
                if !confirmed_wall[j] {
                    continue;
                }
                let Some((u_j, _, _)) = seg_dirs[j] else {
                    continue;
                };
                // Perpendicular to wall track (|dot| <= 0.25)
                if (u_i[0] * u_j[0] + u_i[1] * u_j[1]).abs() > 0.25 {
                    continue;
                }
                let sj = &cand_segs[j];
                if dist_pt_seg(si.a, sj.a, sj.b) <= jamb_snap {
                    touches_a = true;
                }
                if dist_pt_seg(si.b, sj.a, sj.b) <= jamb_snap {
                    touches_b = true;
                }
                if touches_a && touches_b {
                    break;
                }
            }
            if touches_a && touches_b {
                is_jamb_cap[i] = true;
                jamb_tree_items.push(GeomWithData::new(
                    Rectangle::from_corners(
                        [si.a[0].min(si.b[0]), si.a[1].min(si.b[1])],
                        [si.a[0].max(si.b[0]), si.a[1].max(si.b[1])],
                    ),
                    i,
                ));
            }
        }
        // Tier-3 pure-geometric door-leaf & window-sill opening hint augmentation (ZERO lexicons):
        // recovers straight angled door leaves & window sills when layer names are non-standard or ablated.
        if !geo_leaf_cands.is_empty() {
            let wall_layers: HashSet<String> = confirmed_indices
                .iter()
                .map(|&ci| cand_segs[ci].layer.to_ascii_lowercase())
                .collect();
            let geo_hints = detect_geometric_opening_hints(
                &geo_leaf_cands,
                &wall_layers,
                &cand_segs,
                &confirmed_wall,
                &is_jamb_cap,
                &seg_dirs,
                &seg_tree,
                g_min,
                g_max,
                jamb_snap,
            );
            opening_hints.extend(geo_hints);
        }
        RTree::bulk_load(jamb_tree_items)
    } else {
        RTree::new()
    };

    let opening_hint_tree = RTree::bulk_load(
        opening_hints
            .iter()
            .enumerate()
            .map(|(i, oh)| {
                GeomWithData::new(
                    Rectangle::from_corners([oh.bbox[0], oh.bbox[1]], [oh.bbox[2], oh.bbox[3]]),
                    i,
                )
            })
            .collect::<Vec<_>>(),
    );

    if !single_line_mode {
    // ========================================================================
    // Step 2: Colinear Wall Track Clustering & Virtual Doorway Bridging
    // ========================================================================
    crate::cache_version::check_cancelled()?;
    struct WallTrack {
        u: [f64; 2],
        n: [f64; 2],
        n_off: f64,
        /// Merged projection intervals `(t_lo, t_hi, p_lo, p_hi)` sorted by `t_lo`
        spans: Vec<(f64, f64, [f64; 2], [f64; 2])>,
    }

    let mut tracks: Vec<WallTrack> = Vec::new();
    // Exact-direction + quantized normal-offset map for O(1) colinear track lookup on
    // orthogonal / same-angle walls, plus per-angle-bucket index of distinct directions
    // for near-parallel (<= 2.5°) fallback without scanning thousands of parallel tracks.
    let mut track_exact_n: HashMap<(i32, i32, i64), Vec<usize>> = HashMap::new();
    let mut bucket_dirs: HashMap<i32, Vec<(i32, i32)>> = HashMap::new();
    let mut dir_tracks: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
    let track_n_tol = (w_min * 0.2).max(12.0 * mm_to_unit);
    let track_n_inv = 1.0 / track_n_tol.max(1e-6);
    let track_cos_tol = TRACK_PARALLEL_TOL_DEG.to_radians().cos();
    let mut step2_ops = 0u64;
    let mut step2_budget_hit = false;

    for (ci_pos, &idx) in confirmed_indices.iter().enumerate() {
        if ci_pos.is_multiple_of(512) {
            crate::cache_version::check_cancelled()?;
        }
        if step2_ops > budget.max_step2_ops {
            step2_budget_hit = true;
            break;
        }
        let Some((u, n, _)) = seg_dirs[idx] else {
            continue;
        };
        let s = &cand_segs[idx];
        let t0 = s.a[0] * u[0] + s.a[1] * u[1];
        let t1 = s.b[0] * u[0] + s.b[1] * u[1];
        let (t_lo, t_hi, p_lo, p_hi) = if t0 <= t1 {
            (t0, t1, s.a, s.b)
        } else {
            (t1, t0, s.b, s.a)
        };
        let n_off = 0.5 * ((s.a[0] * n[0] + s.a[1] * n[1]) + (s.b[0] * n[0] + s.b[1] * n[1]));
        let bucket = angle_bucket(u);
        let dkey = quant_dir(u);
        let nb = (n_off * track_n_inv).floor() as i64;

        let mut found_idx: Option<usize> = None;
        // Fast O(1) lookup for tracks with identical quantized direction & nearby normal offset.
        'exact_search: for dn_b in [nb.saturating_sub(1), nb, nb.saturating_add(1)] {
            if let Some(cands) = track_exact_n.get(&(dkey.0, dkey.1, dn_b)) {
                for &ti in cands {
                    step2_ops += 1;
                    let tr = &tracks[ti];
                    let dot = tr.u[0] * u[0] + tr.u[1] * u[1];
                    if dot.abs() >= track_cos_tol {
                        let signed_n = if dot >= 0.0 { n_off } else { -n_off };
                        if (tr.n_off - signed_n).abs() <= track_n_tol {
                            found_idx = Some(ti);
                            break 'exact_search;
                        }
                    }
                }
            }
        }
        // Near-angle fallback: only check tracks whose quantized direction differs from `dkey`.
        if found_idx.is_none() {
            'near_search: for nb_bucket in angle_bucket_neighbors(bucket) {
                if let Some(dirs) = bucket_dirs.get(&nb_bucket) {
                    for &other_dkey in dirs {
                        if other_dkey == dkey {
                            continue;
                        }
                        if let Some(cands) = dir_tracks.get(&other_dkey) {
                            for &ti in cands {
                                step2_ops += 1;
                                if step2_ops > budget.max_step2_ops {
                                    step2_budget_hit = true;
                                    break 'near_search;
                                }
                                let tr = &tracks[ti];
                                let dot = tr.u[0] * u[0] + tr.u[1] * u[1];
                                if dot.abs() >= track_cos_tol {
                                    let signed_n = if dot >= 0.0 { n_off } else { -n_off };
                                    if (tr.n_off - signed_n).abs() <= track_n_tol {
                                        found_idx = Some(ti);
                                        break 'near_search;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Some(ti) = found_idx {
            let tr = &mut tracks[ti];
            let t0p = s.a[0] * tr.u[0] + s.a[1] * tr.u[1];
            let t1p = s.b[0] * tr.u[0] + s.b[1] * tr.u[1];
            let span = if t0p <= t1p {
                (t0p, t1p, s.a, s.b)
            } else {
                (t1p, t0p, s.b, s.a)
            };
            tr.spans.push(span);
        } else {
            let new_ti = tracks.len();
            tracks.push(WallTrack {
                u,
                n,
                n_off,
                spans: vec![(t_lo, t_hi, p_lo, p_hi)],
            });
            track_exact_n.entry((dkey.0, dkey.1, nb)).or_default().push(new_ti);
            let dir_list = dir_tracks.entry(dkey).or_default();
            if dir_list.is_empty() {
                bucket_dirs.entry(bucket).or_default().push(dkey);
            }
            dir_list.push(new_ti);
        }
    }

    // Sort & merge touching/overlapping spans within each track
    let merge_tol = (w_min * 0.25).max(15.0 * mm_to_unit);
    for tr in &mut tracks {
        tr.spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut merged: Vec<(f64, f64, [f64; 2], [f64; 2])> = Vec::with_capacity(tr.spans.len());
        for sp in tr.spans.drain(..) {
            if let Some(last) = merged.last_mut() {
                if sp.0 <= last.1 + merge_tol {
                    if sp.1 > last.1 {
                        last.1 = sp.1;
                        last.3 = sp.3;
                    }
                    continue;
                }
            }
            merged.push(sp);
        }
        tr.spans = merged;
    }

    // Spatial R*-tree of all merged track spans for O(log T) opposite-wall queries
    let track_span_tree = RTree::bulk_load(
        tracks
            .iter()
            .enumerate()
            .flat_map(|(ti, tr)| {
                tr.spans.iter().enumerate().map(move |(si, &(_, _, p0, p1))| {
                    GeomWithData::new(
                        Rectangle::from_corners(
                            [p0[0].min(p1[0]), p0[1].min(p1[1])],
                            [p0[0].max(p1[0]), p0[1].max(p1[1])],
                        ),
                        (ti, si),
                    )
                })
            })
            .collect::<Vec<_>>(),
    );

    // Collect candidate colinear gaps across tracks (both doorway gaps [g_min, g_max]
    // and structural column/drafting pockets (merge_tol, g_min) corroborated by columns or parallel matches).
    struct TrackGap {
        track_idx: usize,
        t0: f64,
        t1: f64,
        p0: [f64; 2],
        p1: [f64; 2],
        span: f64,
    }
    let mut all_gaps: Vec<TrackGap> = Vec::new();
    for (ti, tr) in tracks.iter().enumerate() {
        for win in tr.spans.windows(2) {
            let g = win[1].0 - win[0].1;
            if g > merge_tol && g <= g_max {
                all_gaps.push(TrackGap {
                    track_idx: ti,
                    t0: win[0].1,
                    t1: win[1].0,
                    p0: win[0].3,
                    p1: win[1].2,
                    span: g,
                });
            }
        }
    }
    let gap_tree = RTree::bulk_load(
        all_gaps
            .iter()
            .enumerate()
            .map(|(gi, gap)| {
                GeomWithData::new(
                    Rectangle::from_corners(
                        [gap.p0[0].min(gap.p1[0]), gap.p0[1].min(gap.p1[1])],
                        [gap.p0[0].max(gap.p1[0]), gap.p0[1].max(gap.p1[1])],
                    ),
                    gi,
                )
            })
            .collect::<Vec<_>>(),
    );

    let col_seg_tree = RTree::bulk_load(
        col_segs
            .iter()
            .enumerate()
            .map(|(i, &(a, b, _))| {
                GeomWithData::new(
                    Rectangle::from_corners(
                        [a[0].min(b[0]), a[1].min(b[1])],
                        [a[0].max(b[0]), a[1].max(b[1])],
                    ),
                    i,
                )
            })
            .collect::<Vec<_>>(),
    );
    let col_near = |p0: [f64; 2], p1: [f64; 2]| -> bool {
        let tol = w_min.max(100.0 * mm_to_unit);
        has_col_seg_near(&col_segs, &col_seg_tree, p0, p1, tol, tol + w_max)
    };

    let door_arc_tree = RTree::bulk_load(
        door_arcs
            .iter()
            .enumerate()
            .map(|(i, da)| {
                let x0 = da.center[0].min(da.start_pt[0]).min(da.end_pt[0]);
                let y0 = da.center[1].min(da.start_pt[1]).min(da.end_pt[1]);
                let x1 = da.center[0].max(da.start_pt[0]).max(da.end_pt[0]);
                let y1 = da.center[1].max(da.start_pt[1]).max(da.end_pt[1]);
                GeomWithData::new(Rectangle::from_corners([x0, y0], [x1, y1]), i)
            })
            .collect::<Vec<_>>(),
    );

    let has_door_arc_near = |p0: [f64; 2], p1: [f64; 2], g: f64| -> bool {
        let end_tol = w_max * 1.2;
        let pad = (g * 0.5 + end_tol).max(end_tol);
        let env = AABB::from_corners(
            [p0[0].min(p1[0]) - pad, p0[1].min(p1[1]) - pad],
            [p0[0].max(p1[0]) + pad, p0[1].max(p1[1]) + pad],
        );
        door_arc_tree.locate_in_envelope_intersecting(env).any(|nb| {
            let da = &door_arcs[nb.data];
            let r_ok = da.radius >= g * 0.42 && da.radius <= g * 1.45;
            if !r_ok {
                return false;
            }
            // A real door swing arc's hinge (`center`) sits at a jamb endpoint (`p0` or `p1`),
            // and at least one arc endpoint lies on the doorway gap segment `(p0, p1)`.
            let dc_end = (da.center[0] - p0[0])
                .hypot(da.center[1] - p0[1])
                .min((da.center[0] - p1[0]).hypot(da.center[1] - p1[1]));
            let d_arc_end = dist_pt_seg(da.start_pt, p0, p1).min(dist_pt_seg(da.end_pt, p0, p1));
            dc_end <= end_tol && d_arc_end <= end_tol
        })
    };

    let open_hint_near = |p0: [f64; 2], p1: [f64; 2], g: f64| -> bool {
        has_opening_hint_near(&opening_hints, &opening_hint_tree, p0, p1, g, w_max)
    };

    let has_jamb_at = |pt: [f64; 2]| -> bool {
        let tol = jamb_snap * 1.5;
        let env = AABB::from_corners([pt[0] - tol, pt[1] - tol], [pt[0] + tol, pt[1] + tol]);
        jamb_tree.locate_in_envelope_intersecting(env).any(|nb| {
            let s = &cand_segs[nb.data];
            dist_pt_seg(pt, s.a, s.b) <= tol
        })
    };

    let gap_wall_margin = (snap_tol * 2.0).max(w_min * 0.25);
    let gap_blocked: Vec<bool> = all_gaps
        .iter()
        .map(|gap| {
            gap_crosses_confirmed_wall(
                gap.p0,
                gap.p1,
                &cand_segs,
                &confirmed_wall,
                &seg_dirs,
                &seg_tree,
                gap_wall_margin,
            )
        })
        .collect();

    let mut bridge_strips: Vec<WallStrip> = Vec::new();

    'gap_loop: for (gi, gap) in all_gaps.iter().enumerate() {
        if gi.is_multiple_of(256) {
            crate::cache_version::check_cancelled()?;
        }
        if step2_ops > budget.max_step2_ops {
            step2_budget_hit = true;
            break;
        }
        if gap_blocked[gi] {
            continue;
        }
        let tr = &tracks[gap.track_idx];
        let gap_pad = w_max * 2.5;
        let gap_env = AABB::from_corners(
            [
                gap.p0[0].min(gap.p1[0]) - gap_pad,
                gap.p0[1].min(gap.p1[1]) - gap_pad,
            ],
            [
                gap.p0[0].max(gap.p1[0]) + gap_pad,
                gap.p0[1].max(gap.p1[1]) + gap_pad,
            ],
        );
        // Check parallel track gap via spatial R*-tree (the opposite wall face of the same double-line wall!)
        let mut parallel_match: Option<(usize, &TrackGap)> = None;
        for nb in gap_tree.locate_in_envelope_intersecting(gap_env) {
            step2_ops += 1;
            if step2_ops > budget.max_step2_ops {
                step2_budget_hit = true;
                break 'gap_loop;
            }
            let oj = nb.data;
            if oj == gi || gap_blocked[oj] {
                continue;
            }
            let og = &all_gaps[oj];
            if og.track_idx == gap.track_idx {
                continue;
            }
            let otr = &tracks[og.track_idx];
            let dot = tr.u[0] * otr.u[0] + tr.u[1] * otr.u[1];
            if dot.abs() < track_cos_tol {
                continue;
            }
            let signed_n = if dot >= 0.0 { otr.n_off } else { -otr.n_off };
            let dn = (tr.n_off - signed_n).abs();
            if dn < w_min || dn > w_max {
                continue;
            }
            let (ot0, ot1) = if dot >= 0.0 {
                (og.t0, og.t1)
            } else {
                (-og.t1, -og.t0)
            };
            if (ot0 - gap.t0).abs() <= w_max * 1.3 && (ot1 - gap.t1).abs() <= w_max * 1.3 {
                parallel_match = Some((oj, og));
                break;
            }
        }

        let corroborated = if gap.span >= g_min {
            parallel_match.is_some()
                || has_door_arc_near(gap.p0, gap.p1, gap.span)
                || open_hint_near(gap.p0, gap.p1, gap.span)
                || (has_jamb_at(gap.p0) && has_jamb_at(gap.p1))
        } else {
            // Sub-doorway colinear pocket (e.g. structural column interrupting a straight wall)
            (parallel_match.is_some()
                && (gap.span <= drafting_gap_max * 1.7 || col_near(gap.p0, gap.p1)))
                || (gap.span <= col_pocket_max * 0.4 && col_near(gap.p0, gap.p1))
                || (has_jamb_at(gap.p0) && has_jamb_at(gap.p1) && gap.span <= col_pocket_max * 0.5)
        };

        if corroborated {
            virtual_bridges.push((gap.p0, gap.p1));
            if let Some((_, og)) = parallel_match {
                let otr = &tracks[og.track_idx];
                let dot = tr.u[0] * otr.u[0] + tr.u[1] * otr.u[1];
                let signed_n = if dot >= 0.0 { otr.n_off } else { -otr.n_off };
                bridge_strips.push(WallStrip {
                    source_pair: None,
                    u: tr.u,
                    n: tr.n,
                    t_min: gap.t0,
                    t_max: gap.t1,
                    n_min: tr.n_off.min(signed_n),
                    n_max: tr.n_off.max(signed_n),
                });
            } else {
                // Continuous opposite wall face across doorway gap (via spatial R*-tree)
                let opp_pad = w_max * 1.5;
                let opp_env = AABB::from_corners(
                    [
                        gap.p0[0].min(gap.p1[0]) - opp_pad,
                        gap.p0[1].min(gap.p1[1]) - opp_pad,
                    ],
                    [
                        gap.p0[0].max(gap.p1[0]) + opp_pad,
                        gap.p0[1].max(gap.p1[1]) + opp_pad,
                    ],
                );
                for nb in track_span_tree.locate_in_envelope_intersecting(opp_env) {
                    step2_ops += 1;
                    if step2_ops > budget.max_step2_ops {
                        step2_budget_hit = true;
                        break 'gap_loop;
                    }
                    let (oi, si) = nb.data;
                    if oi == gap.track_idx {
                        continue;
                    }
                    let otr = &tracks[oi];
                    let dot = tr.u[0] * otr.u[0] + tr.u[1] * otr.u[1];
                    if dot.abs() < track_cos_tol {
                        continue;
                    }
                    let signed_n = if dot >= 0.0 { otr.n_off } else { -otr.n_off };
                    let dn = (tr.n_off - signed_n).abs();
                    if dn < w_min || dn > w_max {
                        continue;
                    }
                    let (st0, st1, _, _) = otr.spans[si];
                    let (ot0, ot1) = if dot >= 0.0 { (st0, st1) } else { (-st1, -st0) };
                    let ov = ot1.min(gap.t1) - ot0.max(gap.t0);
                    if ov >= gap.span * 0.5 {
                        bridge_strips.push(WallStrip {
                    source_pair: None,
                            u: tr.u,
                            n: tr.n,
                            t_min: gap.t0,
                            t_max: gap.t1,
                            n_min: tr.n_off.min(signed_n),
                            n_max: tr.n_off.max(signed_n),
                        });
                        break;
                    }
                }
            }
        }
    }

    // T-junction corner doorway & structural column-pocket bridging: free wall track end facing
    // a perpendicular wall across either (a) a small drafting/column pocket (touch_tol..=w_max)
    // or (b) a doorway gap [g_min..=g_max] corroborated by a door arc or opening hint.
    // Reuse `seg_tree` (already built at O(N log N)) instead of O(T * |confirmed_indices|) linear scans!
    let mut t_junction_bridges: Vec<(usize, f64, f64)> = Vec::new();
    let touch_tol = (snap_tol * 0.9).max(1e-4);
    'tj_loop: for (ti, tr) in tracks.iter().enumerate() {
        if ti.is_multiple_of(128) {
            crate::cache_version::check_cancelled()?;
        }
        if step2_ops > budget.max_step2_ops {
            step2_budget_hit = true;
            break;
        }
        for (span_idx, &(t_lo, t_hi, p_lo, p_hi)) in tr.spans.iter().enumerate() {
            for (end_pt, dir_sign, max_t_ray) in [
                (
                    p_lo,
                    -1.0_f64,
                    if span_idx > 0 {
                        g_max.min((t_lo - tr.spans[span_idx - 1].1).max(0.0))
                    } else {
                        g_max
                    },
                ),
                (
                    p_hi,
                    1.0_f64,
                    if span_idx + 1 < tr.spans.len() {
                        g_max.min((tr.spans[span_idx + 1].0 - t_hi).max(0.0))
                    } else {
                        g_max
                    },
                ),
            ] {
                if max_t_ray < touch_tol {
                    continue;
                }
                step2_ops += 1;
                if step2_ops > budget.max_step2_ops {
                    step2_budget_hit = true;
                    break 'tj_loop;
                }
                let ray_dir = [tr.u[0] * dir_sign, tr.u[1] * dir_sign];
                // Skip if end_pt already connects within planar noding `touch_tol` to a perpendicular wall
                let conn_env = AABB::from_corners(
                    [end_pt[0] - touch_tol, end_pt[1] - touch_tol],
                    [end_pt[0] + touch_tol, end_pt[1] + touch_tol],
                );
                let already_connected = seg_tree
                    .locate_in_envelope_intersecting(conn_env)
                    .any(|nb| {
                        let ci = nb.data;
                        if !confirmed_wall[ci] {
                            return false;
                        }
                        let cs = &cand_segs[ci];
                        let Some((cu, _, c_len)) = seg_dirs[ci] else {
                            return false;
                        };
                        if (cu[0] * tr.u[0] + cu[1] * tr.u[1]).abs() >= 0.3
                            || dist_pt_seg(end_pt, cs.a, cs.b) > touch_tol
                        {
                            return false;
                        }
                        // Ignore a short jamb end-cap spanning only this wall's thickness
                        // (e.g. an 80mm partition cap paired with a nearby outer wall across a column pocket).
                        if c_len <= w_max * 1.15 {
                            let pt_on_par_wall = |pt: [f64; 2]| -> bool {
                                let e = AABB::from_corners(
                                    [pt[0] - jamb_snap, pt[1] - jamb_snap],
                                    [pt[0] + jamb_snap, pt[1] + jamb_snap],
                                );
                                seg_tree.locate_in_envelope_intersecting(e).any(|n2| {
                                    let k = n2.data;
                                    if k == ci || !confirmed_wall[k] {
                                        return false;
                                    }
                                    let Some((ku, _, _)) = seg_dirs[k] else {
                                        return false;
                                    };
                                    (ku[0] * cu[0] + ku[1] * cu[1]).abs() < 0.3
                                        && dist_pt_seg(pt, cand_segs[k].a, cand_segs[k].b)
                                            <= jamb_snap
                                })
                            };
                            if pt_on_par_wall(cs.a) && pt_on_par_wall(cs.b) {
                                return false;
                            }
                        }
                        true
                    });
                if already_connected {
                    continue;
                }
                let _ = (t_lo, t_hi);
                // Cast ray along ray_dir in [touch_tol, max_t_ray] to find nearest perpendicular confirmed wall.
                let r0 = end_pt;
                let r1 = [
                    end_pt[0] + ray_dir[0] * max_t_ray,
                    end_pt[1] + ray_dir[1] * max_t_ray,
                ];
                let ray_pad = (max_t_ray * 0.05).max(jamb_snap * 2.0);
                let ray_env = AABB::from_corners(
                    [r0[0].min(r1[0]) - ray_pad, r0[1].min(r1[1]) - ray_pad],
                    [r0[0].max(r1[0]) + ray_pad, r0[1].max(r1[1]) + ray_pad],
                );
                let mut best_hit: Option<(f64, [f64; 2])> = None;
                for nb in seg_tree.locate_in_envelope_intersecting(ray_env) {
                    step2_ops += 1;
                    if step2_ops > budget.max_step2_ops {
                        step2_budget_hit = true;
                        break 'tj_loop;
                    }
                    let ci = nb.data;
                    if !confirmed_wall[ci] {
                        continue;
                    }
                    let Some((cu, _, _)) = seg_dirs[ci] else {
                        continue;
                    };
                    if (cu[0] * tr.u[0] + cu[1] * tr.u[1]).abs() > 0.3 {
                        continue;
                    }
                    let cs = &cand_segs[ci];
                    let s = [cs.b[0] - cs.a[0], cs.b[1] - cs.a[1]];
                    let denom = ray_dir[0] * s[1] - ray_dir[1] * s[0];
                    if denom.abs() < 1e-8 {
                        continue;
                    }
                    let qp = [cs.a[0] - end_pt[0], cs.a[1] - end_pt[1]];
                    let t_ray = (qp[0] * s[1] - qp[1] * s[0]) / denom;
                    let u_seg = (qp[0] * ray_dir[1] - qp[1] * ray_dir[0]) / denom;
                    if t_ray >= touch_tol
                        && t_ray <= max_t_ray
                        && u_seg >= -0.05
                        && u_seg <= 1.05
                    {
                        let hit = [end_pt[0] + ray_dir[0] * t_ray, end_pt[1] + ray_dir[1] * t_ray];
                        if best_hit.map(|bh| t_ray < bh.0).unwrap_or(true) {
                            best_hit = Some((t_ray, hit));
                        }
                    }
                }
                if let Some((dist, hit_pt)) = best_hit {
                    let bridge_ok = if dist >= g_min {
                        has_door_arc_near(end_pt, hit_pt, dist)
                            || open_hint_near(end_pt, hit_pt, dist)
                    } else {
                        // Structural column pocket or small wall-to-wall drafting clearance
                        dist <= drafting_gap_max
                            || (dist <= col_pocket_max
                                && (col_near(end_pt, hit_pt) || has_jamb_at(end_pt)))
                    };
                    if bridge_ok {
                        virtual_bridges.push((end_pt, hit_pt));
                        let te0 = end_pt[0] * tr.u[0] + end_pt[1] * tr.u[1];
                        let te1 = hit_pt[0] * tr.u[0] + hit_pt[1] * tr.u[1];
                        t_junction_bridges.push((ti, te0.min(te1), te0.max(te1)));
                    }
                }
            }
        }
    }

    // Push T-junction corner doorway bridge strips into `bridge_strips` so wide (>=2.0m)
    // corner thresholds between parallel wall tracks aren't emitted as fake rooms.
    let tj_tree = RTree::bulk_load(
        t_junction_bridges
            .iter()
            .enumerate()
            .map(|(idx, &(ti, bt_lo, bt_hi))| {
                let tr = &tracks[ti];
                let pa = [
                    bt_lo * tr.u[0] + tr.n_off * tr.n[0],
                    bt_lo * tr.u[1] + tr.n_off * tr.n[1],
                ];
                let pb = [
                    bt_hi * tr.u[0] + tr.n_off * tr.n[0],
                    bt_hi * tr.u[1] + tr.n_off * tr.n[1],
                ];
                GeomWithData::new(
                    Rectangle::from_corners(
                        [pa[0].min(pb[0]), pa[1].min(pb[1])],
                        [pa[0].max(pb[0]), pa[1].max(pb[1])],
                    ),
                    idx,
                )
            })
            .collect::<Vec<_>>(),
    );
    'tj_strip_loop: for &(ti, bt_lo, bt_hi) in &t_junction_bridges {
        let tr = &tracks[ti];
        let b_span = (bt_hi - bt_lo).max(1e-6);
        let pa = [
            bt_lo * tr.u[0] + tr.n_off * tr.n[0],
            bt_lo * tr.u[1] + tr.n_off * tr.n[1],
        ];
        let pb = [
            bt_hi * tr.u[0] + tr.n_off * tr.n[0],
            bt_hi * tr.u[1] + tr.n_off * tr.n[1],
        ];
        let pad = w_max * 1.5;
        let env = AABB::from_corners(
            [pa[0].min(pb[0]) - pad, pa[1].min(pb[1]) - pad],
            [pa[0].max(pb[0]) + pad, pa[1].max(pb[1]) + pad],
        );
        let mut candidate_tracks: HashSet<usize> = HashSet::new();
        for nb in track_span_tree.locate_in_envelope_intersecting(env) {
            let (oi, _) = nb.data;
            if oi != ti {
                candidate_tracks.insert(oi);
            }
        }
        for nb in tj_tree.locate_in_envelope_intersecting(env) {
            let (oi, _, _) = t_junction_bridges[nb.data];
            if oi != ti {
                candidate_tracks.insert(oi);
            }
        }
        let mut sorted_cands: Vec<usize> = candidate_tracks.into_iter().collect();
        sorted_cands.sort_unstable();
        for oi in sorted_cands {
            step2_ops += 1;
            if step2_ops > budget.max_step2_ops {
                step2_budget_hit = true;
                break 'tj_strip_loop;
            }
            let otr = &tracks[oi];
            let dot = tr.u[0] * otr.u[0] + tr.u[1] * otr.u[1];
            if dot.abs() < track_cos_tol {
                continue;
            }
            let signed_n = if dot >= 0.0 { otr.n_off } else { -otr.n_off };
            let dn = (tr.n_off - signed_n).abs();
            if dn < w_min || dn > w_max {
                continue;
            }
            let overlaps_other_bridge = tj_tree
                .locate_in_envelope_intersecting(env)
                .any(|nb| {
                    let (oti, ob_lo, ob_hi) = t_junction_bridges[nb.data];
                    if oti != oi {
                        return false;
                    }
                    let (ot0, ot1) = if dot >= 0.0 {
                        (ob_lo, ob_hi)
                    } else {
                        (-ob_hi, -ob_lo)
                    };
                    (ot1.min(bt_hi) - ot0.max(bt_lo)) >= b_span * 0.5
                });
            let overlaps_other_span = otr.spans.iter().any(|&(st0, st1, _, _)| {
                let (ot0, ot1) = if dot >= 0.0 { (st0, st1) } else { (-st1, -st0) };
                (ot1.min(bt_hi) - ot0.max(bt_lo)) >= b_span * 0.5
            });
            if overlaps_other_bridge || overlaps_other_span {
                bridge_strips.push(WallStrip {
                    source_pair: None,
                    u: tr.u,
                    n: tr.n,
                    t_min: bt_lo,
                    t_max: bt_hi,
                    n_min: tr.n_off.min(signed_n),
                    n_max: tr.n_off.max(signed_n),
                });
            }
        }
    }
    if step2_budget_hit {
        degradation.push(format!(
            "virtual_rooms_step2_budget_exceeded(ops={step2_ops},limit={})",
            budget.max_step2_ops
        ));
    }

    for bs in bridge_strips {
        push_wall_strip(
            bs,
            &mut wall_strips,
            &mut seen_strip_keys,
            &mut wall_strip_cap_hit,
        );
    }
    if wall_strip_cap_hit {
        degradation.push(format!(
            "virtual_rooms_wall_strip_cap_reached(cap={})",
            budget.max_wall_strips
        ));
    }
    } // end if !single_line_mode

    let text_tree = build_room_text_tree(&room_texts);

    // A missing edge can open a whole column ring. No room can be certified
    // against an incomplete obstacle graph, even if the remaining edges node cleanly.
    let incomplete_obstacles = |mut meta: cad_kernel::DegradationMeta, reason: String| {
        crate::cad_trace!("rooms.incomplete_obstacles", "reason" => &reason);
        meta.push(reason);
        VirtualRoomsReport {
            unit_to_mm,
            unit_inferred,
            scale_source: String::new(),
            area_m2_unavailable_reason: Some("incomplete_obstacle_graph"),
            wall_pairs_detected,
            virtual_bridges_inserted: virtual_bridges.len(),
            virtual_rooms: Vec::new(),
            virtual_rooms_total_area_m2: None,
            door_openings: collect_door_openings(&door_arcs, &virtual_bridges, &door_ctx),
            segments_filtered,
            door_openings_truncated: false,
            degradation: meta,
        }
    };
    if col_segs.len() >= 3 {
        crate::cache_version::check_cancelled()?;
        obstacles::exclude_closed(&mut col_segs, snap_tol.max(min_seg_len), &island_polys)?;
        if col_segs.len() > budget.max_aux_segments {
            return Ok(incomplete_obstacles(degradation, format!(
                "virtual_rooms_column_segment_cap_applied(total={},limit={})",
                col_segs.len(), budget.max_aux_segments
            )));
        }
        let col_graph: Vec<RoomSegment<'_>> =
            col_segs.iter().map(|&(a, b, row)| (a, b, false, row, None)).collect();
        let (col_faces, col_abort) = extract_planar_minimal_faces(&col_graph, snap_tol, min_seg_len)?;
        if let Some(reason) = col_abort {
            return Ok(incomplete_obstacles(degradation, format!("virtual_rooms_column_faces_aborted({reason})")));
        }
        for (pts, _, sources) in col_faces {
            let area = poly_signed_area(&pts).abs();
            if area >= min_island_area_cad && area <= max_island_area_cad {
                island_polys.push((pts, sources));
            }
        }
    }
    let unconf_line_segs: Vec<ObstacleSegment> = cand_segs
        .iter()
        .enumerate()
        .filter(|&(i, s)| s.from_line && s.is_wall_layer && !confirmed_wall[i] && !is_jamb_cap[i])
        .map(|(_, s)| (s.a, s.b, s.scene_row))
        .collect();
    if unconf_line_segs.len() >= 3 {
        crate::cache_version::check_cancelled()?;
        if unconf_line_segs.len() > budget.max_aux_segments {
            return Ok(incomplete_obstacles(degradation, format!(
                "virtual_rooms_island_segment_cap_applied(total={},limit={})",
                unconf_line_segs.len(), budget.max_aux_segments
            )));
        }
        let unconf_line_graph: Vec<RoomSegment<'_>> = unconf_line_segs
            .into_iter()
            .map(|(a, b, row)| (a, b, false, row, None))
            .collect();
        let (unconf_faces, unconf_abort) =
            extract_planar_minimal_faces(&unconf_line_graph, snap_tol, min_seg_len)?;
        if let Some(reason) = unconf_abort {
            return Ok(incomplete_obstacles(degradation, format!("virtual_rooms_island_faces_aborted({reason})")));
        }
        for (pts, _, sources) in unconf_faces {
            let area = poly_signed_area(&pts).abs();
            if area >= min_island_area_cad && area <= max_island_area_cad {
                let bb = poly_bbox(&pts);
                let bb_env = AABB::from_corners([bb[0], bb[1]], [bb[2], bb[3]]);
                let has_text_inside = text_tree
                    .locate_in_envelope_intersecting(bb_env)
                    .any(|nb| point_in_poly(room_texts[nb.data].xy, &pts));
                let has_opening_inside = opening_hint_tree
                    .locate_in_envelope_intersecting(bb_env)
                    .next()
                    .is_some();
                if !has_text_inside && !has_opening_inside {
                    island_polys.push((pts, sources));
                }
            }
        }
    }

    // ========================================================================
    // Step 3: Planar Noding, Minimal Face Extraction, Containment Hierarchy & Subtraction
    // ========================================================================
    crate::cache_version::check_cancelled()?;
    let mut graph_segs: Vec<RoomSegment<'_>> = Vec::new();
    for (i, s) in cand_segs.iter().enumerate() {
        if confirmed_wall[i] || is_jamb_cap[i] || s.curved_wall {
            graph_segs.push((s.a, s.b, false, s.scene_row, s.scene_row.is_none().then_some(s)));
        }
    }
    for &(a, b) in &virtual_bridges {
        graph_segs.push((a, b, true, None, None));
    }
    if graph_segs.len() > budget.max_graph_segments {
        let before = graph_segs.len();
        graph_segs.sort_by(|a, b| {
            // Preserve virtual bridges first, then longest wall segments deterministically.
            b.2.cmp(&a.2)
                .then_with(|| {
                    let la = (a.1[0] - a.0[0]).hypot(a.1[1] - a.0[1]);
                    let lb = (b.1[0] - b.0[0]).hypot(b.1[1] - b.0[1]);
                    lb.total_cmp(&la)
                })
                .then_with(|| a.0[0].total_cmp(&b.0[0]))
                .then_with(|| a.0[1].total_cmp(&b.0[1]))
        });
        graph_segs.truncate(budget.max_graph_segments);
        degradation.push(format!(
            "virtual_rooms_graph_segment_cap_applied(kept={},dropped={})",
            budget.max_graph_segments,
            before - budget.max_graph_segments
        ));
    }

    let (raw_faces, face_abort) = extract_planar_minimal_faces(&graph_segs, snap_tol, min_seg_len)?;
    crate::cad_trace!("rooms.faces", "space" => part.space, "graph" => graph_segs.len(),
        "faces" => raw_faces.len(), "min_area" => min_room_area_cad, "snap" => snap_tol);
    if let Some(reason) = face_abort {
        degradation.push(format!("virtual_rooms_face_extraction_aborted({reason})"));
    }

    struct CandFace {
        sources: RingSources,
        pts: Vec<[f64; 2]>,
        vcount: usize,
        gross_area: f64,
        ccw: bool,
        perim: f64,
        bb: [f64; 4],
        interior_pt: [f64; 2],
    }

    let mut cand_faces: Vec<CandFace> = Vec::with_capacity(raw_faces.len().min(budget.max_candidate_faces));
    for (ri, (pts, vcount, sources)) in raw_faces.into_iter().enumerate() {
        if ri.is_multiple_of(512) {
            crate::cache_version::check_cancelled()?;
        }
        // Kernel faces are CCW. Reversing would invalidate edge provenance.
        let signed_area = poly_signed_area(&pts);
        let gross_area = signed_area.abs();
        if gross_area < min_island_area_cad {
            continue;
        }
        let perim = polyline_perimeter(&pts, true);
        if perim <= 1e-6 {
            continue;
        }
        let bb = poly_bbox(&pts);
        let interior_pt = poly_interior_point(&pts);
        cand_faces.push(CandFace {
            sources,
            pts,
            vcount,
            gross_area,
            ccw: signed_area > 0.0,
            perim,
            bb,
            interior_pt,
        });
    }
    if cand_faces.len() > budget.max_candidate_faces {
        let total_cands = cand_faces.len();
        cand_faces.sort_by(|a, b| {
            b.gross_area
                .total_cmp(&a.gross_area)
                .then_with(|| a.bb[0].total_cmp(&b.bb[0]))
                .then_with(|| a.bb[1].total_cmp(&b.bb[1]))
        });
        cand_faces.truncate(budget.max_candidate_faces);
        degradation.push(format!(
            "virtual_rooms_candidate_face_cap_applied(kept={},total={total_cands})",
            budget.max_candidate_faces
        ));
    }

    // Build strict geometric containment hierarchy across ALL positive-area candidate faces
    // in O(F log F + E) via R*-Tree + sparse transitive reduction (replaces O(F^2) matrix + O(F^3) loop!).
    let nf = cand_faces.len();
    let face_tree_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = (0..nf)
        .map(|i| {
            let b = cand_faces[i].bb;
            GeomWithData::new(Rectangle::from_corners([b[0], b[1]], [b[2], b[3]]), i)
        })
        .collect();
    let face_tree = RTree::bulk_load(face_tree_items);
    let mut ancestors: Vec<Vec<usize>> = vec![Vec::new(); nf];
    let mut containment_checks = 0u64;
    let mut containment_budget_hit = false;
    'anc_loop: for c in 0..nf {
        if c.is_multiple_of(256) {
            crate::cache_version::check_cancelled()?;
        }
        let c_bb = cand_faces[c].bb;
        let c_pt = cand_faces[c].interior_pt;
        let area_thresh = cand_faces[c].gross_area + min_island_area_cad * 0.1;
        let env = AABB::from_corners(
            [c_pt[0] - snap_tol, c_pt[1] - snap_tol],
            [c_pt[0] + snap_tol, c_pt[1] + snap_tol],
        );
        for nb in face_tree.locate_in_envelope_intersecting(env) {
            containment_checks += 1;
            if containment_checks > budget.max_containment_checks {
                containment_budget_hit = true;
                break 'anc_loop;
            }
            if containment_checks.is_multiple_of(4096) {
                crate::cache_version::check_cancelled()?;
            }
            let f = nb.data;
            if f == c || cand_faces[f].gross_area <= area_thresh {
                continue;
            }
            let f_bb = cand_faces[f].bb;
            if c_bb[0] < f_bb[0] - snap_tol
                || c_bb[2] > f_bb[2] + snap_tol
                || c_bb[1] < f_bb[1] - snap_tol
                || c_bb[3] > f_bb[3] + snap_tol
            {
                continue;
            }
            if point_in_poly(c_pt, &cand_faces[f].pts) {
                ancestors[c].push(f);
            }
        }
    }
    let mut direct_children: Vec<Vec<usize>> = vec![Vec::new(); nf];
    'tr_loop: for c in 0..nf {
        if c.is_multiple_of(256) {
            crate::cache_version::check_cancelled()?;
        }
        if ancestors[c].is_empty() {
            continue;
        }
        // In a strict containment DAG, `f` is a direct parent of `c` iff no other ancestor `m` of `c`
        // has `f` among `ancestors[m]`. Since nesting depth <= ~10, `ancestors[c]` is tiny!
        for &f in &ancestors[c] {
            containment_checks += ancestors[c].len() as u64;
            if containment_checks > budget.max_containment_checks {
                containment_budget_hit = true;
                break 'tr_loop;
            }
            let has_mid = ancestors[c]
                .iter()
                .any(|&m| m != f && ancestors[m].contains(&f));
            if !has_mid {
                direct_children[f].push(c);
            }
        }
    }
    if containment_budget_hit {
        degradation.push(format!(
            "virtual_rooms_containment_budget_exceeded(checks={containment_checks},limit={})",
            budget.max_containment_checks
        ));
    }
    for kids in &mut direct_children {
        kids.sort_unstable();
    }

    let strip_polys: Vec<([f64; 4], Vec<[f64; 2]>)> = wall_strips
        .iter()
        .map(|ws| {
            let p = ws.geometry().to_ccw_poly();
            (poly_bbox(&p), p)
        })
        .collect();
    let strip_tree = RTree::bulk_load(
        strip_polys
            .iter()
            .enumerate()
            .map(|(i, (sbb, _))| {
                GeomWithData::new(Rectangle::from_corners([sbb[0], sbb[1]], [sbb[2], sbb[3]]), i)
            })
            .collect::<Vec<_>>(),
    );
    // Merge exact duplicate rings (preserving combined provenance), then apply
    // continuous-tolerance boundary confirmation (#1136) for near-duplicates.
    let island_polys = obstacles::unique(island_polys);
    let precomp_islands = dedup_island_entries(
        island_polys.iter().filter_map(|(ipoly, sources)| {
            Some((ipoly.first()?, ipoly.as_slice(), Some(sources)))
        }),
        min_island_area_cad,
        snap_tol,
    );
    let island_tree = RTree::bulk_load(
        precomp_islands
            .iter()
            .enumerate()
            .map(|(i, isl)| {
                GeomWithData::new(
                    Rectangle::from_corners([isl.bb[0], isl.bb[1]], [isl.bb[2], isl.bb[3]]),
                    i,
                )
            })
            .collect::<Vec<_>>(),
    );

    struct KeptRoom<'a> {
        face_index: usize,
        strip_indices: Vec<usize>,
        island_sources: Vec<&'a RingSources>,
        pts: &'a [[f64; 2]],
        vcount: usize,
        net_area: f64,
        bb: [f64; 4],
        centroid: [f64; 2],
        net: BooleanPolygonsResult,
        wall_clips: Vec<&'a [[f64; 2]]>,
        direct_child_polys: Vec<&'a [[f64; 2]]>,
        // Unmodified source rings of the islands that obstruct this room, wholly inside it
        // or protruding into it from a wall; the canonical difference confines each to the room.
        enclosed_islands: Vec<&'a [[f64; 2]]>,
        subtracted_count: usize,
    }

    let mut kept_rooms: Vec<KeptRoom> = Vec::new();
    let mut remaining = budget.max_overlay_work;
    let mut faces_skipped_clip_cap = 0usize;
    let mut max_clips_seen = 0usize;
    let mut named_faces_below_min_part = 0usize;
    'faces: for f in 0..nf {
        crate::cache_version::check_cancelled()?;
        let cf = &cand_faces[f];
        if cf.gross_area < min_room_area_cad {
            continue;
        }
        let bb = cf.bb;
        let child_polys: Vec<&[[f64; 2]]> = direct_children[f]
            .iter()
            .map(|&ci| cand_faces[ci].pts.as_slice())
            .collect();
        let f_env = AABB::from_corners(
            [bb[0] - snap_tol, bb[1] - snap_tol],
            [bb[2] + snap_tol, bb[3] + snap_tol],
        );
        let strip_indices: Vec<_> = strip_tree
            .locate_in_envelope_intersecting(f_env)
            .filter(|nb| wall_strips[nb.data].has_strict_interior_overlap(&cf.pts))
            .map(|nb| nb.data)
            .collect();
        let overlapping_strips: Vec<_> = strip_indices.iter()
            .map(|&index| strip_polys[index].1.as_slice())
            .collect();

        // A wall-flesh face is identified by exact area coverage from the canonical
        // wall-strip polygons. Mid-edge probes made this decision depend on vertex order,
        // a fixed sample count, and a hand-tuned offset.
        let wall_only_face = if overlapping_strips.is_empty() {
            false
        } else {
            let Some(left) = overlay_remaining(&overlapping_strips, remaining) else {
                degradation.push(format!(
                    "virtual_rooms_overlay_budget_exceeded(face={f},phase=wall_coverage,budget={})",
                    budget.max_overlay_work
                ));
                break;
            };
            remaining = left;
            let subject = [OverlayPolygon { exterior: cf.pts.to_vec(), holes: Vec::new() }];
            let strips: Vec<OverlayPolygon> = overlapping_strips
                .iter()
                .map(|ring| OverlayPolygon { exterior: ring.to_vec(), holes: Vec::new() })
                .collect();
            let covered = boolean_polygons_i_overlay(PolygonBoolOp::Intersection, &subject, &strips)
                .map(|result| result.area)
                .unwrap_or(0.0);
            let roundoff = 128.0 * f64::EPSILON * cf.gross_area.abs().max(covered.abs()).max(1.0);
            (cf.gross_area - covered).abs() <= roundoff
        };
        if wall_only_face {
            continue;
        }

        let pre_clip_count = child_polys.len() + overlapping_strips.len();
        if pre_clip_count > budget.max_clips_per_face {
            faces_skipped_clip_cap += 1;
            max_clips_seen = max_clips_seen.max(pre_clip_count);
            continue;
        }

        // Collect column/shaft islands whose interior genuinely overlaps this room's interior,
        // NOT already owned by a direct child face. A column embedded in or straddling the wall
        // (the usual structural drawing) crosses the wall's inner face, so neither its bbox nor
        // its interior point need lie in the room: such islands are admitted by the area of their
        // in-room part, and the canonical difference subtracts only that part, which keeps the
        // net area continuous as the column slides from flush-with-the-inner-face into the wall.
        // Exact duplicates were merged by `obstacles::unique`, near-duplicates by boundary check.
        let mut enclosed_islands: Vec<&[[f64; 2]]> = Vec::new();
        let mut island_sources = Vec::new();
        let mut island_cands: Vec<usize> = island_tree
            .locate_in_envelope_intersecting(f_env)
            .map(|nb| nb.data)
            .collect();
        island_cands.sort_unstable();
        for ii in island_cands {
            let isl = &precomp_islands[ii];
            let ibb = isl.bb;
            if ibb[2] <= bb[0] || ibb[0] >= bb[2] || ibb[3] <= bb[1] || ibb[1] >= bb[3] {
                continue;
            }
            let ic = isl.ic;
            let ipoly: &[[f64; 2]] = isl.poly;
            // Fast path: every island vertex inside the room and no room corner reaching into
            // the island's bbox => the whole island is interior.
            let wholly_inside = ibb[0] >= bb[0]
                && ibb[2] <= bb[2]
                && ibb[1] >= bb[1]
                && ibb[3] <= bb[3]
                && point_in_poly(ic, &cf.pts)
                && ipoly.iter().all(|&p| point_in_poly(p, &cf.pts))
                && !cf.pts.iter().any(|q| {
                    q[0] > ibb[0] && q[0] < ibb[2] && q[1] > ibb[1] && q[1] < ibb[3]
                });
            let in_room_area = if wholly_inside {
                if covered_by_child(&child_polys, ipoly, ic, ibb) {
                    continue;
                }
                isl.area
            } else {
                // Prove separation before charging the overlay budget (#1065).
                let Some(&vertex) = ipoly.first() else { continue };
                if island_outside_net_room(&cf.pts, &child_polys, vertex, ibb)
                    || separated_by_room_edge(&cf.pts, cf.ccw, isl) {
                    continue;
                }
                // Embedded / straddling / corner island: measure its in-room part while keeping
                // the unmodified source ring for canonical difference and evidence replay.
                let Some(left) = overlay_remaining(&[ipoly, cf.pts.as_slice()], remaining) else {
                    degradation.push(format!(
                        "virtual_rooms_overlay_budget_exceeded(processed={f},total={nf},budget={})",
                        budget.max_overlay_work
                    ));
                    break 'faces;
                };
                remaining = left;
                let Some(in_room) =
                    island_obstructs_room(ipoly, &cf.pts, [bb[0], bb[1]], snap_tol, &child_polys)
                else {
                    continue;
                };
                in_room
            };
            if island_coincides_with_room(cf.gross_area, in_room_area, cf.perim, snap_tol) {
                crate::cad_trace!("rooms.island_is_room_outline", "face" => f, "island" => ii,
                    "gross" => cf.gross_area, "in_room" => in_room_area);
                continue;
            }
            let Some(sources) = isl.sources else { continue };
            enclosed_islands.push(ipoly);
            island_sources.push(sources);
        }

        let total_clip_count = pre_clip_count + enclosed_islands.len();
        if total_clip_count > budget.max_clips_per_face {
            faces_skipped_clip_cap += 1;
            max_clips_seen = max_clips_seen.max(total_clip_count);
            continue;
        }

        let mut base_clips: Vec<&[[f64; 2]]> =
            Vec::with_capacity(child_polys.len() + overlapping_strips.len());
        base_clips.extend_from_slice(&child_polys);
        base_clips.extend_from_slice(&overlapping_strips);

        let need_base_pass = !base_clips.is_empty()
            && !enclosed_islands.is_empty() && child_polys.is_empty();
        let base_len = base_clips.len();
        let mut all_clips = base_clips;
        all_clips.extend_from_slice(&enclosed_islands);
        // Reserve both passes atomically. Never publish an intermediate wall-only result.
        let after_base = if need_base_pass {
            overlay_remaining(&all_clips[..base_len], remaining)
        } else {
            Some(remaining)
        };
        if !all_clips.is_empty() {
            let Some(left) = after_base.and_then(|r| overlay_remaining(&all_clips, r)) else {
                crate::cad_trace!("rooms.overlay_exhausted", "face" => f,
                    "clips" => total_clip_count, "remaining" => remaining);
                degradation.push(format!(
                    "virtual_rooms_overlay_budget_exceeded(processed={f},total={nf},budget={})",
                    budget.max_overlay_work
                ));
                break;
            };
            remaining = left;
        }
        let origin = [bb[0], bb[1]];
        let net = polygon_difference_components(&cf.pts, &all_clips, origin);
        crate::cad_trace!("rooms.overlay", "face" => f, "clips" => total_clip_count,
            "gross" => cf.gross_area, "net" => net.area, "perimeter" => cf.perim,
            "children" => child_polys.len(), "walls" => overlapping_strips.len(),
            "islands" => enclosed_islands.len(), "used" => budget.max_overlay_work - remaining);

        let net_area_cad = net.area;
        // Gate on the largest connected part, not on the sum: a face whose remainder is only
        // sub-minimum fragments (junction wall flesh of the outer-skin face) is not a room.
        // Faces that are kept publish their full canonical difference, so replay is unchanged.
        if net_area_cad < min_room_area_cad {
            continue;
        }
        if largest_part_area(&net) < min_room_area_cad {
            let named = parts_carry_room_name(&net, &room_texts, &text_tree);
            crate::cad_trace!("rooms.fragments_below_min_area", "face" => f,
                "parts" => net.polygons.len(), "net" => net_area_cad, "min_area" => min_room_area_cad,
                "named" => named);
            named_faces_below_min_part += usize::from(named);
            continue;
        }

        let sample_pt = if total_clip_count == 0 {
            cf.interior_pt
        } else {
            net_sample(&net, origin).unwrap_or(cf.interior_pt)
        };
        let centroid = sample_pt;
        let subtracted_count = child_polys.len() + enclosed_islands.len();
        kept_rooms.push(KeptRoom {
            face_index: f,
            strip_indices,
            island_sources,
            pts: &cf.pts,
            vcount: cf.vcount,
            net_area: net_area_cad,
            bb,
            centroid,
            net,
            wall_clips: overlapping_strips,
            direct_child_polys: child_polys,
            enclosed_islands,
            subtracted_count,
        });
    }
    if named_faces_below_min_part > 0 {
        degradation.push(format!(
            "virtual_rooms_named_faces_below_min_part_area(count={named_faces_below_min_part},min_room_area_m2={})",
            rules.min_room_area_m2
        ));
    }
    if faces_skipped_clip_cap > 0 {
        degradation.push(format!(
            "virtual_rooms_face_clip_cap_skipped(skipped={faces_skipped_clip_cap},max_clips={max_clips_seen},cap={})",
            budget.max_clips_per_face
        ));
    }

    // Sort rooms deterministically by net area descending, then centroid (y desc, x asc)
    kept_rooms.sort_by(|a, b| {
        b.net_area.total_cmp(&a.net_area).then_with(|| {
            b.centroid[1]
                .total_cmp(&a.centroid[1])
                .then_with(|| a.centroid[0].total_cmp(&b.centroid[0]))
        })
    });

    // Build final VirtualRooms with semantic binding
    let mut virtual_rooms: Vec<VirtualRoom> = Vec::with_capacity(kept_rooms.len());
    let mut ambiguous_groups = 0usize;
    for kr in kept_rooms {
        let bb = kr.bb;
        let centroid = kr.centroid;
        let geometry = RoomAreaEvidence::canonical_geometry_from_polygons(&kr.net.polygons);
        let canonical_polygons = geometry
            .polygon_components()
            .ok_or_else(|| "room overlay did not produce polygon geometry".to_string())?;

        // The candidate face predates all wall and island clipping; gross follows the same
        // canonical contours as net area (checked by `validate_geometry_contract`).
        let gross_area_cad = canonical_gross_area(canonical_polygons);

        // Bind interior room texts via R*-tree (excluding texts inside subtracted islands or inner cores)
        let mut inside_texts: Vec<(&RoomText, i32, f64)> = Vec::new();
        let bb_env = AABB::from_corners([bb[0], bb[1]], [bb[2], bb[3]]);
        let mut text_indices: Vec<usize> = text_tree
            .locate_in_envelope_intersecting(bb_env)
            .map(|nb| nb.data)
            .collect();
        text_indices.sort_unstable();
        for ti in text_indices {
            let rt = &room_texts[ti];
            if !canonical_polygons.iter().any(|polygon| {
                point_in_poly(rt.xy, &polygon.exterior)
                    && !polygon.holes.iter().any(|hole| point_in_poly(rt.xy, hole))
            }) {
                continue;
            }
            let sc = rt.name_score;
            let dist = (rt.xy[0] - centroid[0]).hypot(rt.xy[1] - centroid[1]);
            inside_texts.push((rt, sc, dist));
        }
        inside_texts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.2.total_cmp(&b.2)));

        // Distance to a single centroid cannot resolve competing room names on either
        // single-component or multi-component faces (e.g. merged open-plan rooms).
        let name = inside_texts.first().filter(|t| t.1 > 0).and_then(|best| {
            if has_competing_annotation(&inside_texts) {
                ambiguous_groups += 1;
                crate::cad_trace!("rooms.ambiguous_name", "face" => kr.face_index,
                    "components" => kr.net.polygons.len(), "area" => kr.net_area);
                None
            } else {
                Some(best.0.name().to_owned())
            }
        });
        let mut labels: Vec<String> = Vec::new();
        let mut seen_lbl: HashSet<String> = HashSet::new();
        for (rt, _, _) in &inside_texts {
            if seen_lbl.insert(rt.text.clone()) {
                labels.push(rt.text.clone());
            }
        }

        let axis_location =
            axis_grid.and_then(|g| format_room_axis_location(g, centroid, bb, mm_to_unit));
        let area_m2 = (!unit_inferred).then(|| r3(kr.net_area * area_to_m2));

        let mut evidence = RoomAreaEvidence {
                subject: kr.pts.to_vec(),
                origin: [bb[0], bb[1]],
                children: kr.direct_child_polys.into_iter().map(<[_]>::to_vec).collect(),
                wall_strips: kr.wall_clips.into_iter().map(<[_]>::to_vec).collect(),
                islands: kr.enclosed_islands.into_iter().map(<[_]>::to_vec).collect(),
                ucs_deg,
                layout: scene_ref.active_layout.clone(),
                doc_id: scene_ref.doc_id().map(str::to_owned),
                unit_to_mm: (!unit_inferred).then_some(unit_to_mm),
                subject_sources: cand_faces[kr.face_index].sources.clone(),
                child_sources: direct_children[kr.face_index].iter()
                    .map(|&i| cand_faces[i].sources.clone()).collect(),
                wall_sources: kr.strip_indices.iter()
                    .map(|&i| RingSources::strip(&wall_strips[i])).collect(),
                island_sources: kr.island_sources.into_iter().cloned().collect(),
                instances: Vec::new(),
                canonical_geometry: geometry.clone(),
        };
        evidence.bind_instances(scene_ref, doc, &wall_curves)?;
        let (perimeter_cad, area_cad) = cad_kernel::canonical_geometry_metrics(&geometry);
        evidence.canonical_geometry = geometry.clone();
        let Some(primary) = kr.net.polygons.first() else { continue };
        let mut handle_set = BTreeSet::new();
        let mut layer_set_ev = BTreeSet::new();
        for (handle, layer) in evidence.subject_sources.edges.iter().filter_map(|e| e.decoded.as_ref()) {
            if !handle.is_empty() { handle_set.insert(handle.clone()); }
            if !layer.is_empty() { layer_set_ev.insert(layer.clone()); }
        }
        for &row in &evidence.subject_sources.scene_rows {
            if let Some(entity) = scene_ref.entities.get(row) {
                if !entity.handle_hex.is_empty() { handle_set.insert(entity.handle_hex.clone()); }
                if !entity.layer.is_empty() { layer_set_ev.insert(entity.layer.clone()); }
            }
        }

        virtual_rooms.push(VirtualRoom {
            space: None,
            id: virtual_rooms.len() + 1,
            name,
            labels,
            area_cad: r2(area_cad),
            gross_area_cad: r2(gross_area_cad),
            area_m2,
            perimeter_cad: r2(perimeter_cad),
            centroid: [r2(centroid[0]), r2(centroid[1])],
            bbox: [r2(bb[0]), r2(bb[1]), r2(bb[2]), r2(bb[3])],
            vertices: primary.exterior.clone(),
            holes: primary.holes.clone(),
            net_polygons: RoomAreaEvidence::overlay_polygons_from_canonical(&geometry),
            geometry: Some(geometry),
            area_evidence: Some(Box::new(evidence)),
            virtual_bridges_used: kr.vcount,
            subtracted_islands: kr.subtracted_count,
            axis_location,
            source_handles: handle_set.into_iter().collect(),
            source_layers: layer_set_ev.into_iter().collect(),
        });
    }

    if ambiguous_groups > 0 {
        degradation.push(format!("virtual_rooms_ambiguous_compound_names(count={ambiguous_groups})"));
    }
    let virtual_rooms = if tarch_spaces.is_empty() {
        virtual_rooms
    } else {
        reconcile_rooms_with_tarch_spaces(
            virtual_rooms,
            &tarch_spaces,
            &room_texts,
            &text_tree,
            &TarchReconcileCtx {
                scene: scene_ref,
                axis_grid,
                mm_to_unit,
                unit_inferred,
            },
        )
    };
    // Keep a room-level contract failure observable without discarding the rest of the
    // extraction.  The canonical geometry remains the only computation source.  A malformed
    // projection is reported as degradation for this room and never becomes a global render
    // failure or an empty-room result.
    for room in &virtual_rooms {
        if !room.validate_geometry_contract() {
            degradation.push(format!(
                "virtual_rooms_geometry_contract_invalid(room_id={})",
                room.id
            ));
        }
    }
    let (total_m2, area_m2_unavailable_reason) =
        compute_rooms_total_m2(&virtual_rooms, unit_inferred);

    let door_openings = collect_door_openings(&door_arcs, &virtual_bridges, &door_ctx);

    Ok(VirtualRoomsReport {
        unit_to_mm,
        unit_inferred,
        scale_source: String::new(),
        area_m2_unavailable_reason,
        wall_pairs_detected,
        virtual_bridges_inserted: virtual_bridges.len(),
        virtual_rooms,
        virtual_rooms_total_area_m2: total_m2,
        door_openings,
        segments_filtered,
        door_openings_truncated: false,
        degradation,
    })
}

pub fn extract_virtual_rooms_rs(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    axis_grid: Option<&AxisGrid>,
) -> Result<VirtualRoomsReport, String> {
    let (doc, _, _) = load_cached_doc(Path::new(path_str))?;
    let scene = crate::scene_ir::load_or_build_scene_with_rotate(path_str, layout_arg, auto_rotate).ok();
    let empty = std::collections::HashSet::new();
    extract_rooms_on_layers_with_context(
        &doc,
        path_str,
        layout_arg,
        auto_rotate,
        &RoomExtractContext {
            scene: scene.as_deref(),
            axis_grid,
            excluded_table_bboxes: &[],
            selected: &empty,
            predecoded_tarch: None,
            pack: None,
            units: MeasureUnits::default(),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_work_counts_touching_pairs_once_in_any_order() {
        let a = [[0., 0.], [2., 0.], [2., 2.], [0., 2.]];
        let b = [[2., 1.], [4., 1.], [4., 2.], [2., 2.]];
        let c = [[3., 1.], [5., 1.], [5., 2.], [3., 2.]];
        for clips in [[&a[..], &b[..], &c[..]], [&c[..], &a[..], &b[..]]] {
            // One call, three rings, twelve vertices and two intersecting envelopes.
            assert_eq!(overlay_remaining(&clips, 9), Some(0));
            assert_eq!(overlay_remaining(&clips, 8), None);
        }
        assert_eq!(overlay_remaining(&[&a[..]; 200], AecRoomsBudget::default().max_overlay_work), None);
    }
    use acadrust::entities::{
        Arc, Line, LwPolyline, LwVertex, Text, TextHorizontalAlignment, TextVerticalAlignment,
    };
    use acadrust::{CadDocument, EntityType, Vector2, Vector3};

    fn add_poly(doc: &mut CadDocument, pts: &[(f64, f64)], closed: bool, layer: &str) {
        let mut lp = LwPolyline::new();
        lp.common.layer = layer.to_string();
        lp.is_closed = closed;
        for &(x, y) in pts {
            lp.vertices.push(LwVertex::new(Vector2::new(x, y)));
        }
        doc.add_entity(EntityType::LwPolyline(lp)).unwrap();
    }

    #[test]
    fn room_sample_avoids_the_subtracted_core() {
        let shell = [[0., 0.], [10., 0.], [10., 10.], [0., 10.]];
        let shaft = [[3., 3.], [7., 3.], [7., 7.], [3., 7.]];
        for offset in [0., 1e9] {
            let shift = |[x, y]: [f64; 2]| [offset + x, offset + y];
            let outer = shell.map(shift);
            let hole = shaft.map(shift);
            let [x, y, _, _] = poly_bbox(&outer);
            let net = polygon_difference_components(&outer, &[&hole], [x, y]);
            let (area, sample) = (net.area, net_sample(&net, [x, y]));
            assert!((area - 84.).abs() < 1e-6);
            let [x, y] = sample.unwrap().map(|v| v - offset);
            assert!(x > 0. && x < 10. && y > 0. && y < 10.);
            assert!(x < 3. || x > 7. || y < 3. || y > 7.);
        }
    }

    #[test]
    fn largest_part_area_measures_each_part_net_of_its_own_holes() {
        let empty = BooleanPolygonsResult { polygons: Vec::new(), area: 0., perimeter: 0. };
        assert_eq!(largest_part_area(&empty), 0.);
        let part_area = |p: &OverlayPolygon| {
            let rings: Vec<Vec<[f64; 2]>> =
                std::iter::once(p.exterior.clone()).chain(p.holes.iter().cloned()).collect();
            cad_kernel::geom2d::shape_net_area(&rings)
        };
        // A 10 x 10 face cut by a vertical strip (x 2..3) and a horizontal strip (y 8..8.5,
        // x 3..10), with a 1 x 1 shaft in the lower right part: three disjoint parts of
        // 20, 7 * 8 - 1 = 55 and 7 * 1.5 = 10.5. The largest part is not the first drawn,
        // carries a hole, and the gate must read it net of that hole at any world offset.
        let face = [[0., 0.], [10., 0.], [10., 10.], [0., 10.]];
        let v_strip = [[2., -1.], [3., -1.], [3., 11.], [2., 11.]];
        let h_strip = [[2.5, 8.], [11., 8.], [11., 8.5], [2.5, 8.5]];
        let shaft = [[5., 4.], [6., 4.], [6., 5.], [5., 5.]];
        for offset in [0., 1e7, 1e9] {
            let shift = |pts: [[f64; 2]; 4]| pts.map(|[x, y]| [x + offset, y + offset]);
            let (face, v, h, s) = (shift(face), shift(v_strip), shift(h_strip), shift(shaft));
            let net = polygon_difference_components(&face, &[&v, &h, &s], [offset, offset]);
            assert_eq!(net.polygons.len(), 3, "offset={offset}: {:?}", net.polygons);
            let largest = largest_part_area(&net);
            assert!((largest - 55.).abs() < 1e-6, "offset={offset}: largest={largest}");
            assert_eq!(net.polygons[0].holes.len(), 1, "offset={offset}");
            for part in &net.polygons {
                assert!(part_area(part) <= largest + 1e-9, "offset={offset}: {part:?}");
            }
            assert!((net.area - (20. + 55. + 10.5)).abs() < 1e-6, "offset={offset}: {}", net.area);
            // One part: the gate is exactly the canonical net area, holes included.
            let shell = shift([[0., 0.], [2., 0.], [2., 10.], [0., 10.]]);
            let single = polygon_difference_components(&shell, &[&s], [offset, offset]);
            assert_eq!(single.polygons.len(), 1);
            assert_eq!(largest_part_area(&single), single.area);
            assert!((single.area - 20.).abs() < 1e-6);
        }
    }

    /// `rows` x `cols` bays with trimmed 240 mm double-line walls: one outer-skin ring and one
    /// inner-face ring per room, all drawn as separate LINEs, one name per room (#1276).
    fn trimmed_wall_grid(rows: usize, cols: usize, bay: f64) -> CadDocument {
        let t = 240.0;
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4; // mm
        let rect = |doc: &mut CadDocument, x0: f64, y0: f64, x1: f64, y1: f64| {
            let c = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)];
            for i in 0..4 {
                let (a, b) = (c[i], c[(i + 1) % 4]);
                let mut line = Line::from_coords(a.0, a.1, 0.0, b.0, b.1, 0.0);
                line.common.layer = "WALL".to_string();
                doc.add_entity(EntityType::Line(line)).unwrap();
            }
        };
        rect(&mut doc, -t / 2., -t / 2., cols as f64 * bay + t / 2., rows as f64 * bay + t / 2.);
        for r in 0..rows {
            for c in 0..cols {
                let (x, y) = (c as f64 * bay, r as f64 * bay);
                rect(&mut doc, x + t / 2., y + t / 2., x + bay - t / 2., y + bay - t / 2.);
                doc.add_entity(EntityType::Text(Box::new(
                    Text::with_value(format!("ROOM{r}{c}"), Vector3::new(x + bay / 2., y + bay / 2., 0.0))
                        .with_height(300.0),
                )))
                .unwrap();
            }
        }
        doc
    }

    #[test]
    fn trimmed_wall_junction_squares_are_not_an_unnamed_room() {
        // 2x3: ten 0.0576 m2 junction/corner squares sum to 0.576 m2 > 0.45 m2 (#1276).
        for (rows, cols) in [(1, 2), (2, 2), (2, 3), (3, 4)] {
            let doc = trimmed_wall_grid(rows, cols, 3600.0);
            let rep = extract_virtual_rooms_from_doc(&doc, "grid.dxf", "Model", false, None).unwrap();
            assert_eq!(rep.virtual_rooms.len(), rows * cols, "{rows}x{cols}: {:?}", rep.virtual_rooms);
            assert!(rep.virtual_rooms.iter().all(|r| !r.labels.is_empty()), "{:?}", rep.virtual_rooms);
            let want = (rows * cols) as f64 * 3.36 * 3.36;
            let total = rep.virtual_rooms_total_area_m2.unwrap();
            assert!((total - want).abs() < 0.01, "{rows}x{cols}: total={total} want={want}");
        }
    }

    #[test]
    fn named_face_dropped_as_fragments_is_reported_in_degradation() {
        // A room name drawn inside a 240 x 240 mm junction square: that face's parts are all
        // below `min_room_area_m2`, so it is dropped, and the lost name must surface as a
        // degradation reason rather than only a trace. A dimension-like text in the same
        // square cannot name a room and must leave the report undegraded.
        //
        // The square is the T junction on the outer skin's bottom edge, one of the ten parts
        // of the dropped outer-skin face; an interior cross junction is not one of them. The
        // text is middle-centred on it, since a room text binds by its extent's centre and a
        // left-aligned insert would put that centre on the neighbouring wall strip.
        const REASON: &str = "virtual_rooms_named_faces_below_min_part_area(";
        let junction = Vector3::new(3600.0, 0.0, 0.0);
        for (text, named) in [("卫生间", true), ("1200", false)] {
            let mut doc = trimmed_wall_grid(2, 3, 3600.0);
            let mut label = Text::with_value(text.to_string(), junction).with_height(100.0);
            label.horizontal_alignment = TextHorizontalAlignment::Center;
            label.vertical_alignment = TextVerticalAlignment::Middle;
            label.alignment_point = Some(junction);
            doc.add_entity(EntityType::Text(Box::new(label))).unwrap();
            let rep = extract_virtual_rooms_from_doc(&doc, "named.dxf", "Model", false, None).unwrap();
            assert_eq!(rep.virtual_rooms.len(), 6, "{text}: {:?}", rep.virtual_rooms);
            assert!(rep.virtual_rooms.iter().all(|r| !r.labels.iter().any(|l| l == text)), "{text}");
            let reasons = &rep.degradation.degraded_reasons;
            let hits: Vec<_> = reasons.iter().filter(|r| r.starts_with(REASON)).collect();
            if named {
                assert!(rep.degradation.degraded, "{text}: {reasons:?}");
                assert_eq!(hits.len(), 1, "{text}: {reasons:?}");
                assert!(hits[0].contains("count=1,"), "{text}: {reasons:?}");
            } else {
                assert!(hits.is_empty(), "{text}: {reasons:?}");
                assert!(!rep.degradation.degraded, "{text}: {reasons:?}");
            }
        }
        // The plain grid (names only in the rooms) drops its junction squares silently.
        let plain = trimmed_wall_grid(2, 3, 3600.0);
        let rep = extract_virtual_rooms_from_doc(&plain, "plain.dxf", "Model", false, None).unwrap();
        assert!(!rep.degradation.degraded, "{:?}", rep.degradation);
    }

    #[test]
    fn small_connected_room_above_the_minimum_is_still_a_room() {
        // One 700 x 700 mm room (0.49 m2) in the same trimmed wall: a single connected part
        // above `min_room_area_m2` must survive the per-part gate.
        let doc = trimmed_wall_grid(1, 1, 700.0 + 240.0);
        let rep = extract_virtual_rooms_from_doc(&doc, "small.dxf", "Model", false, None).unwrap();
        assert_eq!(rep.virtual_rooms.len(), 1, "{:?}", rep.virtual_rooms);
        assert!((rep.virtual_rooms[0].area_m2.unwrap() - 0.49).abs() < 0.005);
    }

    #[test]
    fn test_open_doorway_double_line_wall_room_and_column_subtraction() {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4; // mm

        // Room [0..4000] x [0..3000] = 12.0 m² with 200mm double-line wall & 900mm open doorway [1500..2400]
        add_poly(
            &mut doc,
            &[
                (1500.0, 0.0),
                (0.0, 0.0),
                (0.0, 3000.0),
                (4000.0, 3000.0),
                (4000.0, 0.0),
                (2400.0, 0.0),
            ],
            false,
            "WALL",
        );
        add_poly(
            &mut doc,
            &[
                (1500.0, -200.0),
                (-200.0, -200.0),
                (-200.0, 3200.0),
                (4200.0, 3200.0),
                (4200.0, -200.0),
                (2400.0, -200.0),
            ],
            false,
            "WALL",
        );
        // Jamb caps
        let mut j1 = Line::from_coords(1500.0, -200.0, 0.0, 1500.0, 0.0, 0.0);
        j1.common.layer = "WALL".to_string();
        doc.add_entity(EntityType::Line(j1)).unwrap();
        let mut j2 = Line::from_coords(2400.0, -200.0, 0.0, 2400.0, 0.0, 0.0);
        j2.common.layer = "WALL".to_string();
        doc.add_entity(EntityType::Line(j2)).unwrap();

        // Door leaf + 90-deg door swing arc
        let mut leaf = Line::from_coords(1500.0, 0.0, 0.0, 1500.0, 900.0, 0.0);
        leaf.common.layer = "DOOR".to_string();
        doc.add_entity(EntityType::Line(leaf)).unwrap();
        let mut arc = Arc::new();
        arc.common.layer = "DOOR".to_string();
        arc.center = Vector3::new(1500.0, 0.0, 0.0);
        arc.radius = 900.0;
        arc.start_angle = 0.0;
        arc.end_angle = std::f64::consts::FRAC_PI_2;
        doc.add_entity(EntityType::Arc(arc)).unwrap();

        doc.add_entity(EntityType::Text(
            Box::new(Text::with_value("主卧".to_string(), Vector3::new(1800.0, 1500.0, 0.0))
                .with_height(180.0)),
        ))
        .unwrap();

        let rep = extract_virtual_rooms_from_doc(&doc, "room.dxf", "Model", false, None).unwrap();
        assert_eq!(rep.virtual_rooms.len(), 1, "rooms={:?}", rep.virtual_rooms);
        let r = &rep.virtual_rooms[0];
        assert_eq!(r.name.as_deref(), Some("主卧"));
        assert!((r.area_m2.unwrap() - 12.0).abs() < 0.05, "room={:?}", r);
        assert!(r.virtual_bridges_used >= 1);

        // Now add a 500x500 mm interior column (0.25 m²) and verify exact net area 11.75 m²!
        add_poly(
            &mut doc,
            &[
                (500.0, 500.0),
                (1000.0, 500.0),
                (1000.0, 1000.0),
                (500.0, 1000.0),
            ],
            true,
            "S-COLUMN",
        );
        let rep2 = extract_virtual_rooms_from_doc(&doc, "room_col.dxf", "Model", false, None).unwrap();
        assert_eq!(rep2.virtual_rooms.len(), 1);
        let r2 = &rep2.virtual_rooms[0];
        assert_eq!(r2.subtracted_islands, 1);
        assert!((r2.area_m2.unwrap() - 11.75).abs() < 0.05, "room2={:?}", r2);

        // Verify AxisGrid binding attaches `"1-2轴 × A-B轴"`
        use crate::domains::aec::{AxisGrid, AxisLine};
        let grid = AxisGrid {
            ok: true,
            layout: "Model".to_string(),
            x_axes: vec![
                AxisLine {
                    label: "1".to_string(),
                    orientation: "vertical",
                    coord: 0.0,
                    span: [-500.0, 3500.0],
                    layer: "AXIS".to_string(),
                    bubble_centers: vec![],
                },
                AxisLine {
                    label: "2".to_string(),
                    orientation: "vertical",
                    coord: 4000.0,
                    span: [-500.0, 3500.0],
                    layer: "AXIS".to_string(),
                    bubble_centers: vec![],
                },
            ],
            y_axes: vec![
                AxisLine {
                    label: "A".to_string(),
                    orientation: "horizontal",
                    coord: 0.0,
                    span: [-500.0, 4500.0],
                    layer: "AXIS".to_string(),
                    bubble_centers: vec![],
                },
                AxisLine {
                    label: "B".to_string(),
                    orientation: "horizontal",
                    coord: 3000.0,
                    span: [-500.0, 4500.0],
                    layer: "AXIS".to_string(),
                    bubble_centers: vec![],
                },
            ],
            oblique_axes: vec![],
            arc_axes: vec![],
            intersections: vec![],
            span_bbox: None,
            inferred_from_bubbles: false,
            degradation: cad_kernel::DegradationMeta::new(),
        };
        let rep3 = extract_virtual_rooms_from_doc(&doc, "room_ax.dxf", "Model", false, Some(&grid)).unwrap();
        assert_eq!(rep3.virtual_rooms[0].axis_location.as_deref(), Some("1-2轴 × A-B轴"));

        // A single retained direction can locate the room, but has no crossing axis (#1098).
        let bbox = rep3.virtual_rooms[0].bbox;
        let locate = |grid: &AxisGrid, point| format_room_axis_location(grid, point, bbox, 1.0);
        let mut grid = grid;
        let y_axes = std::mem::take(&mut grid.y_axes);
        assert_eq!(locate(&grid, [3240., 100.]).as_deref(), Some("1-2轴 (距1轴 +3240)"));
        assert_eq!(locate(&grid, [4000., 100.]).as_deref(), Some("2轴"));
        grid.x_axes.clear();
        assert!(locate(&grid, [0., 0.]).is_none());
        grid.y_axes = y_axes;
        assert_eq!(locate(&grid, [100., -120.]).as_deref(), Some("<A轴 (距A轴 -120)"));
    }

    #[test]
    fn test_disconnected_core_and_four_line_column_subtraction() {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4; // mm

        let add_closed_wall = |doc: &mut CadDocument, coords: &[(f64, f64)]| {
            let mut poly = LwPolyline::new();
            poly.common.layer = "WALL".to_string();
            poly.is_closed = true;
            for &(x, y) in coords {
                poly.vertices.push(LwVertex::new(Vector2::new(x, y)));
            }
            doc.add_entity(EntityType::LwPolyline(poly)).unwrap();
        };

        // 10m x 10m office with 200mm double-line perimeter
        add_closed_wall(&mut doc, &[(0.0, 0.0), (10000.0, 0.0), (10000.0, 10000.0), (0.0, 10000.0)]);
        add_closed_wall(&mut doc, &[(-200.0, -200.0), (10200.0, -200.0), (10200.0, 10200.0), (-200.0, 10200.0)]);
        // Disconnected 3m x 3m core (outer 3.4m x 3.4m = 11.56 m², inner 3m x 3m = 9.0 m²)
        add_closed_wall(&mut doc, &[(3300.0, 3300.0), (6700.0, 3300.0), (6700.0, 6700.0), (3300.0, 6700.0)]);
        add_closed_wall(&mut doc, &[(3500.0, 3500.0), (6500.0, 3500.0), (6500.0, 6500.0), (3500.0, 6500.0)]);

        // 600x600mm (0.36 m²) column drawn as 4 LINEs on S-COL
        for ((x0, y0), (x1, y1)) in [
            ((1000.0, 1000.0), (1600.0, 1000.0)),
            ((1600.0, 1000.0), (1600.0, 1600.0)),
            ((1600.0, 1600.0), (1000.0, 1600.0)),
            ((1000.0, 1600.0), (1000.0, 1000.0)),
        ] {
            let mut ln = Line::from_coords(x0, y0, 0.0, x1, y1, 0.0);
            ln.common.layer = "S-COL".to_string();
            doc.add_entity(EntityType::Line(ln)).unwrap();
        }

        doc.add_entity(EntityType::Text(
            Box::new(Text::with_value("办公区".to_string(), Vector3::new(1500.0, 8000.0, 0.0))
                .with_height(250.0)),
        ))
        .unwrap();
        doc.add_entity(EntityType::Text(
            Box::new(Text::with_value("核心筒".to_string(), Vector3::new(4500.0, 4800.0, 0.0))
                .with_height(250.0)),
        ))
        .unwrap();

        let rep = extract_virtual_rooms_from_doc(&doc, "office_core.dxf", "Model", false, None).unwrap();
        assert_eq!(rep.virtual_rooms.len(), 2, "rooms={:?}", rep.virtual_rooms);
        let office = rep.virtual_rooms.iter().find(|r| r.name.as_deref() == Some("办公区")).expect("office");
        let core = rep.virtual_rooms.iter().find(|r| r.name.as_deref() == Some("核心筒")).expect("core");
        assert!((office.area_m2.unwrap() - 88.08).abs() < 0.05, "office={:?}", office);
        assert!((core.area_m2.unwrap() - 9.0).abs() < 0.05, "core={:?}", core);
        let total = rep.virtual_rooms_total_area_m2.unwrap();
        assert!((total - 97.08).abs() < 0.1 && total < 100.0, "total={total}");
    }

    #[test]
    fn test_cooperative_cancellation_aborts_virtual_rooms() {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4;
        add_poly(
            &mut doc,
            &[(0.0, 0.0), (4000.0, 0.0), (4000.0, 3000.0), (0.0, 3000.0)],
            true,
            "WALL",
        );
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let err = cad_kernel::request_ctx::with_request(Some(flag), || {
            extract_virtual_rooms_from_doc(&doc, "cancel.dxf", "Model", false, None)
        })
        .expect_err("pre-cancelled request must abort cleanly");
        assert!(err.contains("Cancelled"), "unexpected err: {err}");
    }

    #[test]
    fn single_line_duplicate_jamb_keeps_both_rooms_and_one_bridge() {
        for extra in [
            vec![],
            vec![(1000., 2000.)],
            vec![(2000., 0.)],
            vec![(2000., 1000.), (5000., 2900.), (2900., 4000.)],
        ] {
            let mut doc = CadDocument::new();
            doc.header.insertion_units = 4;
            let walls = [
                (0., 0., 10000., 0.),
                (10000., 0., 10000., 5000.),
                (10000., 5000., 0., 5000.),
                (0., 5000., 0., 0.),
                (5000., 0., 5000., 2000.),
                (5000., 2900., 5000., 5000.),
            ];
            let copies = extra.iter().map(|&(a, b)| (5000., a, 5000., b));
            for (x0, y0, x1, y1) in walls.into_iter().chain(copies) {
                let mut line = Line::from_coords(x0, y0, 0., x1, y1, 0.);
                line.common.layer = "A-WALL".into();
                doc.add_entity(EntityType::Line(line)).unwrap();
            }
            for (name, x) in [("A室", 2500.), ("B室", 7500.)] {
                let text = Text::with_value(name, Vector3::new(x, 2500., 0.));
                doc.add_entity(EntityType::Text(text.with_height(250.))).unwrap();
            }
            let rep = extract_virtual_rooms_from_doc(&doc, "jamb.dxf", "Model", false, None).unwrap();
            assert_eq!(rep.virtual_bridges_inserted, 1, "{extra:?}");
            assert_eq!(rep.virtual_rooms.len(), 2, "{extra:?}");
            for name in ["A室", "B室"] {
                let room = rep.virtual_rooms.iter().find(|r| r.name.as_deref() == Some(name)).unwrap();
                assert_eq!(room.area_m2, Some(25.), "{extra:?}");
            }
        }
    }

    #[test]
    fn single_line_duplicate_jamb_does_not_hide_a_real_junction() {
        let jamb = [0., 0.];
        let end = [900., 0.];
        let count = |others: &[RawSeg]| {
            let mut walls = vec![
                // Too short to carry a direction of its own, but it lies on the wall: a copy.
                wall_line(jamb, [-15., 0.]),
                wall_line(jamb, [-1000., 0.]),
                wall_line([-2000., 0.], jamb),
                wall_line(end, [2900., 0.]),
            ];
            walls.extend_from_slice(others);
            let indices: Vec<_> = (0..walls.len()).collect();
            let mut bridges = Vec::new();
            single_line_door_bridges(&walls, &indices, 10., 700., 1200., 0.98, &mut bridges);
            bridges.len()
        };
        assert_eq!(count(&[]), 1);
        // Near-coincident copies repeat the wall exactly like bit-identical ones (#1374): a
        // jittered jamb, a 0.5 mm lateral offset, a 2 mm rise over 2 m, a 4 mm blip past the jamb.
        assert_eq!(count(&[wall_line([1e-6, 0.], [-1000., 0.])]), 1);
        assert_eq!(count(&[wall_line([-1e-6, 0.5], [-1500., 0.5])]), 1);
        assert_eq!(count(&[wall_line(jamb, [-2000., 2.])]), 1);
        assert_eq!(count(&[wall_line([4., 0.], [-600., 0.])]), 1);
        // Real junctions still close the doorway: a continuation, a longer stroke through it,
        // a branch and transverse walls.
        assert_eq!(count(&[wall_line(jamb, end)]), 0);
        assert_eq!(count(&[wall_line([-100., 0.], [1000., 0.])]), 0);
        assert_eq!(count(&[wall_line(jamb, [-2000., 500.])]), 0);
        assert_eq!(count(&[
            wall_line([0., -2000.], [0., 2000.]),
            wall_line([900., -2000.], [900., 2000.]),
        ]), 0);
    }

    #[test]
    fn single_line_duplicate_pier_keeps_both_facing_doorways() {
        for y in [0., 1000.] {
            let bridges = |copies: &[RawSeg]| {
                let mut walls = vec![
                    wall_line([0., 0.], [3000., 0.]),
                    wall_line([4500., y], [4900., y]),
                    wall_line([6400., 0.], [10000., 0.]),
                ];
                walls.extend_from_slice(copies);
                let indices: Vec<_> = (0..walls.len()).collect();
                let mut out = Vec::new();
                single_line_door_bridges(&walls, &indices, 10., 500., 2600., 0.98, &mut out);
                out
            };
            let single = bridges(&[]);
            if y == 0. {
                assert_eq!(single, vec![([3000., 0.], [4500., 0.]), ([4900., 0.], [6400., 0.])]);
            } else {
                assert!(single.is_empty(), "{single:?}");
            }
            for (k, copies) in [
                vec![wall_line([4900., y], [4500., y])],
                vec![wall_line([4900., y], [4500., y]), wall_line([4500., y], [4900., y])],
                vec![wall_line([4500., y + 0.4], [4899.9, y + 0.4])],
            ]
            .into_iter()
            .enumerate()
            {
                assert_eq!(bridges(&copies), single, "y={y} copies#{k}");
            }
        }
    }

    /// Repeating a stroke in place, exactly or near-coincidently, changes nothing: the walls get
    /// exactly the bridges a single copy gets. This covers a 400 mm pier tied to a short wall,
    /// whose single copy casts corner rays, as well as floating marks (a small or a long cross),
    /// which cast none however often they are drawn; whether a mark bridges is decided for the
    /// single copy, not by how often it is drawn (#1374, #1385 review).
    #[test]
    fn single_line_repeated_strokes_bridge_exactly_like_one_copy() {
        let hall = [
            wall_line([0., 0.], [10000., 0.]),
            wall_line([10000., 0.], [10000., 8000.]),
            wall_line([10000., 8000.], [0., 8000.]),
            wall_line([0., 8000.], [0., 0.]),
        ];
        let run = |strokes: &[RawSeg]| {
            let walls: Vec<RawSeg> = hall.iter().chain(strokes).cloned().collect();
            let indices: Vec<_> = (0..walls.len()).collect();
            let mut out = Vec::new();
            single_line_door_bridges(&walls, &indices, 10., 500., 2000., 0.98, &mut out);
            out.sort_by(|a, b| a.partial_cmp(b).unwrap());
            out
        };
        // A 400 mm pier hanging from a 1 m wall that touches nothing else.
        let pier = [
            wall_line([1500., 1000.], [1500., 1400.]),
            wall_line([1000., 1400.], [2000., 1400.]),
        ];
        let pier_near = [wall_line([1500.5, 1000.], [1500.5, 1400.])];
        let cross = [
            wall_line([1850., 2000.], [2150., 2000.]),
            wall_line([2000., 1850.], [2000., 2150.]),
        ];
        let cross_near = [
            wall_line([2150., 2000.5], [1850., 2000.5]),
            wall_line([2000.5, 1850.], [2000.5, 2149.]),
        ];
        let long_cross = [
            wall_line([1000., 2000.], [3000., 2000.]),
            wall_line([2000., 1000.], [2000., 3000.]),
        ];
        // The tied pier's single copy casts corner rays to the outer walls, from the pier's free
        // end and from the far end of the wall it hangs from.
        assert_eq!(
            run(&pier),
            vec![([1000., 1400.], [0., 1400.]), ([1500., 1000.], [1500., 0.])]
        );
        assert!(run(&cross).is_empty());
        let long_near = [wall_line([1000., 2000.3], [2999., 2000.3])];
        let shapes: [(&[RawSeg], &[RawSeg]); 3] =
            [(&pier[..], &pier_near[..]), (&cross[..], &cross_near[..]), (&long_cross[..], &long_near[..])];
        for (k, (shape, near)) in shapes.into_iter().enumerate() {
            let single = run(shape);
            for copies in 2..=3 {
                // `RawSeg` is `Clone`, not `Copy`, so `<[_]>::repeat` does not apply.
                let repeated: Vec<RawSeg> =
                    (0..copies).flat_map(|_| shape.iter().cloned()).collect();
                assert_eq!(run(&repeated), single, "shape {k} x{copies}");
            }
            let with_near: Vec<RawSeg> = shape.iter().chain(near).cloned().collect();
            assert_eq!(run(&with_near), single, "shape {k} + near copy");
        }
    }

    /// A near-coincident copy flush with a wall end changes nothing, under rigid motions far from
    /// the origin (#1385 CI: the floating cross + near copy, rotated and 1e7 from the origin). A
    /// copy reaching past the end moves the doorway to the copy's outer tip: the same bridge as a
    /// single stroke that long, off by no more than the copy's lateral offset.
    #[test]
    fn single_line_near_copy_of_a_wall_end_bridges_like_one_stroke() {
        for (deg, off) in [(0.0, [0.0, 0.0]), (33.3, [-2.5e6, 4.0e6]), (137.0, [1.0e7, -1.0e7])] {
            let (sn, cs) = f64::to_radians(deg).sin_cos();
            let m = |p: [f64; 2]| [p[0] * cs - p[1] * sn + off[0], p[0] * sn + p[1] * cs + off[1]];
            let seg = |a: [f64; 2], b: [f64; 2]| wall_line(m(a), m(b));
            let hall = [
                seg([0., 0.], [10000., 0.]),
                seg([10000., 0.], [10000., 8000.]),
                seg([10000., 8000.], [0., 8000.]),
                seg([0., 8000.], [0., 0.]),
            ];
            let run = |strokes: &[RawSeg]| {
                let walls: Vec<RawSeg> = hall.iter().chain(strokes).cloned().collect();
                let indices: Vec<_> = (0..walls.len()).collect();
                let mut out = Vec::new();
                single_line_door_bridges(&walls, &indices, 10., 500., 2000., 0.98, &mut out);
                out.sort_by(|a, b| a.partial_cmp(b).unwrap());
                out
            };
            for half in [150., 300., 1000.] {
                let cross = [
                    seg([2000. - half, 2000.], [2000. + half, 2000.]),
                    seg([2000., 2000. - half], [2000., 2000. + half]),
                ];
                // Each copy is flush with one end of its stroke and 1 mm short of the other.
                let near = [
                    seg([2000. - half, 2000.4], [2000. + half - 1., 2000.4]),
                    seg([2000.4, 2000. + half], [2000.4, 2000. - half + 1.]),
                ];
                let single = run(&cross);
                let with_near: Vec<RawSeg> = cross.iter().chain(&near).cloned().collect();
                assert_eq!(run(&with_near), single, "deg={deg} half={half}");
            }
            // A 400 mm pier hanging from a 1 m wall, with a shorter copy 0.4 mm off its line
            // reaching 50 mm past its lower end: the corner ray starts at the copy's tip, where a
            // single 450 mm pier would start it, give or take the 0.4 mm offset.
            let tie = seg([1500., 1450.], [2500., 1450.]);
            let wall = seg([2000., 1050.], [2000., 1450.]);
            let past = seg([2000.4, 1000.], [2000.4, 1350.]);
            let got = run(&[wall, past, tie.clone()]);
            let want = run(&[seg([2000., 1000.], [2000., 1450.]), tie]);
            assert_eq!(want.len(), 2, "deg={deg} want={want:?}");
            assert_eq!(got.len(), want.len(), "deg={deg} got={got:?} want={want:?}");
            let tol = 0.4 + 1e-12 * (1.0e4 + off[0].abs().max(off[1].abs()));
            for (g, w) in got.iter().zip(&want) {
                for (gp, wp) in [(g.0, w.0), (g.1, w.1)] {
                    let d = (gp[0] - wp[0]).hypot(gp[1] - wp[1]);
                    assert!(d <= tol, "deg={deg} got={got:?} want={want:?}");
                }
            }
        }
    }

    #[test]
    fn test_single_line_open_doorway_45deg_chamfer_room() {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4; // mm
        // 6m x 5m minus 2m x 2m/2 chamfer = 28.0 m², with 900mm open doorway [2000..2900] on y=0
        for ((x0, y0), (x1, y1)) in [
            ((0.0, 0.0), (2000.0, 0.0)),
            ((2900.0, 0.0), (6000.0, 0.0)),
            ((6000.0, 0.0), (6000.0, 3000.0)),
            ((6000.0, 3000.0), (4000.0, 5000.0)),
            ((4000.0, 5000.0), (0.0, 5000.0)),
            ((0.0, 5000.0), (0.0, 0.0)),
        ] {
            let mut ln = Line::from_coords(x0, y0, 0.0, x1, y1, 0.0);
            ln.common.layer = "A-WALL".to_string();
            doc.add_entity(EntityType::Line(ln)).unwrap();
        }
        // Thin interior furniture lines must be excluded and never steal area
        for ((x0, y0), (x1, y1)) in [
            ((1000.0, 2000.0), (2000.0, 2000.0)),
            ((1000.0, 2000.0), (1000.0, 3000.0)),
        ] {
            let mut ln = Line::from_coords(x0, y0, 0.0, x1, y1, 0.0);
            ln.common.layer = "A-FURN".to_string();
            doc.add_entity(EntityType::Line(ln)).unwrap();
        }
        doc.add_entity(EntityType::Text(
            Box::new(Text::with_value("斜角办公室".to_string(), Vector3::new(2200.0, 2600.0, 0.0))
                .with_height(250.0)),
        ))
        .unwrap();

        let rep = extract_virtual_rooms_from_doc(&doc, "chamfer.dxf", "Model", false, None).unwrap();
        assert_eq!(rep.virtual_rooms.len(), 1, "rooms={:?}", rep.virtual_rooms);
        let r = &rep.virtual_rooms[0];
        assert_eq!(r.name.as_deref(), Some("斜角办公室"));
        assert!((r.area_m2.unwrap() - 28.0).abs() < 0.05, "room={:?}", r);
        assert_eq!(r.virtual_bridges_used, 1);
    }

    fn add_wall_lines(doc: &mut CadDocument, lines: &[((f64, f64), (f64, f64))]) {
        for &((x0, y0), (x1, y1)) in lines {
            let mut ln = Line::from_coords(x0, y0, 0.0, x1, y1, 0.0);
            ln.common.layer = "A-WALL".to_string();
            doc.add_entity(EntityType::Line(ln)).unwrap();
        }
    }

    /// #1374: a doorway jamb drawn twice (collinear overlap left by copy-paste without OVERKILL,
    /// or a PDF double stroke) is still one wall end, so the doorway keeps its bridge and the
    /// two rooms neither merge nor vanish.
    #[test]
    fn test_single_line_doubled_jamb_keeps_doorway_bridge() {
        let cases: [&[((f64, f64), (f64, f64))]; 7] = [
            &[],
            &[((5000.0, 1000.0), (5000.0, 2000.0))],
            &[((5000.0, 2000.0), (5000.0, 1000.0))],
            &[((5000.0, 0.0), (5000.0, 2000.0))],
            &[((5000.0, 2900.0), (5000.0, 4000.0))],
            &[((5000.0, 1000.0), (5000.0, 2000.0)), ((5000.0, 2900.0), (5000.0, 5000.0))],
            // Control: a short copy nested inside the jamb, away from both of its ends. Its own
            // ends lie on the jamb's interior, so it adds no free end.
            &[((5000.0, 500.0), (5000.0, 1500.0))],
        ];
        for extra in cases {
            let mut doc = CadDocument::new();
            doc.header.insertion_units = 4; // mm
            // 10m x 5m split by a single-line partition with a 900mm open doorway [2000..2900].
            add_wall_lines(
                &mut doc,
                &[
                    ((0.0, 0.0), (10000.0, 0.0)),
                    ((10000.0, 0.0), (10000.0, 5000.0)),
                    ((10000.0, 5000.0), (0.0, 5000.0)),
                    ((0.0, 5000.0), (0.0, 0.0)),
                    ((5000.0, 0.0), (5000.0, 2000.0)),
                    ((5000.0, 2900.0), (5000.0, 5000.0)),
                ],
            );
            add_wall_lines(&mut doc, extra);
            for (name, x) in [("A室", 1000.0), ("B室", 7000.0)] {
                doc.add_entity(EntityType::Text(
                    Box::new(Text::with_value(name.to_string(), Vector3::new(x, 1000.0, 0.0)).with_height(300.0)),
                ))
                .unwrap();
            }
            let rep = extract_virtual_rooms_from_doc(&doc, "jamb.dxf", "Model", false, None).unwrap();
            let mut got: Vec<(Option<String>, f64)> =
                rep.virtual_rooms.iter().map(|r| (r.name.clone(), r.area_m2.unwrap_or(0.0))).collect();
            got.sort_by(|a, b| a.0.cmp(&b.0));
            assert_eq!(got.len(), 2, "extra={extra:?} rooms={got:?}");
            assert_eq!(got[0].0.as_deref(), Some("A室"), "extra={extra:?} rooms={got:?}");
            assert_eq!(got[1].0.as_deref(), Some("B室"), "extra={extra:?} rooms={got:?}");
            assert!(got.iter().all(|r| (r.1 - 25.0).abs() < 0.05), "extra={extra:?} rooms={got:?}");
            assert_eq!(rep.virtual_bridges_inserted, 1, "extra={extra:?}");
        }
    }

    /// #1374 on the 04 takeoff bench room: doubling the wall that ends at the doorway jamb must
    /// not drop the room.
    #[test]
    fn test_single_line_chamfer_room_with_doubled_doorway_wall() {
        for extra in [
            [((0.0, 0.0), (2000.0, 0.0))],
            [((6000.0, 0.0), (2900.0, 0.0))],
        ] {
            let mut doc = CadDocument::new();
            doc.header.insertion_units = 4; // mm
            add_wall_lines(
                &mut doc,
                &[
                    ((0.0, 0.0), (2000.0, 0.0)),
                    ((2900.0, 0.0), (6000.0, 0.0)),
                    ((6000.0, 0.0), (6000.0, 3000.0)),
                    ((6000.0, 3000.0), (4000.0, 5000.0)),
                    ((4000.0, 5000.0), (0.0, 5000.0)),
                    ((0.0, 5000.0), (0.0, 0.0)),
                ],
            );
            add_wall_lines(&mut doc, &extra);
            doc.add_entity(EntityType::Text(
                Box::new(Text::with_value("斜角办公室".to_string(), Vector3::new(2200.0, 2600.0, 0.0))
                    .with_height(250.0)),
            ))
            .unwrap();
            let rep = extract_virtual_rooms_from_doc(&doc, "chamfer.dxf", "Model", false, None).unwrap();
            assert_eq!(rep.virtual_rooms.len(), 1, "extra={extra:?} rooms={:?}", rep.virtual_rooms);
            let r = &rep.virtual_rooms[0];
            assert_eq!(r.name.as_deref(), Some("斜角办公室"));
            assert!((r.area_m2.unwrap() - 28.0).abs() < 0.05, "room={:?}", r);
            assert_eq!(rep.virtual_bridges_inserted, 1, "extra={extra:?}");
        }
    }

    #[test]
    fn single_line_free_ends_ignore_collinear_backing_only() {
        let rules = cad_plugin_api::RoomClosureRules::default();
        let g_min = rules.door_min_mm;
        let g_max = rules.door_max_mm;
        let cos_face = rules.door_facing_angle_deg.to_radians().cos();
        let run = |segs: Vec<RawSeg>| {
            let idx: Vec<usize> = (0..segs.len()).collect();
            let mut out = Vec::new();
            single_line_door_bridges(&segs, &idx, 2.0, g_min, g_max, cos_face, &mut out);
            out
        };
        let jambs = || vec![wall_line([0.0, 0.0], [0.0, 2000.0]), wall_line([0.0, 2900.0], [0.0, 5000.0])];

        // Doubled jamb (behind the doorway end): exactly one bridge across the 900 mm doorway.
        for dup in [wall_line([0.0, 1000.0], [0.0, 2000.0]), wall_line([0.0, 2000.0], [0.0, 0.0])] {
            let mut segs = jambs();
            segs.push(dup);
            let out = run(segs);
            assert_eq!(out.len(), 1, "bridges={out:?}");
            let (p, q) = out[0];
            let ys = (p[1].min(q[1]), p[1].max(q[1]));
            assert!(p[0].abs() < 1e-9 && q[0].abs() < 1e-9 && ys == (2000.0, 2900.0), "bridges={out:?}");
        }

        // A collinear stroke that runs past the jamb end is a real continuation: the wall now ends
        // at y=2500, 400 mm from the other jamb, so no doorway bridge may start at y=2000.
        let mut segs = jambs();
        segs.push(wall_line([0.0, 1000.0], [0.0, 2500.0]));
        let out = run(segs);
        assert!(out.is_empty(), "bridges={out:?}");
    }

    #[test]
    fn test_single_line_axes_seam_and_table_excluded() {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4; // mm
        // 8m x 6m = 48.0 m² single-line room crossed by Axes gridlines + side TABLE
        for ((x0, y0), (x1, y1)) in [
            ((0.0, 0.0), (8000.0, 0.0)),
            ((8000.0, 0.0), (8000.0, 6000.0)),
            ((8000.0, 6000.0), (0.0, 6000.0)),
            ((0.0, 6000.0), (0.0, 0.0)),
        ] {
            let mut ln = Line::from_coords(x0, y0, 0.0, x1, y1, 0.0);
            ln.common.layer = "WALL".to_string();
            doc.add_entity(EntityType::Line(ln)).unwrap();
        }
        for ((x0, y0), (x1, y1)) in [
            ((4000.0, -800.0), (4000.0, 6800.0)),
            ((-800.0, 3000.0), (8800.0, 3000.0)),
        ] {
            let mut ln = Line::from_coords(x0, y0, 0.0, x1, y1, 0.0);
            ln.common.layer = "Axes".to_string();
            doc.add_entity(EntityType::Line(ln)).unwrap();
        }
        add_poly(
            &mut doc,
            &[(10000.0, 3000.0), (15000.0, 3000.0), (15000.0, 6000.0), (10000.0, 6000.0)],
            true,
            "TABLE",
        );
        doc.add_entity(EntityType::Text(
            Box::new(Text::with_value("101 会议室".to_string(), Vector3::new(1200.0, 4200.0, 0.0))
                .with_height(260.0)),
        ))
        .unwrap();

        let rep = extract_virtual_rooms_from_doc(&doc, "axes_room.dxf", "Model", false, None).unwrap();
        assert_eq!(rep.virtual_rooms.len(), 1, "rooms={:?}", rep.virtual_rooms);
        let r = &rep.virtual_rooms[0];
        assert_eq!(r.name.as_deref(), Some("101 会议室"));
        assert!((r.area_m2.unwrap() - 48.0).abs() < 0.05, "room={:?}", r);
    }

    /// #1433: a 0-layer overhanging gridline copied in place (same, reversed, longer, 1 mm off)
    /// is still one gridline, so the 10m x 8m hall stays one 80 m² room. A partition drawn twice
    /// that ends at the outer walls still splits the hall.
    #[test]
    fn test_single_line_duplicated_overhanging_gridline_stays_filtered() {
        type L = ((f64, f64), (f64, f64));
        let axis: L = ((5000.0, -1000.0), (5000.0, 9000.0));
        let part: L = ((5000.0, 0.0), (5000.0, 8000.0));
        let cases: [(&str, Vec<L>, &[(&str, f64)]); 8] = [
            ("axis-once", vec![axis], &[("大厅", 80.0)]),
            ("axis-twice", vec![axis, axis], &[("大厅", 80.0)]),
            ("axis-reversed", vec![axis, (axis.1, axis.0)], &[("大厅", 80.0)]),
            ("axis-thrice", vec![axis, axis, axis], &[("大厅", 80.0)]),
            ("axis-longer", vec![axis, ((5000.0, -1500.0), (5000.0, 9500.0))], &[("大厅", 80.0)]),
            ("axis-1mm-off", vec![axis, ((5001.0, -1000.0), (5001.0, 9000.0))], &[("大厅", 80.0)]),
            ("partition-twice", vec![part, part], &[("大厅", 40.0), ("小厅", 40.0)]),
            ("partition-reversed", vec![part, (part.1, part.0)], &[("大厅", 40.0), ("小厅", 40.0)]),
        ];
        for (tag, extra, want) in cases {
            let mut doc = CadDocument::new();
            doc.header.insertion_units = 4; // mm
            let outer = [(0.0, 0.0), (10000.0, 0.0), (10000.0, 8000.0), (0.0, 8000.0), (0.0, 0.0)];
            let lines = outer.windows(2).map(|w| (w[0], w[1])).chain(extra.iter().copied());
            for ((x0, y0), (x1, y1)) in lines.collect::<Vec<_>>() {
                doc.add_entity(EntityType::Line(Line::from_coords(x0, y0, 0.0, x1, y1, 0.0))).unwrap();
            }
            let labels = [("大厅", 2100.0), ("小厅", 7100.0)];
            for &(name, x) in &labels[..want.len()] {
                doc.add_entity(EntityType::Text(Box::new(
                    Text::with_value(name.to_string(), Vector3::new(x, 3000.0, 0.0)).with_height(250.0),
                )))
                .unwrap();
            }
            let rep = extract_virtual_rooms_from_doc(&doc, "axis.dxf", "Model", false, None).unwrap();
            let mut got: Vec<(Option<String>, f64)> =
                rep.virtual_rooms.iter().map(|r| (r.name.clone(), r.area_m2.unwrap_or(0.0))).collect();
            got.sort_by(|a, b| a.0.cmp(&b.0));
            let mut want: Vec<(Option<String>, f64)> = want.iter().map(|&(n, a)| (Some(n.to_string()), a)).collect();
            want.sort_by(|a, b| a.0.cmp(&b.0));
            assert_eq!(got.len(), want.len(), "{tag}: rooms={got:?}");
            for (g, w) in got.iter().zip(&want) {
                assert_eq!(g.0, w.0, "{tag}: rooms={got:?}");
                assert!((g.1 - w.1).abs() < 0.05, "{tag}: rooms={got:?}");
            }
            assert_eq!(rep.virtual_bridges_inserted, 0, "{tag}");
        }
    }

    /// #1433 at the filter itself, under rigid motions far from the origin: every in-place copy of
    /// an overhanging gridline is dropped, while a duplicated wall-to-wall partition, a gridline
    /// whose end meets another collinear stroke end to end, and a one-sided overhang are kept.
    #[test]
    fn overhanging_gridline_filter_treats_in_place_copies_as_one_line() {
        const SNAP: f64 = 10.0;
        const OVERHANG: f64 = 300.0;
        for (deg, off) in [(0.0, [0.0, 0.0]), (33.3, [-2.5e6, 4.0e6]), (137.0, [1.0e7, -1.0e7])] {
            let (sn, cs) = f64::to_radians(deg).sin_cos();
            let m = |p: [f64; 2]| [p[0] * cs - p[1] * sn + off[0], p[0] * sn + p[1] * cs + off[1]];
            let seg = |a: [f64; 2], b: [f64; 2]| wall_line(m(a), m(b));
            let run = |extra: Vec<([f64; 2], [f64; 2])>| {
                let mut segs = vec![
                    seg([0.0, 0.0], [10000.0, 0.0]),
                    seg([10000.0, 0.0], [10000.0, 8000.0]),
                    seg([10000.0, 8000.0], [0.0, 8000.0]),
                    seg([0.0, 8000.0], [0.0, 0.0]),
                ];
                segs.extend(extra.into_iter().map(|(a, b)| seg(a, b)));
                let idx: Vec<usize> = (0..segs.len()).collect();
                filter_overhanging_gridlines(&segs, &idx, SNAP, OVERHANG)
            };
            let axis = ([5000.0, -1000.0], [5000.0, 9000.0]);
            for extra in [
                vec![axis],
                vec![axis, axis],
                vec![axis, (axis.1, axis.0)],
                vec![axis, ([5000.0, -1200.0], [5000.0, 8800.0])],
            ] {
                let kept = run(extra.clone());
                assert_eq!(kept, vec![0, 1, 2, 3], "deg={deg} extra={extra:?}");
            }
            // Kept: a partition drawn twice that ends on the outer walls.
            let part = ([5000.0, 0.0], [5000.0, 8000.0]);
            assert_eq!(run(vec![part, part]).len(), 6, "deg={deg}");
            // Kept: the gridline end meets a collinear stroke end to end (no overlap).
            let tail = ([5000.0, 9000.0], [5000.0, 9500.0]);
            assert_eq!(run(vec![axis, tail]).len(), 6, "deg={deg}");
            // Kept: a copy only 100 mm past the wall leaves a one-sided overhang.
            let short = ([5000.0, -100.0], [5000.0, 9000.0]);
            assert_eq!(run(vec![short, short]).len(), 6, "deg={deg}");
        }
    }

    /// #1374 with #1433: an in-place copy of a crossed wall is the same wall. A free-standing
    /// 2000 mm cross drawn two or three times still crosses one wall per stroke, so neither stroke
    /// becomes an overhanging gridline. A stroke through two distinct walls is still dropped.
    #[test]
    fn overhanging_gridline_filter_counts_a_copied_crossed_wall_once() {
        const SNAP: f64 = 10.0;
        const OVERHANG: f64 = 300.0;
        type S = ([f64; 2], [f64; 2]);
        for (deg, off) in [(0.0, [0.0, 0.0]), (33.3, [-2.5e6, 4.0e6]), (137.0, [1.0e7, -1.0e7])] {
            let (sn, cs) = f64::to_radians(deg).sin_cos();
            let m = |p: [f64; 2]| [p[0] * cs - p[1] * sn + off[0], p[0] * sn + p[1] * cs + off[1]];
            let run = |extra: &[S]| {
                let hall: [S; 4] = [
                    ([0.0, 0.0], [10000.0, 0.0]),
                    ([10000.0, 0.0], [10000.0, 8000.0]),
                    ([10000.0, 8000.0], [0.0, 8000.0]),
                    ([0.0, 8000.0], [0.0, 0.0]),
                ];
                let segs: Vec<RawSeg> =
                    hall.iter().chain(extra).map(|&(a, b)| wall_line(m(a), m(b))).collect();
                let idx: Vec<usize> = (0..segs.len()).collect();
                (idx.clone(), filter_overhanging_gridlines(&segs, &idx, SNAP, OVERHANG))
            };
            let h: S = ([1000.0, 2000.0], [3000.0, 2000.0]);
            let v: S = ([2000.0, 1000.0], [2000.0, 3000.0]);
            for copies in 1..=3 {
                let (all, kept) = run(&[h, v].repeat(copies));
                assert_eq!(kept, all, "deg={deg} copies={copies}");
            }
            // A reversed or slightly longer copy of the crossed stroke is still the same wall.
            for copy in [(v.1, v.0), ([2000.0, 900.0], [2000.0, 3100.0])] {
                let (all, kept) = run(&[h, v, copy]);
                assert_eq!(kept, all, "deg={deg} copy={copy:?}");
            }
            // Dropped: `h` crosses two distinct walls (x = 2000 drawn twice, x = 2600) and
            // overhangs both outermost crossings by >= 300 mm.
            let v2: S = ([2600.0, 1000.0], [2600.0, 3000.0]);
            let (_, kept) = run(&[h, v, v2, v]);
            assert_eq!(kept, vec![0, 1, 2, 3, 5, 6, 7], "deg={deg}");
        }
    }

    #[test]
    fn nested_room_with_five_doors_keeps_short_wall_piers() {
        // The 200 mm square piers are too short for the primary wall-pair pass.
        // Each doorway has two jambs. A row of columns on its own is not a wall.
        for (layer, caps, duplicate, shift, jitter, expect_room) in [
            ("WALL", true, false, 0., 0., true),
            // A 0.02 mm drafting gap at the first pier crosses a 3 mm grid boundary.
            ("WALL", true, false, 0., 0.02, true),
            ("WALL", true, false, 1.49, 0.02, true),
            ("WALL", true, true, 0., 0., true),
            ("WALL", false, false, 0., 0., false),
            ("S-COLUMN", true, false, 0., 0., false),
        ] {
            let mut doc = CadDocument::new();
            doc.header.insertion_units = 4;
            let mut line = |x0, y0, x1, y1, layer: &str| {
                let mut seg = Line::from_coords(x0 + shift, y0 + shift, 0.0, x1 + shift, y1 + shift, 0.0);
                seg.common.layer = layer.to_string();
                doc.add_entity(EntityType::Line(seg)).unwrap();
            };
            for off in [0., 200.] {
                let (l, r, b, t) = (-off, 20000. + off, -off, 12000. + off);
                line(l, b, l, t, "WALL");
                line(l, t, r, t, "WALL");
                line(r, t, r, b, "WALL");
                line(l, b, r, b, "WALL");
                let (l, r, b, t) = (6800. + off, 13200. - off, 6000. + off, 7400. - off);
                line(l, b, l, t, "WALL");
                line(l, t, r, t, "WALL");
                line(r, t, r, b, "WALL");
                line(l, b, 7100., b, "WALL");
                line(12900., b, r, b, "WALL");
                for x in [8100., 9300., 10500., 11700.] {
                    line(x, b, x + 200., b, layer);
                    if caps {
                        let at = x + off + if x == 8100. && off == 0. { jitter } else { 0. };
                        line(at, 6000., at, 6200., layer);
                    }
                }
            }
            if duplicate {
                line(8300., 6000., 8100., 6000., layer);
            }
            for x in [7100., 12900.] {
                line(x, 6000., x, 6200., "WALL");
            }
            for (name, x, y) in [("车间", 3000., 3500.), ("报警阀间", 9100., 6650.)] {
                doc.add_entity(EntityType::Text(
                    Box::new(Text::with_value(name.to_string(), Vector3::new(x + shift, y + shift, 0.)).with_height(180.)),
                )).unwrap();
            }
            let rep = extract_virtual_rooms_from_doc(&doc, "piers.dxf", "Model", false, None).unwrap();
            let rooms = &rep.virtual_rooms;
            assert_eq!(rooms.len(), if expect_room { 2 } else { 1 }, "{layer} caps={caps}: {rooms:?}");
            if expect_room {
                let find = |name: &str| rooms.iter().find(|r| r.name.as_deref() == Some(name)).unwrap();
                let area = 240_000_000. - 6400. * 1400.;
                assert!((find("车间").area_cad - area).abs() <= jitter * 200.);
                assert!((find("报警阀间").area_cad - 6000. * 1000.).abs() <= jitter * 200.);
                assert_eq!(find("报警阀间").virtual_bridges_used, 5);
            }
        }
    }

    #[test]
    fn test_door_line_and_column_pocket_split_double_line_rooms() {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4; // mm
        // Outer shell: 6000 x 3000 interior [0..6000] x [0..3000] with 120mm double-line outer wall
        add_poly(&mut doc, &[(0.0, 0.0), (6000.0, 0.0), (6000.0, 3000.0), (0.0, 3000.0)], true, "Wall");
        add_poly(&mut doc, &[(-120.0, -120.0), (6120.0, -120.0), (6120.0, 3120.0), (-120.0, 3120.0)], true, "Wall");
        // Middle partition at x=2960..3040 (80mm thick) with:
        //  - 150mm H-column pocket at top (y=2850..3000)
        //  - 1000mm doorway at bottom (y=0..1000) with ONLY a slanted LINE on layer `door` (NO ARC!)
        add_poly(&mut doc, &[(2960.0, 1000.0), (3040.0, 1000.0), (3040.0, 2850.0), (2960.0, 2850.0)], true, "Wall");
        // Slanted door leaf LINE on layer `door`
        let mut leaf = Line::from_coords(2960.0, 1000.0, 0.0, 2460.0, 134.0, 0.0);
        leaf.common.layer = "door".to_string();
        doc.add_entity(EntityType::Line(leaf)).unwrap();
        // Column lines in top pocket y=2850..3000
        add_poly(&mut doc, &[(2920.0, 2850.0), (3080.0, 2850.0), (3080.0, 3000.0), (2920.0, 3000.0)], true, "Columns");

        doc.add_entity(EntityType::Text(
            Box::new(Text::with_value("左室".to_string(), Vector3::new(1400.0, 1500.0, 0.0)).with_height(200.0)),
        )).unwrap();
        doc.add_entity(EntityType::Text(
            Box::new(Text::with_value("右室".to_string(), Vector3::new(4400.0, 1500.0, 0.0)).with_height(200.0)),
        )).unwrap();

        let rep = extract_virtual_rooms_from_doc(&doc, "split_col.dxf", "Model", false, None).unwrap();
        assert_eq!(rep.virtual_rooms.len(), 2, "rooms={:?}", rep.virtual_rooms);
        let names: Vec<&str> = rep.virtual_rooms.iter().filter_map(|r| r.name.as_deref()).collect();
        assert!(names.contains(&"左室") && names.contains(&"右室"), "names={names:?}");
        for r in &rep.virtual_rooms {
            assert!((r.area_m2.unwrap() - 8.88).abs() < 0.25, "room={:?}", r);
            assert!(!r.source_handles.is_empty(), "evidence source_handles must be populated");
            assert!(!r.source_layers.is_empty(), "evidence source_layers must be populated");
        }
    }

    #[test]
    fn test_room_closure_rules_plus_minus_30_pct_sensitivity_sweep() {
        // Governance requirement (`docs/heuristic_governance.md`):
        // Perturbing every physical threshold by -30% and +30% must show smooth stability
        // with zero cliff-edge drops on both single-line and double-line architectural plans.
        let mut dl_doc = CadDocument::new();
        dl_doc.header.insertion_units = 4;
        add_poly(&mut dl_doc, &[(0.0, 0.0), (6000.0, 0.0), (6000.0, 3000.0), (0.0, 3000.0)], true, "Wall");
        add_poly(&mut dl_doc, &[(-120.0, -120.0), (6120.0, -120.0), (6120.0, 3120.0), (-120.0, 3120.0)], true, "Wall");
        add_poly(&mut dl_doc, &[(2960.0, 1000.0), (3040.0, 1000.0), (3040.0, 2850.0), (2960.0, 2850.0)], true, "Wall");
        let mut leaf = Line::from_coords(2960.0, 1000.0, 0.0, 2460.0, 134.0, 0.0);
        leaf.common.layer = "door".to_string();
        dl_doc.add_entity(EntityType::Line(leaf)).unwrap();
        add_poly(&mut dl_doc, &[(2920.0, 2850.0), (3080.0, 2850.0), (3080.0, 3000.0), (2920.0, 3000.0)], true, "Columns");

        let mut sl_doc = CadDocument::new();
        sl_doc.header.insertion_units = 4;
        for ((x0, y0), (x1, y1)) in [
            ((0.0, 0.0), (2000.0, 0.0)),
            ((2900.0, 0.0), (6000.0, 0.0)),
            ((6000.0, 0.0), (6000.0, 3000.0)),
            ((6000.0, 3000.0), (4000.0, 5000.0)),
            ((4000.0, 5000.0), (0.0, 5000.0)),
            ((0.0, 5000.0), (0.0, 0.0)),
        ] {
            let mut ln = Line::from_coords(x0, y0, 0.0, x1, y1, 0.0);
            ln.common.layer = "A-WALL".to_string();
            sl_doc.add_entity(EntityType::Line(ln)).unwrap();
        }

        let base = cad_plugin_api::RoomClosureRules::default();
        for factor in [0.70_f64, 1.0_f64, 1.30_f64] {
            let mut rules = base.clone();
            rules.wall_min_mm = base.wall_min_mm * factor;
            rules.wall_max_mm = base.wall_max_mm * factor;
            rules.door_min_mm = base.door_min_mm * factor;
            rules.door_max_mm = base.door_max_mm * factor;
            rules.column_pocket_max_mm = base.column_pocket_max_mm * factor;
            rules.drafting_gap_max_mm = base.drafting_gap_max_mm * factor;
            let mut pack = cad_plugin_api::RulePack::default();
            pack.takeoff.room_closure = Some(rules);

            let dl_rep = extract_virtual_rooms_from_doc_with_pack(
                &dl_doc,
                "sweep_dl.dxf",
                "Model",
                false,
                None,
                Some(&pack),
            )
            .expect("dl sweep");
            assert_eq!(
                dl_rep.virtual_rooms.len(),
                2,
                "±30% cliff failure on double-line fixture at factor={factor}: {:?}",
                dl_rep.virtual_rooms
            );
            for r in &dl_rep.virtual_rooms {
                assert!(
                    (r.area_m2.unwrap() - 8.88).abs() < 0.25,
                    "dl factor={factor} area={:?}",
                    r.area_m2
                );
            }

            let sl_rep = extract_virtual_rooms_from_doc_with_pack(
                &sl_doc,
                "sweep_sl.dxf",
                "Model",
                false,
                None,
                Some(&pack),
            )
            .expect("sl sweep");
            assert_eq!(
                sl_rep.virtual_rooms.len(),
                1,
                "±30% cliff failure on single-line fixture at factor={factor}: {:?}",
                sl_rep.virtual_rooms
            );
            assert!(
                (sl_rep.virtual_rooms[0].area_m2.unwrap() - 28.0).abs() < 0.05,
                "sl factor={factor} area={:?}",
                sl_rep.virtual_rooms[0].area_m2
            );
        }
    }

    #[test]
    fn test_corridor_aligned_partitions_not_sliced_and_geo_door_leaf_recovers_without_lexicon() {
        // Pure-geometry regression (0° + 30° rotated + ±30% threshold sweep):
        // 1. A 1400mm central corridor (< g_max=2600mm) flanked by aligned vertical partitions
        //    at x=3960..4040 MUST remain 1 continuous 11.2 m² corridor (never sliced across
        //    the solid corridor walls y=2220..2300 and y=3700..3780).
        // 2. A 900mm doorway into the bottom-left room corroborated ONLY by a 30° slanted
        //    door-leaf LINE on arbitrary non-lexicon layer "XYZ_SWING" (NO ARC, NO "door" name)
        //    must still separate the bottom-left room cleanly.
        let build_plan = |rot_deg: f64, tx: f64, ty: f64| -> CadDocument {
            let mut doc = CadDocument::new();
            doc.header.insertion_units = 4; // mm
            let rad = rot_deg.to_radians();
            let (c, s) = (rad.cos(), rad.sin());
            let xf = |x: f64, y: f64| (x * c - y * s + tx, x * s + y * c + ty);
            let add_ln = |doc: &mut CadDocument, a: (f64, f64), b: (f64, f64), layer: &str| {
                let (ax, ay) = xf(a.0, a.1);
                let (bx, by) = xf(b.0, b.1);
                let mut ln = Line::from_coords(ax, ay, 0.0, bx, by, 0.0);
                ln.common.layer = layer.to_string();
                doc.add_entity(EntityType::Line(ln)).unwrap();
            };
            let add_p = |doc: &mut CadDocument, pts: &[(f64, f64)], closed: bool, layer: &str| {
                let rpts: Vec<(f64, f64)> = pts.iter().map(|&(x, y)| xf(x, y)).collect();
                add_poly(doc, &rpts, closed, layer);
            };
            // Outer 8000x6000 shell with 80mm double-line wall
            add_p(&mut doc, &[(0.0, 0.0), (8000.0, 0.0), (8000.0, 6000.0), (0.0, 6000.0)], true, "Wall");
            add_p(&mut doc, &[(-80.0, -80.0), (8080.0, -80.0), (8080.0, 6080.0), (-80.0, 6080.0)], true, "Wall");
            // Corridor north wall y=3700..3780 (continuous across x=0..8000)
            add_ln(&mut doc, (0.0, 3700.0), (8000.0, 3700.0), "Wall");
            add_ln(&mut doc, (0.0, 3780.0), (8000.0, 3780.0), "Wall");
            // Corridor south wall y=2220..2300 with 900mm doorway [1000..1900] on bottom-left room
            add_ln(&mut doc, (0.0, 2300.0), (1000.0, 2300.0), "Wall");
            add_ln(&mut doc, (1900.0, 2300.0), (8000.0, 2300.0), "Wall");
            add_ln(&mut doc, (0.0, 2220.0), (1000.0, 2220.0), "Wall");
            add_ln(&mut doc, (1900.0, 2220.0), (8000.0, 2220.0), "Wall");
            add_ln(&mut doc, (1000.0, 2220.0), (1000.0, 2300.0), "Wall");
            add_ln(&mut doc, (1900.0, 2220.0), (1900.0, 2300.0), "Wall");
            // Aligned cross-wall partitions ABOVE and BELOW the 1400mm corridor at x=3960..4040.
            // Bottom partition stops at y=1300 (920mm T-junction corner doorway to y=2220)
            // corroborated ONLY by a 30° slanted door-leaf LINE on non-lexicon layer "XYZ_SWING"
            // (NO ARC, NO "door" layer name, NO parallel_match!).
            add_ln(&mut doc, (3960.0, 0.0), (3960.0, 1300.0), "Wall");
            add_ln(&mut doc, (4040.0, 0.0), (4040.0, 1300.0), "Wall");
            add_ln(&mut doc, (3960.0, 1300.0), (4040.0, 1300.0), "Wall");
            add_ln(&mut doc, (3960.0, 1300.0), (3960.0 - 460.0, 1300.0 + 796.7), "XYZ_SWING");
            add_ln(&mut doc, (3960.0, 3780.0), (3960.0, 6000.0), "Wall");
            add_ln(&mut doc, (4040.0, 3780.0), (4040.0, 6000.0), "Wall");

            let (cx, cy) = xf(2000.0, 3000.0);
            doc.add_entity(EntityType::Text(
                Box::new(Text::with_value("CORR".to_string(), Vector3::new(cx, cy, 0.0)).with_height(200.0)),
            ))
            .unwrap();
            doc
        };

        let base = cad_plugin_api::RoomClosureRules::default();
        for &(rot_deg, tx, ty, factor) in &[
            (0.0, 0.0, 0.0, 1.0),
            (30.0, 50_000.0, -30_000.0, 1.0),
            (0.0, 0.0, 0.0, 0.70),
            (0.0, 0.0, 0.0, 1.30),
        ] {
            let doc = build_plan(rot_deg, tx, ty);
            let mut rules = base.clone();
            rules.wall_min_mm = base.wall_min_mm * factor;
            rules.wall_max_mm = base.wall_max_mm * factor;
            rules.door_min_mm = base.door_min_mm * factor;
            rules.door_max_mm = base.door_max_mm * factor;
            let mut pack = cad_plugin_api::RulePack::default();
            pack.takeoff.room_closure = Some(rules);

            let rep = extract_virtual_rooms_from_doc_with_pack(
                &doc,
                "corridor_t.dxf",
                "Model",
                false,
                None,
                Some(&pack),
            )
            .expect("corridor plan");
            assert_eq!(
                rep.virtual_rooms.len(),
                5,
                "rot={rot_deg} factor={factor} expected 5 rooms (1 continuous corridor + 4 side rooms), got {:?}",
                rep.virtual_rooms
                    .iter()
                    .map(|r| (r.id, r.name.as_deref(), r.area_m2))
                    .collect::<Vec<_>>()
            );
            let corr = rep
                .virtual_rooms
                .iter()
                .find(|r| r.name.as_deref() == Some("CORR"))
                .expect("corridor room");
            assert!(
                (corr.area_m2.unwrap() - 11.20).abs() < 0.08,
                "rot={rot_deg} factor={factor} corridor sliced? area={:?}",
                corr.area_m2
            );
        }
    }

    fn make_tarch_entity(
        handle: &str,
        dxf_class: &str,
        kind: TarchEntityKind,
        layer: &str,
    ) -> TarchDecodedEntity {
        TarchDecodedEntity {
            handle: handle.to_string(),
            layer: layer.to_string(),
            ..crate::domains::tarch::empty_tarch_entity(dxf_class, kind, "test")
        }
    }

    fn make_tarch_report(entities: Vec<TarchDecodedEntity>) -> crate::domains::tarch::TarchDecodeReport {
        crate::domains::tarch::TarchDecodeReport {
            total_tarch_entities: entities.len(),
            proxy_graphics_missing: entities.len(),
            decoded_count: entities.len(),
            walls: 0,
            openings: 0,
            columns: 0,
            axes: 0,
            elevations: 0,
            others: entities.len(),
            entities,
            unit_scale: 1.0,
        }
    }

    #[test]
    fn an_elevation_note_keeps_single_line_room_geometry_without_naming_it() {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4;
        for (x0, y0, x1, y1) in [
            (0., 0., 4000., 0.), (4000., 0., 4000., 3000.),
            (4000., 3000., 0., 3000.), (0., 3000., 0., 0.),
        ] {
            doc.add_entity(EntityType::Line(Line::from_coords(x0, y0, 0., x1, y1, 0.))).unwrap();
        }
        let report = |doc: &CadDocument| extract_virtual_rooms_from_doc(doc, "cell.dxf", "Model", false, None).unwrap();
        assert!(report(&doc).virtual_rooms.is_empty());
        let note = "LDH:2.450";
        let text = Text::with_value(note.to_owned(), Vector3::new(1800., 1500., 0.)).with_height(180.);
        doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
        let original = report(&doc).virtual_rooms;
        assert_eq!(original[0].name.as_deref(), Some(note));
        let pack = cad_plugin_api::RulePack::from_toml_str(
            include_str!("../../../examples/room-labels.toml"),
        ).unwrap();
        let rooms = extract_virtual_rooms_from_doc_with_pack(
            &doc, "cell.dxf", "Model", false, None, Some(&pack),
        ).unwrap().virtual_rooms;
        assert_eq!(rooms.len(), 1);
        assert_eq!(rooms[0].area_m2, Some(12.));
        assert_eq!(rooms[0].labels, [note]);
        assert_eq!(rooms[0].name, None);
    }

    #[test]
    fn room_name_keeps_interior_annotations_only_as_labels() {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4;
        let rect = |x0, y0, x1, y1| [(x0, y0), (x1, y0), (x1, y1), (x0, y1)];
        add_poly(&mut doc, &rect(-240., -240., 12240., 3240.), true, "WALL");
        let notes = ["LDH:2.450", "下沉3公分", "蒸烤箱"];
        for ((left, right), note) in [(0., 4000.), (4200., 8000.), (8200., 12000.)].into_iter().zip(notes) {
            add_poly(&mut doc, &rect(left, 0., right, 3000.), true, "WALL");
            let at = Vector3::new((left + right) / 2., 1500., 0.);
            let mut text = Text::with_value(note.to_owned(), at).with_height(200.);
            text.common.layer = "TEXT".into();
            doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
        }
        let pack = cad_plugin_api::RulePack::from_toml_str(
            include_str!("../../../examples/room-labels.toml"),
        ).unwrap();
        let report = extract_virtual_rooms_from_doc_with_pack(
            &doc, "room_notes.dxf", "Model", false, None, Some(&pack),
        ).unwrap();
        assert_eq!(report.virtual_rooms.len(), notes.len());
        for note in notes {
            let room = report.virtual_rooms.iter().find(|room| room.labels == [note]).unwrap();
            assert_eq!(room.name, None, "{note}");
        }
    }

    #[test]
    fn room_label_lines_keep_the_original_annotation_and_area() {
        use acadrust::entities::MText;
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4;
        let rect = |l, b, r, t| [(l, b), (r, b), (r, t), (l, t)];
        add_poly(&mut doc, &rect(0., 0., 6000., 5000.), true, "WALL");
        add_poly(&mut doc, &rect(-200., -200., 6200., 5200.), true, "WALL");
        let note = MText::with_value(
            r"MASTER\PBEDROOM\PHRWD FLOOR", Vector3::new(2000., 3000., 0.),
        ).with_height(250.);
        doc.add_entity(EntityType::MText(Box::new(note))).unwrap();
        let rooms = extract_virtual_rooms_from_doc_with_pack(
            &doc, "labels.dxf", "Model", false, None, None,
        ).unwrap().virtual_rooms;
        assert_eq!(rooms.len(), 1);
        assert_eq!(rooms[0].name.as_deref(), Some("MASTER\nBEDROOM"));
        assert_eq!(rooms[0].labels, ["MASTER\nBEDROOM\nHRWD FLOOR"]);
        assert_eq!(rooms[0].area_m2, Some(30.));
    }

    #[test]
    fn wrapped_room_names_survive_line_selection() {
        use acadrust::entities::MText;
        for (value, name) in [
            (r"CONFERENCE\PROOM", "CONFERENCE\nROOM"),
            (r"MECHANICAL\PROOM\PHRWD FLOOR", "MECHANICAL\nROOM"),
            (r"UTILITY\PROOM", "UTILITY\nROOM"),
        ] {
            let mut doc = CadDocument::new();
            doc.header.insertion_units = 4;
            let rect = |l, b, r, t| [(l, b), (r, b), (r, t), (l, t)];
            add_poly(&mut doc, &rect(0., 0., 6000., 5000.), true, "WALL");
            add_poly(&mut doc, &rect(-200., -200., 6200., 5200.), true, "WALL");
            let note = MText::with_value(value, Vector3::new(2000., 3000., 0.)).with_height(250.);
            doc.add_entity(EntityType::MText(Box::new(note))).unwrap();
            let rooms = extract_virtual_rooms_from_doc_with_pack(
                &doc, "labels.dxf", "Model", false, None, None,
            ).unwrap().virtual_rooms;
            assert_eq!(rooms.len(), 1, "{value}");
            assert_eq!(rooms[0].name.as_deref(), Some(name), "{value}");
        }
    }

    #[test]
    fn multiline_mtext_room_name_preserves_evidence_and_area() {
        for (value, label) in [
            (r"{\fSimSun|b0|i0|c134;主卧室}\P24㎡", "主卧室\n24㎡"),
            (r"主卧室\P面积：24平米\P层高3.0m", "主卧室\n面积：24平米\n层高3.0m"),
        ] {
            let mut doc = CadDocument::new();
            doc.header.insertion_units = 4;
            let border =
                |d: f64| [(-d, -d), (6000. + d, -d), (6000. + d, 4000. + d), (-d, 4000. + d)];
            add_poly(&mut doc, &border(0.), true, "WALL");
            add_poly(&mut doc, &border(240.), true, "WALL");
            // `MText::new` defaults to a 10-unit wrap box, which wraps a 250-high label
            // one glyph per line and hangs it below the room. A drawing's room label is
            // unwrapped, as DXF writes it when group 41 is absent or zero.
            let mut mt = acadrust::entities::MText::with_value(
                value.to_owned(),
                Vector3::new(3000., 2000., 0.),
            ).with_height(250.).with_width(0.);
            mt.common.layer = "TEXT".into();
            doc.add_entity(EntityType::MText(Box::new(mt))).expect("add room label");
            let report = extract_virtual_rooms_from_doc(&doc, "room.dxf", "Model", false, None)
                .expect("extract the synthetic room");
            assert_eq!(report.virtual_rooms.len(), 1, "{value}");
            let room = &report.virtual_rooms[0];
            assert_eq!(room.labels, [label]);
            assert_eq!(room.name.as_deref(), Some("主卧室"), "{value}");
            assert_eq!(room.area_m2, Some(24.), "{value}");
        }
    }

    #[test]
    fn compound_faces_compare_annotations_not_selected_name_lines() {
        let annotation = |text: &str, name_line: Option<&str>| RoomText {
            text: text.to_owned(),
            name_line: name_line.map(Box::from),
            name_score: 100,
            xy: [0., 0.],
        };
        let wood = annotation("BEDROOM\nHRWD FLOOR", Some("BEDROOM"));
        let carpet = annotation("BEDROOM\nCARPET", Some("BEDROOM"));
        let copy = annotation(" BEDROOM\nHRWD FLOOR ", Some("BEDROOM"));
        let note = annotation("NOTE", None);
        assert_eq!(wood.name(), carpet.name());
        assert!(has_competing_annotation(&[(&wood, 100, 1.), (&carpet, 100, 2.)]));
        assert!(!has_competing_annotation(&[(&wood, 100, 1.), (&copy, 100, 2.)]));
        assert!(!has_competing_annotation(&[(&wood, 100, 1.), (&note, -5, 0.5)]));
        assert!(!has_competing_annotation(&[]));
    }

    #[test]
    fn wrapped_qualifiers_keep_neighbouring_rooms_apart() {
        use acadrust::entities::MText;
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4;
        let rect = |x0, y0, x1, y1| [(x0, y0), (x1, y0), (x1, y1), (x0, y1)];
        add_poly(&mut doc, &rect(-240., -240., 8240., 3240.), true, "WALL");
        let names = [r"MASTER\PBEDROOM\PHRWD FLOOR", r"GUEST\PBEDROOM"];
        for ((left, right), value) in [(0., 4000.), (4200., 8000.)].into_iter().zip(names) {
            add_poly(&mut doc, &rect(left, 0., right, 3000.), true, "WALL");
            let at = Vector3::new((left + right) / 2., 1500., 0.);
            let note = MText::with_value(value, at).with_height(200.);
            doc.add_entity(EntityType::MText(Box::new(note))).unwrap();
        }
        let rooms = extract_virtual_rooms_from_doc_with_pack(
            &doc, "bedrooms.dxf", "Model", false, None, None,
        ).unwrap().virtual_rooms;
        assert_eq!(rooms.len(), 2, "rooms={rooms:?}");
        let mut names: Vec<_> = rooms.iter().map(|room| room.name.as_deref()).collect();
        names.sort();
        assert_eq!(names, [Some("GUEST\nBEDROOM"), Some("MASTER\nBEDROOM")]);
    }

    #[test]
    fn long_instructions_do_not_take_the_room_name() {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4;
        let rect = |l, b, r, t| [(l, b), (r, b), (r, t), (l, t)];
        add_poly(&mut doc, &rect(0., 0., 6000., 5000.), true, "WALL");
        add_poly(&mut doc, &rect(-200., -200., 6200., 5200.), true, "WALL");
        for (value, at) in [
            ("OFFICE", Vector3::new(800., 800., 0.)),
            ("PROVIDE GRAB BARS AT EVERY TOILET", Vector3::new(3000., 2500., 0.)),
        ] {
            let text = Text::with_value(value.to_owned(), at).with_height(200.);
            doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
        }
        let rooms = extract_virtual_rooms_from_doc(&doc, "notes.dxf", "Model", false, None)
            .unwrap().virtual_rooms;
        assert_eq!(rooms.len(), 1, "rooms={rooms:?}");
        assert_eq!(rooms[0].name.as_deref(), Some("OFFICE"));
    }

    #[test]
    fn crlf_annotations_name_rooms_with_line_feeds() {
        for (text, name) in [
            ("MASTER\r\nBEDROOM", "MASTER\nBEDROOM"),
            ("CONFERENCE\r\nROOM\r\nHRWD FLOOR", "CONFERENCE\nROOM"),
            ("MASTER\r\nBEDROOM\r\n", "MASTER\nBEDROOM"),
            ("OFFICE\r\n", "OFFICE"),
        ] {
            let room = RoomText::from_label(text, true, None, [0., 0.]);
            assert_eq!(room.name(), name, "{text:?}");
            assert_eq!(room.name_score, 100, "{text:?}");
            assert_eq!(room.text, text.trim());
        }
        assert!(RoomText::from_label("OFFICE", true, None, [0., 0.]).name_line.is_none());
    }

    #[test]
    fn test_room_name_candidate_rejects_table_headers() {
        for bad in ["空间净高度", "房间面积", "卫生间做法", "房间类型", "机房面积"] {
            assert!(is_room_name_candidate(bad) < 0, "expected rejection for {bad}");
        }
        for good in [
            "主卧",
            "卫生间",
            "会议室",
            "会议室1",
            "卫生间(男)",
            "配电间",
            "水泵房",
            "储藏室A",
            "核心筒",
            "仓库",
        ] {
            assert!(is_room_name_candidate(good) > 0, "expected room match for {good}");
        }
    }

    #[test]
    fn test_tarch_space_one_to_one_upgrade_without_double_count() {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4; // mm
        // 4000 x 3000 mm double-line room (12.0 m²)
        add_poly(&mut doc, &[(0.0, 0.0), (4000.0, 0.0), (4000.0, 3000.0), (0.0, 3000.0)], true, "WALL");
        add_poly(&mut doc, &[(-200.0, -200.0), (4200.0, -200.0), (4200.0, 3200.0), (-200.0, 3200.0)], true, "WALL");
        doc.add_entity(EntityType::Text(
            Box::new(Text::with_value("会议室".to_string(), Vector3::new(1900.0, 1500.0, 0.0)).with_height(200.0)),
        ))
        .unwrap();

        let mut sp = make_tarch_entity("SP1", "TCH_SPACE", TarchEntityKind::Other, "PUB_ROOM");
        // Slightly inset verified space polygon (3900 x 2950 = 11.505 m², perim = 13700 mm)
        sp.points = vec![[50.0, 25.0], [3950.0, 25.0], [3950.0, 2975.0], [50.0, 2975.0]];
        sp.center = Some([2000.0, 1500.0]);
        sp.properties.insert("area_m2".to_string(), Some("11.5050".to_string()));
        sp.properties.insert("perimeter_mm".to_string(), Some("13700.00".to_string()));
        let tarch = make_tarch_report(vec![sp]);
        let empty = HashSet::new();
        let rep = extract_rooms_on_layers_with_context(
            &doc,
            "space_1to1.dxf",
            "Model",
            false,
            &RoomExtractContext {
                scene: None,
                axis_grid: None,
                excluded_table_bboxes: &[],
                selected: &empty,
                predecoded_tarch: Some(&tarch),
                pack: None,
                units: MeasureUnits::default(),
            },
        )
        .unwrap();
        assert_eq!(rep.virtual_rooms.len(), 1, "must not double-count TCH_SPACE: {:?}", rep.virtual_rooms);
        let r = &rep.virtual_rooms[0];
        assert_eq!(r.name.as_deref(), Some("会议室"));
        assert!((r.area_m2.unwrap() - 11.505).abs() < 1e-3);
        assert!((r.perimeter_cad - 13700.0).abs() < 0.1);
        assert!(r.source_handles.iter().any(|h| h == "SP1"));
        assert!(r.source_handles.len() >= 2, "must union wall and TCH_SPACE handles: {:?}", r.source_handles);
    }

    #[test]
    fn test_tarch_space_one_to_many_replaces_enclosing_and_emits_unmatched() {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4;
        add_poly(&mut doc, &[(0.0, 0.0), (6000.0, 0.0), (6000.0, 3000.0), (0.0, 3000.0)], true, "WALL");
        add_poly(&mut doc, &[(-200.0, -200.0), (6200.0, -200.0), (6200.0, 3200.0), (-200.0, 3200.0)], true, "WALL");
        doc.add_entity(EntityType::Text(
            Box::new(Text::with_value("左室".to_string(), Vector3::new(1500.0, 1500.0, 0.0)).with_height(200.0)),
        ))
        .unwrap();
        doc.add_entity(EntityType::Text(
            Box::new(Text::with_value("右室".to_string(), Vector3::new(4500.0, 1500.0, 0.0)).with_height(200.0)),
        ))
        .unwrap();
        doc.add_entity(EntityType::Text(
            Box::new(Text::with_value("储藏室".to_string(), Vector3::new(9000.0, 1000.0, 0.0)).with_height(200.0)),
        ))
        .unwrap();

        let make_sp = |h: &str, bb: [f64; 4]| {
            let mut sp = make_tarch_entity(h, "TCH_SPACE", TarchEntityKind::Other, "PUB_ROOM");
            sp.points = vec![[bb[0], bb[1]], [bb[2], bb[1]], [bb[2], bb[3]], [bb[0], bb[3]]];
            sp.center = Some([0.5 * (bb[0] + bb[2]), 0.5 * (bb[1] + bb[3])]);
            let w = bb[2] - bb[0];
            let ht = bb[3] - bb[1];
            sp.properties.insert("area_m2".to_string(), Some(format!("{:.4}", w * ht * 1e-6)));
            sp.properties.insert("perimeter_mm".to_string(), Some(format!("{:.2}", 2.0 * (w + ht))));
            sp
        };
        let tarch = make_tarch_report(vec![
            make_sp("SP_L", [0.0, 0.0, 3000.0, 3000.0]),
            make_sp("SP_R", [3000.0, 0.0, 6000.0, 3000.0]),
            make_sp("SP_S", [8000.0, 0.0, 10000.0, 2000.0]),
        ]);
        let empty = HashSet::new();
        let rep = extract_rooms_on_layers_with_context(
            &doc,
            "space_1ton.dxf",
            "Model",
            false,
            &RoomExtractContext {
                scene: None,
                axis_grid: None,
                excluded_table_bboxes: &[],
                selected: &empty,
                predecoded_tarch: Some(&tarch),
                pack: None,
                units: MeasureUnits::default(),
            },
        )
        .unwrap();
        assert_eq!(rep.virtual_rooms.len(), 3, "rooms={:?}", rep.virtual_rooms);
        let names: Vec<&str> = rep.virtual_rooms.iter().filter_map(|r| r.name.as_deref()).collect();
        assert!(names.contains(&"左室") && names.contains(&"右室") && names.contains(&"储藏室"), "names={names:?}");
        assert!((rep.virtual_rooms_total_area_m2.unwrap() - 22.0).abs() < 0.01);
    }

    fn tarch_test_ctx(selected: &HashSet<String>) -> TarchIngestCtx<'_> {
        TarchIngestCtx {
            selected,
            do_rot: false,
            cos_a: 1.0,
            sin_a: 0.0,
            w_min: 60.0,
            unit_to_mm: 1.0,
            area_to_m2: 1e-6,
            unit_inferred: false,
        }
    }

    #[test]
    fn tarch_window_openings_mark_their_holes_as_windows() {
        // #1359 review: the class or the schedule code says window, never the layer.
        let opening = |h: &str, class: &str, layer: &str, label: Option<&str>, x: f64| {
            let mut op = make_tarch_entity(h, class, TarchEntityKind::Opening, layer);
            op.center = Some([x, 0.0]);
            op.width = Some(1500.0);
            op.rotation_deg = Some(0.0);
            op.label = label.map(str::to_owned);
            op
        };
        let tarch = make_tarch_report(vec![
            opening("W1", "TCH_WINDOW", "WALL", None, 0.0),
            opening("W2", "TCH_OPENING", "DOOR", Some("C1515"), 10000.0),
            opening("W3", "TCH_OPENING", "A-OPEN", Some("TC1518"), 20000.0),
            opening("D1", "TCH_OPENING", "WINDOW", Some("M1021"), 30000.0),
            opening("D2", "TCH_DOOR", "WINDOW", Some("C1515"), 40000.0),
            opening("G1", "TCH_OPENING", "WINDOW", None, 50000.0),
        ]);
        let empty = HashSet::new();
        let (mut all_segs, mut hints, mut spaces, mut sheets, mut windows) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut door_layers = HashSet::new();
        collect_tarch_entities(
            &tarch,
            &tarch_test_ctx(&empty),
            &mut TarchIngestSink {
                all_segs: &mut all_segs,
                opening_hints: &mut hints,
                tarch_spaces: &mut spaces,
                sheet_table_bboxes: &mut sheets,
                window_spans: &mut windows,
                door_layers: &mut door_layers,
            },
        );
        assert_eq!(hints.len(), 6, "every opening still cuts its wall");
        // The TArch doors put a door on `WINDOW`; the unlabelled generic opening does not.
        assert_eq!(door_layers, HashSet::from(["window".to_string()]));
        let xs: Vec<f64> = windows.iter().map(|s: &[f64; 4]| 0.5 * (s[0] + s[2])).collect();
        assert_eq!(xs, [0.0, 10000.0, 20000.0]);
        assert_eq!(windows[0], [-750.0, 0.0, 750.0, 0.0]);

        // End to end: the window's bridges no longer come back as a door.
        let bridges = [([-750.0, 0.0], [750.0, 0.0]), ([750.0, 200.0], [-750.0, 200.0])];
        assert!(collect_door_openings(&[], &bridges, &door_ctx_mm(windows)).is_empty());
    }

    #[test]
    fn test_curved_tarch_wall_points_ingested_opening_seg_and_sheet_bbox() {
        let mut cw = make_tarch_entity("CW1", "TCH_WALL", TarchEntityKind::Wall, "WALL");
        cw.points = vec![
            [1000.0, 0.0],
            [707.1, 707.1],
            [0.0, 1000.0],
            [0.0, 800.0],
            [565.7, 565.7],
            [800.0, 0.0],
        ];
        cw.properties.insert("sweep_angle_rad".to_string(), Some("1.570796".to_string()));
        let mut op = make_tarch_entity("OP1", "TCH_OPENING", TarchEntityKind::Opening, "DOOR");
        op.center = Some([2000.0, 0.0]);
        op.width = Some(900.0);
        op.rotation_deg = Some(0.0);
        let mut sheet = make_tarch_entity("SH1", "TCH_SHEET", TarchEntityKind::Other, "TABLE");
        sheet.points = vec![[10000.0, 0.0], [15000.0, 4000.0]];

        let tarch = make_tarch_report(vec![cw, op, sheet]);
        let empty = HashSet::new();
        let mut all_segs = Vec::new();
        let mut opening_hints = Vec::new();
        let mut tarch_spaces = Vec::new();
        let mut sheet_table_bboxes = Vec::new();
        let mut window_spans = Vec::new();
        let mut door_layers = HashSet::new();
        collect_tarch_entities(
            &tarch,
            &tarch_test_ctx(&empty),
            &mut TarchIngestSink {
                all_segs: &mut all_segs,
                opening_hints: &mut opening_hints,
                tarch_spaces: &mut tarch_spaces,
                sheet_table_bboxes: &mut sheet_table_bboxes,
                window_spans: &mut window_spans,
                door_layers: &mut door_layers,
            },
        );
        assert!(window_spans.is_empty(), "an unlabelled TCH_OPENING is no window");
        assert!(door_layers.is_empty(), "nor a door");
        assert_eq!(all_segs.len(), 6, "curved TCH_WALL must ingest all 6 closed edges");
        assert!(all_segs.iter().all(|s| s.curved_wall && s.is_wall_layer));
        assert_eq!(opening_hints.len(), 1);
        let seg = opening_hints[0].seg.expect("opening seg must be populated");
        assert!((seg.0[0] - 1550.0).abs() < 1e-6 && (seg.1[0] - 2450.0).abs() < 1e-6);
        assert_eq!(sheet_table_bboxes, vec![[10000.0, 0.0, 15000.0, 4000.0]]);
    }

    #[test]
    fn island_cull_preserves_edge_crossings_and_excludes_only_proven_child_interiors() {
        let corners = [
            [0., 0.], [30., 0.], [30., 30.], [25., 30.],
            [25., 5.], [5., 5.], [5., 30.], [0., 30.],
        ];
        let mut face = Vec::new();
        for (&a, &b) in corners.iter().zip(corners.iter().cycle().skip(1)) {
            for i in 0..50 {
                let t = i as f64 / 50.;
                face.push([a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1])]);
            }
        }
        assert_eq!(face.len(), 400);
        for i in 0..300 {
            let x = 6. + (i % 15) as f64;
            let y = 6. + (i / 15) as f64;
            assert!(island_outside_net_room(&face, &[], [x, y], [x, y, x + 0.5, y + 0.5]));
        }
        let child = [[1., 8.], [4., 8.], [4., 14.], [1., 14.]];
        assert!(island_outside_net_room(&face, &[&child], [2., 9.], [2., 9., 3., 10.]));
        assert!(!island_outside_net_room(&face, &[&child], [2., 9.], [2., 9., 6., 10.]));
        // No vertex of either rectangle lies inside the other.
        let strip = [[0., 0.], [5., 0.], [5., 20.], [0., 20.]];
        assert!(!island_outside_net_room(&strip, &[], [-1., 9.], [-1., 9., 6., 10.]));
    }

    #[test]
    fn exterior_columns_in_corridor_notch_do_not_consume_overlay_budget() {
        fn extract(with_columns: bool) -> VirtualRoomsReport {
            let mut doc = CadDocument::new();
            doc.header.insertion_units = 4;
            for d in [0., 200.] {
                let u = [
                    (-d, -d), (30000. + d, -d), (30000. + d, 30000. + d),
                    (25000. - d, 30000. + d), (25000. - d, 5000. + d),
                    (5000. + d, 5000. + d), (5000. + d, 30000. + d), (-d, 30000. + d),
                ];
                add_poly(&mut doc, &u, true, "WALL");
            }
            if with_columns {
                for i in 0..300 {
                    let x = 6000. + (i % 15) as f64 * 1200.;
                    let y = 6000. + (i / 15) as f64 * 1100.;
                    let column = [(x, y), (x + 600., y), (x + 600., y + 600.), (x, y + 600.)];
                    add_poly(&mut doc, &column, true, "S-COLUMN");
                }
            }
            let budget = AecRoomsBudget { max_overlay_work: 120, ..Default::default() };
            extract_virtual_rooms_from_doc_with_budget(&doc, "corridor.dxf", "Model", false, budget)
                .unwrap()
        }
        let reference = extract(false);
        let crowded = extract(true);
        assert!(!reference.virtual_rooms.is_empty());
        assert!(!crowded.degradation.degraded, "{:?}", crowded.degradation);
        assert_eq!(crowded.virtual_rooms.len(), reference.virtual_rooms.len());
        for (a, b) in crowded.virtual_rooms.iter().zip(&reference.virtual_rooms) {
            assert_eq!(a.area_cad, b.area_cad);
            assert_eq!(a.subtracted_islands, b.subtracted_islands);
        }
    }

    #[test]
    fn island_cull_keeps_boundary_contacts_at_large_offsets() {
        for offset in [0., 1e9] {
            let s = |x: f64, y: f64| [offset + x, offset + y];
            let b = |x0: f64, y0: f64, x1: f64, y1: f64| [offset + x0, offset + y0, offset + x1, offset + y1];
            let face = [s(0., 0.), s(10., 0.), s(10., 10.), s(0., 10.)];
            // Strictly outside: culled.
            assert!(island_outside_net_room(&face, &[], s(11., 5.), b(11., 5., 12., 6.)));
            // A vertex on the face edge, or a bbox touching only a face corner, is a contact the
            // overlay must decide.
            assert!(!island_outside_net_room(&face, &[], s(10., 5.), b(10., 5., 11., 6.)));
            assert!(!island_outside_net_room(&face, &[], s(10.5, 10.5), b(10., 10., 11., 11.)));
            // Child interior is proven only while the bbox stays clear of the child boundary.
            let child = [s(2., 2.), s(6., 2.), s(6., 6.), s(2., 6.)];
            assert!(island_outside_net_room(&face, &[&child], s(3., 3.), b(3., 3., 4., 4.)));
            assert!(!island_outside_net_room(&face, &[&child], s(3., 3.), b(3., 3., 6., 4.)));
            assert!(!island_outside_net_room(&face, &[&child], s(7., 7.), b(7., 7., 8., 8.)));
        }
    }

    #[test]
    fn exterior_curved_columns_in_corridor_notch_do_not_consume_overlay_budget() {
        fn extract(with_columns: bool) -> VirtualRoomsReport {
            use acadrust::entities::Circle;
            let mut doc = CadDocument::new();
            doc.header.insertion_units = 4;
            for d in [0., 200.] {
                let u = [
                    (-d, -d), (30000. + d, -d), (30000. + d, 30000. + d),
                    (25000. - d, 30000. + d), (25000. - d, 5000. + d),
                    (5000. + d, 5000. + d), (5000. + d, 30000. + d), (-d, 30000. + d),
                ];
                add_poly(&mut doc, &u, true, "WALL");
            }
            // Control: an interior CIRCLE column in the corridor's left leg is still subtracted.
            let mut inner = Circle::from_coords(2500., 15000., 0., 300.);
            inner.common.layer = "S-COLUMN".into();
            doc.add_entity(EntityType::Circle(inner)).unwrap();
            if with_columns {
                // Closed CIRCLE columns enter as sampled scene rings, far denser than a square.
                for i in 0..300 {
                    let x = 6300. + (i % 15) as f64 * 1200.;
                    let y = 6300. + (i / 15) as f64 * 1100.;
                    let mut column = Circle::from_coords(x, y, 0., 300.);
                    column.common.layer = "S-COLUMN".into();
                    doc.add_entity(EntityType::Circle(column)).unwrap();
                }
            }
            // Covers the control's final overlay (1 + clips + vertices / 4) for any ring under
            // ~2,000 samples, yet charging the 300 exterior rings (each at least 3 + 1 vertex
            // unit) would exceed it.
            let budget = AecRoomsBudget { max_overlay_work: 600, ..Default::default() };
            extract_virtual_rooms_from_doc_with_budget(&doc, "corridor.dxf", "Model", false, budget)
                .unwrap()
        }
        let reference = extract(false);
        let crowded = extract(true);
        assert!(!reference.virtual_rooms.is_empty());
        assert_eq!(reference.virtual_rooms.iter().map(|r| r.subtracted_islands).sum::<usize>(), 1);
        assert!(!crowded.degradation.degraded, "{:?}", crowded.degradation);
        assert_eq!(crowded.virtual_rooms.len(), reference.virtual_rooms.len());
        for (a, b) in crowded.virtual_rooms.iter().zip(&reference.virtual_rooms) {
            assert_eq!(a.area_cad, b.area_cad);
            assert_eq!(a.subtracted_islands, b.subtracted_islands);
        }
    }

    /// 10 m × 8 m room (200 mm double-line wall) at drawing scale `u` units/mm shifted by `off`,
    /// with 600 mm square columns given by their lower-left corner in mm (issue #1048).
    fn wall_column_room(u: f64, insunits: i16, off: f64, cols: &[(f64, f64)]) -> VirtualRoomsReport {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = insunits;
        let p = |x: f64, y: f64| (x * u + off, y * u + off);
        let rect = |x0: f64, y0: f64, x1: f64, y1: f64| [p(x0, y0), p(x1, y0), p(x1, y1), p(x0, y1)];
        add_poly(&mut doc, &rect(0.0, 0.0, 10000.0, 8000.0), true, "WALL");
        add_poly(&mut doc, &rect(-200.0, -200.0, 10200.0, 8200.0), true, "WALL");
        for &(x0, y0) in cols {
            add_poly(&mut doc, &rect(x0, y0, x0 + 600.0, y0 + 600.0), true, "S-COLUMN");
        }
        let (tx, ty) = p(5000.0, 6000.0);
        doc.add_entity(EntityType::Text(
            Box::new(Text::with_value("办公区".to_string(), Vector3::new(tx, ty, 0.0)).with_height(250.0 * u)),
        ))
        .unwrap();
        extract_virtual_rooms_from_doc(&doc, "wall_column.dxf", "Model", false, None).unwrap()
    }

    fn ring_area(pts: &[[f64; 2]]) -> f64 {
        poly_signed_area(pts).abs()
    }

    fn assert_holes_conserve_area(r: &VirtualRoom) {
        let holes: f64 = r.holes.iter().map(|h| ring_area(h)).sum();
        let tol = 1e-6 * r.gross_area_cad.max(1.0) + 0.05;
        assert!(
            (ring_area(&r.vertices) - holes - r.area_cad).abs() <= tol,
            "vertices - holes must equal area_cad: {r:?}"
        );
        for h in &r.holes {
            for q in h {
                assert!(
                    point_in_poly(*q, &r.vertices) || r.vertices.windows(2).any(|w| {
                        crate::domains::aec_rooms_bridges::dist_pt_seg(*q, w[0], w[1]) <= tol
                    }) || crate::domains::aec_rooms_bridges::dist_pt_seg(
                        *q,
                        r.vertices[r.vertices.len() - 1],
                        r.vertices[0],
                    ) <= tol,
                    "hole vertex {q:?} escapes the room ring: {r:?}"
                );
            }
        }
    }

    /// The subtracted islands stay the unmodified source rings in the room's area evidence, so
    /// lineage can verify every owner against its scene row; only the canonical difference
    /// confines a wall-embedded column to the room (`owners` counts coincident source rows).
    fn assert_island_evidence(r: &VirtualRoom, islands: usize, owners: usize, column_area: f64) {
        let ev = r.area_evidence.as_deref().expect("room area evidence");
        assert_eq!(ev.islands.len(), islands, "{r:?}");
        assert_eq!(ev.island_sources.len(), islands, "{r:?}");
        for ring in &ev.islands {
            assert_eq!(ring.len(), 4, "island must be the source rectangle: {ring:?}");
            let local: Vec<[f64; 2]> =
                ring.iter().map(|p| [p[0] - ring[0][0], p[1] - ring[0][1]]).collect();
            assert!((ring_area(&local) - column_area).abs() <= 1e-9 * column_area, "{ring:?}");
        }
        assert_eq!(ev.verify_island_inputs().unwrap(), owners, "{r:?}");
        let (_, replay_area) = ev.replay_metrics();
        assert!((replay_area - r.area_cad).abs() <= 1e-6 * r.gross_area_cad.max(1.0) + 0.05, "{r:?}");
    }

    #[test]
    fn wall_embedded_straddling_and_corner_columns_subtract_only_interior_part() {
        // (column lower-left in mm, expected net m², expected subtracted islands, canonical holes)
        // A column that touches or crosses the room ring notches the exterior of the canonical
        // net polygon; only a column wholly inside the room opens a hole.
        let cases: [(&[(f64, f64)], f64, usize, usize); 9] = [
            (&[], 80.0, 0, 0),
            (&[(1000.0, 3000.0)], 79.64, 1, 1),    // free-standing interior column (control)
            (&[(0.0, 3000.0)], 79.64, 1, 0),       // flush with the inner wall face
            (&[(-50.0, 3000.0)], 79.67, 1, 0),     // 50 mm embedded in the wall
            (&[(-300.0, 3000.0)], 79.82, 1, 0),    // centred on the wall face, centroid on boundary
            (&[(-450.0, 3000.0)], 79.91, 1, 0),    // centroid inside the wall thickness
            (&[(-300.0, -300.0)], 79.91, 1, 0),    // corner column, centroid in the wall corner
            (&[(-595.0, 3000.0)], 80.0, 0, 0),     // 5 mm drafting overlap < snap tolerance
            (&[(-800.0, 3000.0)], 80.0, 0, 0),     // outside the building, touching nothing
        ];
        for (u, insunits, off) in [(1.0, 4i16, 0.0), (0.001, 6i16, 0.0), (1.0, 4i16, 5.0e8), (0.001, 6i16, 2.0e5)] {
            for (cols, want, n, holes) in cases {
                let rep = wall_column_room(u, insunits, off, cols);
                let ctx = format!("u={u} off={off} cols={cols:?}");
                assert_eq!(rep.virtual_rooms.len(), 1, "{ctx}: {:?}", rep.virtual_rooms);
                let r = &rep.virtual_rooms[0];
                assert_eq!(r.name.as_deref(), Some("办公区"), "{ctx}");
                assert!((r.area_m2.unwrap() - want).abs() < 0.005, "{ctx}: room={r:?}");
                assert_eq!(r.subtracted_islands, n, "{ctx}");
                assert_eq!(r.net_polygons.len(), 1, "{ctx}");
                assert_eq!(r.holes.len(), holes, "{ctx}");
                assert!(!rep.degradation.degraded, "{ctx}: {:?}", rep.degradation);
                assert_holes_conserve_area(r);
                assert_island_evidence(r, n, n, 360_000.0 * u * u);
                // Gross follows the notched exterior and keeps only enclosed holes filled.
                let want_gross = want + if holes == 0 { 0.0 } else { 0.36 };
                let gross_m2 = r.gross_area_cad / (1.0e6 * u * u);
                assert!((gross_m2 - want_gross).abs() < 0.005, "{ctx}: gross={gross_m2} room={r:?}");
                if holes == 0 {
                    assert_eq!(r.gross_area_cad, r.area_cad, "{ctx}");
                }
                assert!(r.validate_geometry_contract(), "{ctx}: {r:?}");
            }
        }
    }

    #[test]
    fn geometry_contract_rejects_gross_area_detached_from_canonical_exteriors() {
        // A freestanding column (hole) and a column centred on the west wall face (notch).
        let rep = wall_column_room(1.0, 4, 0.0, &[(1000.0, 3000.0), (-300.0, 5000.0)]);
        assert_eq!(rep.virtual_rooms.len(), 1, "{:?}", rep.virtual_rooms);
        let mut room = rep.virtual_rooms[0].clone();
        assert_eq!(room.holes.len(), 1, "{room:?}");
        assert!((room.gross_area_cad - (80_000_000.0 - 300.0 * 600.0)).abs() < 0.01, "{room:?}");
        assert!((room.gross_area_cad - room.area_cad - 600.0 * 600.0).abs() < 0.01, "{room:?}");
        assert!(room.validate_geometry_contract(), "{room:?}");
        // The pre-clip candidate face, and the net area, are both detached from the exteriors.
        for stale in [80_000_000.0, room.area_cad] {
            room.gross_area_cad = stale;
            assert!(!room.validate_geometry_contract(), "gross={stale} must be rejected");
        }
    }

    #[test]
    fn door_swing_on_wall_layer_does_not_cut_room_area() {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4;
        add_poly(
            &mut doc,
            &[
                (1500.0, 0.0),
                (0.0, 0.0),
                (0.0, 3000.0),
                (4000.0, 3000.0),
                (4000.0, 0.0),
                (2400.0, 0.0),
            ],
            false,
            "WALL",
        );
        add_poly(
            &mut doc,
            &[
                (1500.0, -200.0),
                (-200.0, -200.0),
                (-200.0, 3200.0),
                (4200.0, 3200.0),
                (4200.0, -200.0),
                (2400.0, -200.0),
            ],
            false,
            "WALL",
        );
        for x in [1500.0, 2400.0] {
            let mut jamb = Line::from_coords(x, -200.0, 0.0, x, 0.0, 0.0);
            jamb.common.layer = "WALL".to_string();
            doc.add_entity(EntityType::Line(jamb)).unwrap();
        }
        // Door leaf + 90-deg swing arc drawn on the wall layer (leaked into boundary candidates).
        let mut leaf = Line::from_coords(1500.0, 0.0, 0.0, 1500.0, 900.0, 0.0);
        leaf.common.layer = "WALL".to_string();
        doc.add_entity(EntityType::Line(leaf)).unwrap();
        let mut arc = Arc::new();
        arc.common.layer = "WALL".to_string();
        arc.center = Vector3::new(1500.0, 0.0, 0.0);
        arc.radius = 900.0;
        arc.start_angle = 0.0;
        arc.end_angle = std::f64::consts::FRAC_PI_2;
        doc.add_entity(EntityType::Arc(arc)).unwrap();
        doc.add_entity(EntityType::Text(
            Box::new(Text::with_value("主卧".to_string(), Vector3::new(1800.0, 1500.0, 0.0))
                .with_height(180.0)),
        ))
        .unwrap();

        let rep = extract_virtual_rooms_from_doc(&doc, "door_swing_wall.dxf", "Model", false, None)
            .unwrap();
        assert_eq!(rep.virtual_rooms.len(), 1, "rooms={:?}", rep.virtual_rooms);
        let area = rep.virtual_rooms[0].area_m2.unwrap();
        assert!((area - 12.0).abs() < 0.05, "door swing cut room area: {area}");
        // Door swing diagnostics must remain intact even though its geometry is pruned.
        assert!(
            rep.door_openings
                .iter()
                .any(|d| (d.clear_width_mm - 900.0).abs() < 1.0),
            "door_openings={:?}",
            rep.door_openings
        );
    }

    #[test]
    fn genuine_curved_wall_is_not_pruned_as_door_swing() {
        let arc = DoorArc {
            center: [0.0, 0.0],
            radius: 900.0,
            start_pt: [900.0, 0.0],
            end_pt: [0.0, 900.0],
        };
        let mut all_segs = vec![RawSeg {
            scene_row: None,
            a: [900.0, 0.0],
            b: [879.0, 135.0],
            layer: "WALL".into(),
            handle_hex: "1".into(),
            lineweight_mm: None,
            in_small_repeated_block: false,
            is_wall_layer: true,
            from_line: false,
            curved_wall: true,
        }];
        let mut geo_leaf_cands = Vec::new();
        let rules = cad_plugin_api::RoomClosureRules::default();
        let removed = prune_door_swing_geometry(&mut DoorSwingPruneOpts {
            all_segs: &mut all_segs,
            geo_leaf_cands: &mut geo_leaf_cands,
            door_arcs: &[],
            wall_arc_candidates: &[arc.clone()],
            rules: &rules,
            w_min: 60.0,
            mm_to_unit: 0.001,
        });
        assert_eq!(removed, 0, "curved wall without a door leaf must survive");
        assert_eq!(all_segs.len(), 1);

        // With a matching door leaf, both the arc sample and the leaf are pruned.
        all_segs.push(RawSeg {
            scene_row: None,
            a: [0.0, 0.0],
            b: [0.0, 900.0],
            layer: "WALL".into(),
            handle_hex: "2".into(),
            lineweight_mm: None,
            in_small_repeated_block: false,
            is_wall_layer: true,
            from_line: true,
            curved_wall: false,
        });
        let removed = prune_door_swing_geometry(&mut DoorSwingPruneOpts {
            all_segs: &mut all_segs,
            geo_leaf_cands: &mut geo_leaf_cands,
            door_arcs: &[],
            wall_arc_candidates: &[arc],
            rules: &rules,
            w_min: 60.0,
            mm_to_unit: 0.001,
        });
        assert_eq!(removed, 2, "arc sample + door leaf should both be removed");
        assert!(all_segs.is_empty());
    }

    #[test]
    fn door_arc_prunes_leaf_and_honors_rule_toggle() {
        let da = DoorArc {
            center: [1500.0, 0.0],
            radius: 900.0,
            start_pt: [2400.0, 0.0],
            end_pt: [1500.0, 900.0],
        };
        let seg = |a: [f64; 2], b: [f64; 2], from_line: bool| RawSeg {
            scene_row: None,
            a,
            b,
            layer: "0".into(),
            handle_hex: "3".into(),
            lineweight_mm: None,
            in_small_repeated_block: false,
            is_wall_layer: false,
            from_line,
            curved_wall: false,
        };
        let mut all_segs = vec![seg([1500.0, 0.0], [1500.0, 900.0], true), seg([0.0, 0.0], [1400.0, 0.0], true)];
        let mut geo_leaf_cands = vec![([1500.0, 0.0], [1500.0, 900.0], "0".into())];
        let rules = cad_plugin_api::RoomClosureRules::default();
        let removed = prune_door_swing_geometry(&mut DoorSwingPruneOpts {
            all_segs: &mut all_segs,
            geo_leaf_cands: &mut geo_leaf_cands,
            door_arcs: &[da.clone()],
            wall_arc_candidates: &[],
            rules: &rules,
            w_min: 60.0,
            mm_to_unit: 0.001,
        });
        assert_eq!(removed, 1, "only the door leaf should be pruned");
        assert_eq!(all_segs.len(), 1);
        assert!(geo_leaf_cands.is_empty());

        let mut off = rules.clone();
        off.ignore_door_swings = false;
        let mut all_segs_off = vec![seg([1500.0, 0.0], [1500.0, 900.0], true)];
        let mut geo_off = vec![([1500.0, 0.0], [1500.0, 900.0], "0".into())];
        let removed_off = prune_door_swing_geometry(&mut DoorSwingPruneOpts {
            all_segs: &mut all_segs_off,
            geo_leaf_cands: &mut geo_off,
            door_arcs: &[da],
            wall_arc_candidates: &[],
            rules: &off,
            w_min: 60.0,
            mm_to_unit: 0.001,
        });
        assert_eq!(removed_off, 0);
        assert_eq!(all_segs_off.len(), 1);
        assert_eq!(geo_off.len(), 1);
    }

    fn swing_samples(center: [f64; 2], r: f64, a0: f64, sweep: f64, n: usize) -> Vec<RawSeg> {
        let pt = |t: f64| [center[0] + r * t.cos(), center[1] + r * t.sin()];
        (0..n)
            .map(|k| RawSeg {
                scene_row: None,
                a: pt(a0 + sweep * k as f64 / n as f64),
                b: pt(a0 + sweep * (k + 1) as f64 / n as f64),
                layer: "WALL".into(),
                handle_hex: "A".into(),
                lineweight_mm: None,
                in_small_repeated_block: false,
                is_wall_layer: true,
                from_line: false,
                curved_wall: true,
            })
            .collect()
    }

    fn wall_line(a: [f64; 2], b: [f64; 2]) -> RawSeg {
        RawSeg {
            scene_row: None,
            a,
            b,
            layer: "WALL".into(),
            handle_hex: "L".into(),
            lineweight_mm: None,
            in_small_repeated_block: false,
            is_wall_layer: true,
            from_line: true,
            curved_wall: false,
        }
    }

    #[test]
    fn corner_pier_requires_a_return_ending_at_both_faces() {
        let left = wall_line([0., 0.], [0., 120.]);
        let right = wall_line([200., 120.], [200., 0.]);
        let support = wall_line([-6000., 0.], [6000., 0.]);
        let cap = wall_line([0., 120.], [200., 120.]);
        let full_wall = wall_line([-6000., 120.], [6000., 120.]);
        let overhang = wall_line([0., 120.], [210., 120.]);
        let check = |candidate: &RawSeg| {
            is_capped_corner_pier([&left, &right], [candidate, &support], 450., 3.)
        };
        assert!(check(&cap));
        assert!(!check(&full_wall));
        assert!(!check(&overhang));
    }

    #[test]
    fn door_swing_prune_covers_arc_extremes_beyond_endpoint_box() {
        // 180-deg swing and a 90-deg swing in a 45-deg rotated plan: their apex samples lie far
        // outside the center/endpoint box, so every sample must still be pruned once confirmed.
        let rules = cad_plugin_api::RoomClosureRules::default();
        let q = std::f64::consts::FRAC_PI_4;
        for (a0, sweep) in [(0.0, std::f64::consts::PI), (q, 2.0 * q)] {
            let (c, r) = ([1500.0, 0.0], 900.0);
            let end = [c[0] + r * (a0 + sweep).cos(), c[1] + r * (a0 + sweep).sin()];
            let da = DoorArc { center: c, radius: r, start_pt: [c[0] + r * a0.cos(), c[1] + r * a0.sin()], end_pt: end };
            let mut all_segs = swing_samples(c, r, a0, sweep, 47);
            let n_samples = all_segs.len();
            all_segs.push(wall_line(c, end));
            all_segs.push(wall_line([0.0, -200.0], [4000.0, -200.0]));
            let removed = prune_door_swing_geometry(&mut DoorSwingPruneOpts {
                all_segs: &mut all_segs,
                geo_leaf_cands: &mut Vec::new(),
                door_arcs: &[],
                wall_arc_candidates: &[da],
                rules: &rules,
                w_min: 60.0,
                mm_to_unit: 1.0,
            });
            assert_eq!(removed, n_samples + 1, "a0={a0} sweep={sweep}: samples + leaf must go");
            assert_eq!(all_segs.len(), 1, "the unrelated wall line must survive");
            assert!(!all_segs[0].curved_wall && (all_segs[0].a[1] + 200.0).abs() < 1e-9);
        }
    }

    #[test]
    fn wall_layer_swing_confirmation_is_per_arc() {
        // Two wall-layer arcs, only the second has a door leaf: only its samples are pruned.
        let rules = cad_plugin_api::RoomClosureRules::default();
        let half = std::f64::consts::FRAC_PI_2;
        let curved = DoorArc { center: [0.0, 0.0], radius: 900.0, start_pt: [900.0, 0.0], end_pt: [0.0, 900.0] };
        let door = DoorArc { center: [5000.0, 0.0], radius: 900.0, start_pt: [5900.0, 0.0], end_pt: [5000.0, 900.0] };
        let mut all_segs = swing_samples(curved.center, 900.0, 0.0, half, 12);
        all_segs.extend(swing_samples(door.center, 900.0, 0.0, half, 12));
        all_segs.push(wall_line([5000.0, 0.0], [5000.0, 900.0]));
        let removed = prune_door_swing_geometry(&mut DoorSwingPruneOpts {
            all_segs: &mut all_segs,
            geo_leaf_cands: &mut Vec::new(),
            door_arcs: &[],
            wall_arc_candidates: &[curved, door],
            rules: &rules,
            w_min: 60.0,
            mm_to_unit: 1.0,
        });
        assert_eq!(removed, 13);
        assert_eq!(all_segs.len(), 12);
        assert!(all_segs.iter().all(|s| s.curved_wall && s.a[0] < 1000.0 && s.b[0] < 1000.0));
    }

    #[test]
    fn half_turn_door_swing_on_wall_layer_keeps_one_room() {
        // Main before this fix split the room into 10.729 m2 + 1.271 m2 along the 180-deg swing.
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4;
        add_poly(&mut doc, &[(1500.0, 0.0), (0.0, 0.0), (0.0, 3000.0), (4000.0, 3000.0), (4000.0, 0.0), (2400.0, 0.0)], false, "WALL");
        add_poly(&mut doc, &[(1500.0, -200.0), (-200.0, -200.0), (-200.0, 3200.0), (4200.0, 3200.0), (4200.0, -200.0), (2400.0, -200.0)], false, "WALL");
        for (x0, y0, x1, y1) in [(1500.0, -200.0, 1500.0, 0.0), (2400.0, -200.0, 2400.0, 0.0), (1500.0, 0.0, 600.0, 0.0)] {
            let mut ln = Line::from_coords(x0, y0, 0.0, x1, y1, 0.0);
            ln.common.layer = "WALL".to_string();
            doc.add_entity(EntityType::Line(ln)).unwrap();
        }
        let mut arc = Arc::new();
        arc.common.layer = "WALL".to_string();
        arc.center = Vector3::new(1500.0, 0.0, 0.0);
        arc.radius = 900.0;
        arc.start_angle = 0.0;
        arc.end_angle = std::f64::consts::PI;
        doc.add_entity(EntityType::Arc(arc)).unwrap();
        doc.add_entity(EntityType::Text(
            Box::new(Text::with_value("主卧".to_string(), Vector3::new(1800.0, 1500.0, 0.0)).with_height(180.0)),
        ))
        .unwrap();
        let rep = extract_virtual_rooms_from_doc(&doc, "door_swing_180.dxf", "Model", false, None).unwrap();
        assert_eq!(rep.virtual_rooms.len(), 1, "rooms={:?}", rep.virtual_rooms);
        let area = rep.virtual_rooms[0].area_m2.unwrap();
        assert!((area - 12.0).abs() < 0.05, "180-deg swing cut room area: {area}");
    }

    #[test]
    fn sliding_wall_column_net_area_is_continuous_and_dedupes_duplicates() {
        // Sliding a column from flush into the wall must shrink the deduction monotonically
        // instead of jumping back to the gross area once it crosses the wall face.
        let mut prev = 0.0_f64;
        for x0 in [0.0, -25.0, -100.0, -200.0, -300.0, -400.0, -500.0, -570.0] {
            let r = &wall_column_room(1.0, 4, 0.0, &[(x0, 3000.0)]).virtual_rooms[0];
            let want = 80.0 - (600.0 + x0) * 600.0 * 1e-6;
            assert!((r.area_m2.unwrap() - want).abs() < 0.005, "x0={x0}: {r:?}");
            assert!(r.area_m2.unwrap() >= prev - 1e-9, "x0={x0}: non-monotone");
            prev = r.area_m2.unwrap();
        }
        // Two embedded columns plus an exact duplicate of one: two islands, no double count.
        let r = &wall_column_room(1.0, 4, 0.0, &[(-50.0, 3000.0), (-50.0, 3000.0), (9700.0, 7700.0)])
            .virtual_rooms[0];
        assert_eq!(r.subtracted_islands, 2, "{r:?}");
        assert!((r.area_m2.unwrap() - (80.0 - 0.33 - 0.09)).abs() < 0.005, "{r:?}");
        assert_holes_conserve_area(r);
        // The duplicate shares one ring and keeps both source rows as verified owners.
        assert_island_evidence(r, 2, 3, 360_000.0);
    }

    /// Small double-line-wall room `w x h` mm (200 mm wall) at `u` units/mm shifted by `off`,
    /// with closed obstacle rings given in mm on `layer` (issue #1249).
    fn small_room_with_islands(
        u: f64,
        insunits: i16,
        off: f64,
        (w, h): (f64, f64),
        islands: &[(&str, [f64; 4])],
    ) -> VirtualRoomsReport {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = insunits;
        let p = |x: f64, y: f64| (x * u + off, y * u + off);
        let rect = |x0: f64, y0: f64, x1: f64, y1: f64| [p(x0, y0), p(x1, y0), p(x1, y1), p(x0, y1)];
        add_poly(&mut doc, &rect(0.0, 0.0, w, h), true, "WALL");
        add_poly(&mut doc, &rect(-200.0, -200.0, w + 200.0, h + 200.0), true, "WALL");
        for &(layer, [x0, y0, x1, y1]) in islands {
            add_poly(&mut doc, &rect(x0, y0, x1, y1), true, layer);
        }
        let (tx, ty) = p(w - 300.0, h - 100.0);
        doc.add_entity(EntityType::Text(Box::new(
            Text::with_value("厨房".to_string(), Vector3::new(tx, ty, 0.0)).with_height(80.0 * u),
        )))
        .unwrap();
        extract_virtual_rooms_from_doc(&doc, "small_room_islands.dxf", "Model", false, None).unwrap()
    }

    #[test]
    fn large_island_share_of_small_room_is_subtracted_monotonically() {
        // A shaft covering >= 35% of a 5 m2 room used to be skipped silently: net jumped from
        // 3.275 m2 (1150 mm wide) back to the 5.0 m2 gross at 1170 mm, with degraded=false.
        for (u, insunits, off) in [(1.0, 4, 0.0), (0.001, 6, 0.0), (1.0, 4, 1.0e7)] {
            let mut prev = f64::INFINITY;
            for sw in [1000.0, 1150.0, 1170.0, 1200.0, 1400.0, 1600.0] {
                let rep = small_room_with_islands(
                    u, insunits, off, (2500.0, 2000.0),
                    &[("S-COLUMN", [300.0, 300.0, 300.0 + sw, 1800.0])],
                );
                let ctx = format!("u={u} off={off} shaft={sw}");
                assert!(!rep.degradation.degraded, "{ctx}: {:?}", rep.degradation);
                assert_eq!(rep.virtual_rooms.len(), 1, "{ctx}: {:?}", rep.virtual_rooms);
                let r = &rep.virtual_rooms[0];
                let got = r.area_m2.unwrap();
                let want = 5.0 - sw * 1500.0 * 1e-6;
                assert!((got - want).abs() < 0.005, "{ctx}: {r:?}");
                assert!(got <= prev + 1e-9, "{ctx}: net area must not grow with the obstacle");
                prev = got;
                assert_eq!(r.subtracted_islands, 1, "{ctx}: {r:?}");
                assert_holes_conserve_area(r);
                assert_island_evidence(r, 1, 1, sw * 1500.0 * u * u);
            }
        }
        // A large wall-embedded column is judged by its in-room part (0.146 m2 here), not by its
        // whole 2.13 m2 footprint against the 6 m2 room.
        let mut prev = f64::INFINITY;
        for s in [1400.0, 1440.0, 1460.0, 1490.0] {
            let rep = small_room_with_islands(
                1.0, 4, 0.0, (3000.0, 2000.0),
                &[("S-COLUMN", [100.0 - s, 500.0, 100.0, 500.0 + s])],
            );
            assert!(!rep.degradation.degraded, "s={s}: {:?}", rep.degradation);
            assert_eq!(rep.virtual_rooms.len(), 1, "s={s}");
            let r = &rep.virtual_rooms[0];
            let got = r.area_m2.unwrap();
            assert!((got - (6.0 - 100.0 * s * 1e-6)).abs() < 0.005, "s={s}: {r:?}");
            assert!(got <= prev + 1e-9, "s={s}: non-monotone");
            prev = got;
            assert_eq!(r.subtracted_islands, 1, "s={s}: {r:?}");
            assert_holes_conserve_area(r);
            assert_island_evidence(r, 1, 1, s * s);
        }
    }

    #[test]
    fn room_outline_rings_admitted_as_islands_are_not_subtracted() {
        // In a 2.25 m2 room both closed wall rings (2.25 and 3.61 m2) pass the island area range,
        // and a column-layer copy of the room ring does too. They are the room's own outline:
        // subtracting any of them would erase the room.
        for (u, insunits, off) in [(1.0, 4, 0.0), (0.001, 6, 0.0), (1.0, 4, 1.0e7)] {
            for extra in [&[][..], &[("S-COLUMN", [0.0, 0.0, 1500.0, 1500.0])][..]] {
                let rep = small_room_with_islands(u, insunits, off, (1500.0, 1500.0), extra);
                let ctx = format!("u={u} off={off} extra={}", extra.len());
                assert!(!rep.degradation.degraded, "{ctx}: {:?}", rep.degradation);
                assert_eq!(rep.virtual_rooms.len(), 1, "{ctx}: {:?}", rep.virtual_rooms);
                let r = &rep.virtual_rooms[0];
                assert!((r.area_m2.unwrap() - 2.25).abs() < 0.005, "{ctx}: {r:?}");
                assert_eq!(r.subtracted_islands, 0, "{ctx}: {r:?}");
            }
            // A real column inside the same room is still subtracted even when it covers 54%.
            let rep = small_room_with_islands(
                u, insunits, off, (1500.0, 1500.0),
                &[("S-COLUMN", [200.0, 200.0, 1300.0, 1300.0])],
            );
            let r = &rep.virtual_rooms[0];
            assert!((r.area_m2.unwrap() - (2.25 - 1.21)).abs() < 0.005, "u={u} off={off}: {r:?}");
            assert_eq!(r.subtracted_islands, 1, "u={u} off={off}: {r:?}");
            assert_island_evidence(r, 1, 1, 1100.0 * 1100.0 * u * u);
        }
    }

    #[test]
    fn island_coincidence_is_a_snap_band_test_not_a_share_cap() {
        let (gross, perim, snap) = (2_250_000.0, 6000.0, 9.0);
        assert!(island_coincides_with_room(gross, gross, perim, snap));
        assert!(island_coincides_with_room(gross, gross - snap * perim, perim, snap));
        assert!(!island_coincides_with_room(gross, gross - snap * perim - 1.0, perim, snap));
        assert!(!island_coincides_with_room(gross, 0.95 * gross, perim, snap));
        assert!(!island_coincides_with_room(gross, 0.35 * gross, perim, snap));
    }

    #[test]
    fn column_on_shared_partition_is_split_between_both_rooms() {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4;
        let rect = |x0: f64, y0: f64, x1: f64, y1: f64| [(x0, y0), (x1, y0), (x1, y1), (x0, y1)];
        add_poly(&mut doc, &rect(0.0, 0.0, 4900.0, 8000.0), true, "WALL");
        add_poly(&mut doc, &rect(5100.0, 0.0, 10000.0, 8000.0), true, "WALL");
        add_poly(&mut doc, &rect(-200.0, -200.0, 10200.0, 8200.0), true, "WALL");
        // Column centred on the 200 mm partition: 200 mm protrudes into each room.
        add_poly(&mut doc, &rect(4700.0, 3000.0, 5300.0, 3600.0), true, "S-COLUMN");
        for (name, x) in [("办公室A", 2400.0), ("办公室B", 7600.0)] {
            doc.add_entity(EntityType::Text(
                Box::new(Text::with_value(name.to_string(), Vector3::new(x, 6000.0, 0.0)).with_height(250.0)),
            ))
            .unwrap();
        }
        let rep = extract_virtual_rooms_from_doc(&doc, "partition_col.dxf", "Model", false, None).unwrap();
        assert_eq!(rep.virtual_rooms.len(), 2, "{:?}", rep.virtual_rooms);
        for r in &rep.virtual_rooms {
            assert_eq!(r.subtracted_islands, 1, "{r:?}");
            assert!((r.area_m2.unwrap() - (39.2 - 0.12)).abs() < 0.005, "{r:?}");
            assert!(r.holes.is_empty(), "{r:?}");
            assert_holes_conserve_area(r);
            assert_island_evidence(r, 1, 1, 360_000.0);
        }
        assert!(!rep.degradation.degraded);
    }

    #[test]
    fn oblique_half_bucket_square_columns_dedupe_without_clip_cap_drop() {
        let build_oblique_grid = |rot_deg: f64, col_mm: f64, nx: usize, ny: usize, off: f64| -> CadDocument {
            let mut doc = CadDocument::new();
            doc.header.insertion_units = 4; // mm
            let rad = rot_deg.to_radians();
            let (c, s) = (rad.cos(), rad.sin());
            let xf = |x: f64, y: f64| (x * c - y * s + off, x * s + y * c + off);
            let rect = |x0: f64, y0: f64, x1: f64, y1: f64| {
                [xf(x0, y0), xf(x1, y0), xf(x1, y1), xf(x0, y1)]
            };
            let w = 1500.0 * (nx as f64 + 1.0);
            let h = 1500.0 * (ny as f64 + 1.0);
            add_poly(&mut doc, &rect(0.0, 0.0, w, h), true, "WALL");
            add_poly(&mut doc, &rect(200.0, 200.0, w - 200.0, h - 200.0), true, "WALL");
            let half = col_mm * 0.5;
            for ix in 0..nx {
                for iy in 0..ny {
                    let cx = 1500.0 * (ix + 1) as f64;
                    let cy = 1500.0 * (iy + 1) as f64;
                    add_poly(
                        &mut doc,
                        &rect(cx - half, cy - half, cx + half, cy + half),
                        true,
                        "S-COLUMN",
                    );
                }
            }
            let (tx, ty) = xf(450.0, 450.0);
            doc.add_entity(EntityType::Text(
                Box::new(Text::with_value("大厅".to_string(), Vector3::new(tx, ty, 0.0)).with_height(300.0)),
            ))
            .unwrap();
            doc
        };

        // 120 columns of 500x500 mm (0.25 m² = 12.5 * min_island_area_m2) must stay under
        // max_clips_per_face=128 across oblique rotations and +1e7 world translation.
        let (nx, ny) = (12, 10);
        let n_cols = nx * ny;
        let gross_m2 = (1500.0 * (nx as f64 + 1.0) - 400.0)
            * (1500.0 * (ny as f64 + 1.0) - 400.0)
            * 1e-6;
        let want_500_m2 = gross_m2 - (n_cols as f64) * 0.25;
        for (deg, off) in [
            (0.0, 0.0),
            (-17.3, 0.0),
            (13.1, 0.0),
            (45.0, 0.0),
            (-17.3, 1e7),
        ] {
            let doc = build_oblique_grid(deg, 500.0, nx, ny, off);
            let rep = extract_virtual_rooms_from_doc(&doc, "oblique_120.dxf", "Model", false, None)
                .unwrap();
            let ctx = format!("deg={deg} off={off}");
            assert!(!rep.degradation.degraded, "{ctx}: {:?}", rep.degradation);
            assert_eq!(rep.virtual_rooms.len(), 1, "{ctx}: {:?}", rep.virtual_rooms);
            let r = &rep.virtual_rooms[0];
            assert_eq!(r.subtracted_islands, n_cols, "{ctx}: {r:?}");
            assert_eq!(r.holes.len(), n_cols, "{ctx}: {r:?}");
            assert!(
                (r.area_m2.unwrap() - want_500_m2).abs() < 0.01,
                "{ctx}: got {:?} vs {want_500_m2}",
                r.area_m2
            );
            assert_holes_conserve_area(r);
        }

        // 300x300 (4.5x) and 700x700 (24.5x) also sit on exact .5 area-bucket boundaries.
        for col_mm in [300.0, 700.0] {
            let doc = build_oblique_grid(-17.3, col_mm, 6, 4, 0.0);
            let rep = extract_virtual_rooms_from_doc(&doc, "oblique_half.dxf", "Model", false, None)
                .unwrap();
            assert!(!rep.degradation.degraded, "col={col_mm}: {:?}", rep.degradation);
            assert_eq!(rep.virtual_rooms.len(), 1, "col={col_mm}");
            let r = &rep.virtual_rooms[0];
            assert_eq!(r.subtracted_islands, 24, "col={col_mm}: {r:?}");
            assert_eq!(r.holes.len(), 24, "col={col_mm}: {r:?}");
            assert_holes_conserve_area(r);
        }

        // Meter-scale drawing ($INSUNITS=6) rotated with 0.5x0.5 m (12.5x) and wall-embedded 0.5x0.5 m columns.
        let mut m_doc = CadDocument::new();
        m_doc.header.insertion_units = 6; // meters
        let rad = (-17.3_f64).to_radians();
        let (c, s) = (rad.cos(), rad.sin());
        let xf_m = |x: f64, y: f64| (x * c - y * s + 1.0e4, x * s + y * c + 1.0e4);
        let rect_m = |x0: f64, y0: f64, x1: f64, y1: f64| {
            [xf_m(x0, y0), xf_m(x1, y0), xf_m(x1, y1), xf_m(x0, y1)]
        };
        add_poly(&mut m_doc, &rect_m(0.0, 0.0, 10.0, 8.0), true, "WALL");
        add_poly(&mut m_doc, &rect_m(-0.2, -0.2, 10.2, 8.2), true, "WALL");
        add_poly(&mut m_doc, &rect_m(2.0, 2.0, 2.5, 2.5), true, "S-COLUMN");
        add_poly(&mut m_doc, &rect_m(-0.2, 4.0, 0.3, 4.5), true, "S-COLUMN");
        let (tx, ty) = xf_m(5.0, 5.0);
        m_doc
            .add_entity(EntityType::Text(
                Box::new(Text::with_value("办公区".to_string(), Vector3::new(tx, ty, 0.0)).with_height(0.25)),
            ))
            .unwrap();
        let m_rep =
            extract_virtual_rooms_from_doc(&m_doc, "oblique_meter.dxf", "Model", false, None)
                .unwrap();
        assert!(!m_rep.degradation.degraded, "{:?}", m_rep.degradation);
        assert_eq!(m_rep.virtual_rooms.len(), 1);
        let mr = &m_rep.virtual_rooms[0];
        assert_eq!(mr.subtracted_islands, 2, "{mr:?}");
        // Canonical unmodified-source subtraction notches the wall-embedded column into `exterior`
        // (8 vertices), leaving only the interior column as a hole while keeping exact 79.6 m^2.
        assert_eq!(mr.holes.len(), 1, "{mr:?}");
        assert!(mr.vertices.len() > 4, "{mr:?}");
        assert!(
            (mr.area_m2.unwrap() - (80.0 - 0.25 - 0.15)).abs() < 0.005,
            "{mr:?}"
        );
        assert_holes_conserve_area(mr);
    }

    #[test]
    fn island_dedup_keeps_the_provenance_of_the_surviving_ring() {
        // Tolerance dedupe drops a near-duplicate copy whole; the surviving ring must keep its
        // own exact sources so area evidence can replay it, never borrow the dropped copy's.
        let snap_tol = 9.0;
        let ring = vec![[0.0, 0.0], [500.0, 0.0], [500.0, 500.0], [0.0, 500.0]];
        let near: Vec<[f64; 2]> = ring.iter().map(|&[x, y]| [x + 1e-6, y - 1e-6]).collect();
        let far: Vec<[f64; 2]> = ring.iter().map(|&[x, y]| [x + 2000.0, y]).collect();
        let polys = [
            (ring.clone(), RingSources::entity(7)),
            (near, RingSources::entity(8)),
            (far, RingSources::entity(9)),
        ];
        let kept = dedup_island_entries(
            polys.iter().filter_map(|(p, s)| Some((p.first()?, p.as_slice(), Some(s)))),
            20_000.0,
            snap_tol,
        );
        let rows = |i: usize| kept[i].sources.unwrap().scene_rows.iter().copied().collect::<Vec<_>>();
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].poly, ring.as_slice());
        assert_eq!(rows(0), [7]);
        assert_eq!(rows(1), [9]);
    }

    #[test]
    fn island_dedup_handles_half_grid_boundaries_and_preserves_distinct_shapes() {
        let snap_tol = 9.0;
        let min_area = 20_000.0;
        let square = |cx: f64, cy: f64, half: f64| {
            vec![
                [cx - half, cy - half],
                [cx + half, cy - half],
                [cx + half, cy + half],
                [cx - half, cy + half],
            ]
        };

        // 1. Centroid straddling (k + 0.5) * snap_tol and area straddling 12.5 * min_area,
        //    at both origin and +1e7, with reversed winding and extra collinear midpoint vertex.
        for off in [0.0, 1e7, 5e8] {
            let cx = off + 100.5 * snap_tol;
            let cy = off + 200.5 * snap_tol;
            let a = square(cx - 1e-6, cy - 1e-6, 250.0 - 1e-7);
            let mut b = square(cx + 1e-6, cy + 1e-6, 250.0 + 1e-7);
            b.reverse();
            let mid = [0.5 * (b[0][0] + b[1][0]), 0.5 * (b[0][1] + b[1][1])];
            b.insert(1, mid);
            let polys = [(a, true), (b, true)];
            let kept = build_deduped_islands(&polys, min_area, snap_tol);
            assert_eq!(kept.len(), 1, "off={off}: half-boundary copies must collapse");
        }

        // 2. Concave L-shaped column with small coordinate perturbation collapses to 1.
        let l_shape = vec![
            [0.0, 0.0],
            [600.0, 0.0],
            [600.0, 200.0],
            [200.0, 200.0],
            [200.0, 600.0],
            [0.0, 600.0],
        ];
        let l_jitter: Vec<[f64; 2]> = l_shape.iter().map(|&[x, y]| [x + 1e-6, y - 1e-6]).collect();
        let l_polys = [(l_shape, true), (l_jitter, true)];
        let kept_l = build_deduped_islands(&l_polys, min_area, snap_tol);
        assert_eq!(kept_l.len(), 1, "concave L-column duplicate must collapse");

        // 3. Orthogonal 800x200 and 200x800 bars share centroid & area (and even bbox at 45 deg),
        //    yet are geometrically distinct and must both survive.
        for rot_deg in [0.0_f64, 45.0] {
            let rad = rot_deg.to_radians();
            let (c, s) = (rad.cos(), rad.sin());
            let rot_poly = |pts: &[[f64; 2]]| -> Vec<[f64; 2]> {
                pts.iter()
                    .map(|&[x, y]| [2000.0 + x * c - y * s, 2000.0 + x * s + y * c])
                    .collect()
            };
            let horiz = rot_poly(&[[-400.0, -100.0], [400.0, -100.0], [400.0, 100.0], [-400.0, 100.0]]);
            let vert = rot_poly(&[[-100.0, -400.0], [100.0, -400.0], [100.0, 400.0], [-100.0, 400.0]]);
            let cross_polys = [(horiz, true), (vert, true)];
            let kept = build_deduped_islands(&cross_polys, min_area, snap_tol);
            assert_eq!(kept.len(), 2, "rot={rot_deg}: distinct cross bars must not collapse");
        }

        // 4. Concentric squares whose vertices sit within snap_tol (5 mm < 9 mm) but whose
        //    areas differ by ~4% (> 1e-3) must both survive, as must copies shifted past snap_tol.
        let inner = square(3000.0, 3000.0, 250.0);
        let outer = square(3000.0, 3000.0, 255.0);
        let shifted = square(3000.0 + snap_tol + 1.0, 3000.0, 250.0);
        let conc_polys = [(inner, true), (outer, true), (shifted, true)];
        let kept_conc = build_deduped_islands(&conc_polys, min_area, snap_tol);
        assert_eq!(kept_conc.len(), 3, "distinct area or shifted > snap_tol must not collapse");

        // 5. Densified rings (arc / spline tessellation: 400 vertices each, far past any
        //    vertex-pair budget) still get the boundary check. Orthogonal bars at 45 deg share
        //    centroid, bbox and area, so only the boundaries tell them apart; a jittered,
        //    reversed, re-started copy of one densified bar must still collapse.
        let densify = |pts: &[[f64; 2]], per_edge: usize| -> Vec<[f64; 2]> {
            let n = pts.len();
            (0..n)
                .flat_map(|i| {
                    let (a, b) = (pts[i], pts[(i + 1) % n]);
                    (0..per_edge).map(move |k| {
                        let t = k as f64 / per_edge as f64;
                        [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
                    })
                })
                .collect()
        };
        let rad = 45.0_f64.to_radians();
        let (c, s) = (rad.cos(), rad.sin());
        let rot45 = |pts: &[[f64; 2]]| -> Vec<[f64; 2]> {
            pts.iter()
                .map(|&[x, y]| [5000.0 + x * c - y * s, 5000.0 + x * s + y * c])
                .collect()
        };
        let horiz = densify(
            &rot45(&[[-400.0, -100.0], [400.0, -100.0], [400.0, 100.0], [-400.0, 100.0]]),
            100,
        );
        let vert = densify(
            &rot45(&[[-100.0, -400.0], [100.0, -400.0], [100.0, 400.0], [-100.0, 400.0]]),
            100,
        );
        assert_eq!(horiz.len(), 400);
        let dense_cross = [(horiz.clone(), true), (vert, true)];
        assert_eq!(
            build_deduped_islands(&dense_cross, min_area, snap_tol).len(),
            2,
            "densified distinct cross bars must not collapse"
        );
        let mut copy: Vec<[f64; 2]> = horiz.iter().map(|&[x, y]| [x + 1e-6, y - 1e-6]).collect();
        copy.reverse();
        copy.rotate_left(137);
        let dense_dup = [(horiz, true), (copy, true)];
        assert_eq!(
            build_deduped_islands(&dense_dup, min_area, snap_tol).len(),
            1,
            "densified copy must collapse"
        );
    }

    fn door_ctx_mm(window_spans: Vec<[f64; 4]>) -> DoorOpeningCollectCtx {
        DoorOpeningCollectCtx {
            unit_to_mm: 1.0,
            mm_to_unit: 1.0,
            door_min_mm: 500.0,
            door_max_mm: 2600.0,
            wall_max: 500.0,
            window_spans,
        }
    }

    #[test]
    fn door_openings_report_one_item_per_hole_and_skip_window_holes() {
        // #1342: a 900 door hole cut through both faces of a 200 mm double-line wall, and a
        // 600 window hole cut through all three lines of a window wall.
        let bridges = vec![
            ([1000.0, 200.0], [1900.0, 200.0]),
            ([1900.0, 0.0], [1000.0, 0.0]),
            ([5800.0, 1500.0], [5800.0, 2100.0]),
            ([5900.0, 1500.0], [5900.0, 2100.0]),
            ([6000.0, 2100.0], [6000.0, 1500.0]),
        ];
        let widths = |d: &[DoorOpeningItem]| d.iter().map(|o| o.clear_width_mm).collect::<Vec<_>>();
        let doors = collect_door_openings(&[], &bridges, &door_ctx_mm(Vec::new()));
        assert_eq!(widths(&doors), [600.0, 900.0], "{doors:?}");
        assert_eq!(doors[1].xy, [1450.0, 200.0]);

        let window = [5800.0, 1500.0, 6000.0, 2100.0];
        let doors = collect_door_openings(&[], &bridges, &door_ctx_mm(vec![window]));
        assert_eq!(widths(&doors), [900.0], "{doors:?}");
        assert_eq!(doors[0].source, "virtual_bridge");

        // A door swing arc wins over a window frame drawn across the same hole.
        let arc = DoorArc {
            center: [1000.0, 200.0],
            radius: 900.0,
            start_pt: [1900.0, 200.0],
            end_pt: [1000.0, 1100.0],
        };
        let door_frame = [1000.0, 0.0, 1900.0, 200.0];
        let doors = collect_door_openings(&[arc], &bridges, &door_ctx_mm(vec![window, door_frame]));
        assert_eq!(widths(&doors), [900.0], "{doors:?}");
        assert_eq!(doors[0].source, "door_arc");
    }

    #[test]
    fn layer_only_windows_yield_to_a_door_on_their_layer() {
        // #1359 review: TArch draws doors on its `WINDOW` layer too. A sliding door there (leaf
        // lines along the wall, no swing arc) must keep its bridge once the layer carries a
        // door, while a dedicated window layer still marks its frames as windows.
        let bridges = vec![([3000.0, 3800.0], [3900.0, 3800.0]), ([3900.0, 4000.0], [3000.0, 4000.0])];
        let slider = |layer: &str| LayerWindowSpan {
            bbox: [3000.0, 3870.0, 3900.0, 3930.0],
            layer: layer.to_string(),
        };
        let doors = |spans: Vec<[f64; 4]>| collect_door_openings(&[], &bridges, &door_ctx_mm(spans));

        let shared = HashSet::from(["window".to_string()]);
        let spans = settle_layer_windows(Vec::new(), vec![slider("window")], &shared);
        assert!(spans.is_empty(), "{spans:?}");
        let found = doors(spans);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!((found[0].clear_width_mm, found[0].source), (900.0, "virtual_bridge"));

        // A door on another layer leaves a window layer alone; named windows always stay.
        let named = [5800.0, 1500.0, 6000.0, 2100.0];
        let spans = settle_layer_windows(vec![named], vec![slider("a-window")], &shared);
        assert_eq!(spans, [named, [3000.0, 3870.0, 3900.0, 3930.0]]);
        assert!(doors(spans).is_empty());

        // A layer-only window insert with no usable extent adds nothing.
        let spans = settle_layer_windows(
            Vec::new(),
            vec![LayerWindowSpan { bbox: [f64::NAN; 4], layer: "a-window".into() }],
            &HashSet::new(),
        );
        assert!(spans.is_empty());
    }

    #[test]
    fn door_openings_keep_distinct_holes_apart() {
        let widths = |b: &[([f64; 2], [f64; 2])], w: Vec<[f64; 4]>| {
            collect_door_openings(&[], b, &door_ctx_mm(w))
                .iter()
                .map(|o| o.clear_width_mm)
                .collect::<Vec<_>>()
        };
        // Two doors side by side in one wall face.
        let side_by_side = [([1000.0, 0.0], [1900.0, 0.0]), ([2500.0, 0.0], [3400.0, 0.0])];
        assert_eq!(widths(&side_by_side, Vec::new()), [900.0, 900.0]);
        // Two doors facing each other across a 1500 mm corridor: farther apart than any wall.
        let facing = [([1000.0, 0.0], [1900.0, 0.0]), ([1000.0, 1500.0], [1900.0, 1500.0])];
        assert_eq!(widths(&facing, Vec::new()), [900.0, 900.0]);
        // A narrow door beside a wide parallel opening is not the same hole.
        let nested = [([1000.0, 0.0], [1900.0, 0.0]), ([500.0, 200.0], [2500.0, 200.0])];
        assert_eq!(widths(&nested, Vec::new()), [900.0, 2000.0]);
        // A window next to the door along the wall, or across the corridor, leaves the door.
        let door = [([1000.0, 0.0], [1900.0, 0.0])];
        assert_eq!(widths(&door, vec![[2100.0, 0.0, 2700.0, 200.0]]), [900.0]);
        assert_eq!(widths(&door, vec![[1000.0, 1500.0, 1900.0, 1700.0]]), [900.0]);
        // Merging never widens the reported clear width: the narrowest face wins.
        let splayed = [([1000.0, 0.0], [1900.0, 0.0]), ([980.0, 200.0], [1920.0, 200.0])];
        assert_eq!(widths(&splayed, Vec::new()), [900.0]);
    }

    #[test]
    fn door_openings_ignore_bridges_narrower_than_any_door() {
        let widths = |b: &[([f64; 2], [f64; 2])]| {
            collect_door_openings(&[], b, &door_ctx_mm(Vec::new()))
                .iter()
                .map(|o| o.clear_width_mm)
                .collect::<Vec<_>>()
        };
        // #1359 review: a 450 bridge covers exactly half of the 900 one beside it. It must not
        // join that hole and veto it as the narrowest face (door_min is 500).
        let door = ([1000.0, 0.0], [1900.0, 0.0]);
        assert_eq!(widths(&[door, ([1000.0, 200.0], [1450.0, 200.0])]), [900.0]);
        assert!(widths(&[([1000.0, 200.0], [1450.0, 200.0])]).is_empty());
        // door_min itself is a door width, and stays the narrowest face.
        assert_eq!(widths(&[door, ([1000.0, 200.0], [1500.0, 200.0])]), [500.0]);
        assert_eq!(widths(&[door, ([1000.0, 200.0], [1499.999, 200.0])]), [900.0]);
    }

    #[test]
    fn door_openings_find_windows_on_slanted_walls_through_the_index() {
        // A 900 hole in a 45-degree wall. The window's box is far wider than the bridge's own
        // box, and a distant window must not be picked up.
        let h = 900.0 / std::f64::consts::SQRT_2;
        let bridges = [([0.0, 0.0], [h, h]), ([-100.0, 100.0], [h - 100.0, h + 100.0])];
        let found = |w: Vec<[f64; 4]>| collect_door_openings(&[], &bridges, &door_ctx_mm(w)).len();
        assert_eq!(found(Vec::new()), 1);
        assert_eq!(found(vec![[-150.0, -50.0, h + 50.0, h + 150.0]]), 0);
        assert_eq!(found(vec![[50000.0, 50000.0, 50000.0 + h, 50000.0 + h]]), 1);
        // The grown index agrees with a linear scan over every span.
        let spans = vec![[-150.0, -50.0, h + 50.0, h + 150.0], [3000.0, 0.0, 3600.0, 200.0]];
        let tree = window_span_tree(&spans);
        let (a, b) = bridges[0];
        let env = AABB::from_corners([a[0] - 500.0, a[1] - 500.0], [b[0] + 500.0, b[1] + 500.0]);
        let mut hits: Vec<usize> = tree.locate_in_envelope_intersecting(env).map(|n| n.data).collect();
        hits.sort_unstable();
        assert_eq!(hits, [0]);
    }

    #[test]
    fn door_openings_cluster_is_non_transitive_on_ab_bc_chain() {
        // Three parallel 900 mm bridges shifted along x by 400 mm each across a 200 mm wall:
        // A-B and B-C each overlap 500 mm (>= 450 mm), while A-C overlap only 100 mm (< 450 mm).
        // Non-transitive clustering keeps A and C distinct instead of collapsing all three.
        let a = ([1000.0, 0.0], [1900.0, 0.0]);
        let b = ([1400.0, 200.0], [2300.0, 200.0]);
        let c = ([1800.0, 400.0], [2700.0, 400.0]);
        for seq in [[a, b, c], [c, b, a], [b, a, c]] {
            let groups = cluster_opening_bridges(&seq, 500.0);
            assert_eq!(groups.len(), 2, "seq={seq:?} groups={groups:?}");
        }
    }
}
