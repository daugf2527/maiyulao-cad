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

use crate::domains::aec::AxisGrid;
use crate::domains::aec_rooms_bridges::{
    cluster_heavy_lineweight_indices, detect_geometric_opening_hints, dist_pt_seg,
    filter_overhanging_gridlines, gap_crosses_confirmed_wall, has_col_seg_near,
    door_piers, has_opening_hint_near, quant_dir, single_line_door_bridges, OpeningHint, RawSeg, WallStrip,
};
use crate::domains::takeoff_defaults::{
    classify_entity_role, effective_room_closure_rules, is_opening_name_lexicon,
    is_segment_in_excluded_box, is_segment_on_axis_grid, EntityRole,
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
        let Some(primary) = geometry.polygon_components().and_then(|p| p.first()) else {
            return false;
        };
        if primary.exterior != self.vertices || primary.holes != self.holes {
            return false;
        }
        let (perimeter, area) = cad_kernel::canonical_geometry_metrics(geometry);
        if !area.is_finite()
            || !perimeter.is_finite()
            || r2(area) != self.area_cad
            || r2(perimeter) != self.perimeter_cad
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
    name_score: i32,
    xy: [f64; 2],
}

fn ensure_ccw(mut pts: Vec<[f64; 2]>) -> Vec<[f64; 2]> {
    if poly_signed_area(&pts) < 0.0 {
        pts.reverse();
    }
    pts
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

enum LabelUse<'a> {
    Name(Option<&'a cad_plugin_api::RoomLabelRules>),
    PlanEvidence,
}

// A level or finish can support single-line room detection without
// becoming the name of the room. Keep the original geometric gate.
fn room_label_score(s: &str, usage: LabelUse<'_>) -> i32 {
    let t = s.trim();
    if t.is_empty() || t.chars().count() > 24 {
        return -10;
    }
    // Project rules are explicit, so they run before the built-in shape heuristics
    // below: a declared name such as `WC`, `B1` or `101` must not be dropped by them.
    // Never use a name preference to admit or discard room geometry.
    if let LabelUse::Name(Some(rules)) = usage {
        if let Some(prefer) = rules.name_preference(t) {
            return if prefer { 100 } else { -5 };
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
        let attr_suffixes = [
            "净高度", "净高", "面积", "做法", "层高", "编号", "名称", "高度", "体积",
            "备注", "说明", "统计", "合计", "小计", "净空", "数量", "序号", "类别",
            "等级", "系数", "限值", "指标",
        ];
        if attr_suffixes.iter().any(|sf| t.ends_with(sf)) {
            return -5;
        }
        let cn_specific = [
            "卧", "客厅", "起居", "餐厅", "厨房", "厨", "卫", "浴", "阳台", "书房", "储藏",
            "玄关", "过道", "走道", "走廊", "门厅", "大堂", "办公", "会议", "电梯", "楼梯",
            "机房", "配电", "设备", "茶水", "衣帽", "车库", "教室", "病房", "大厅",
        ];
        if cn_specific.iter().any(|k| t.contains(k)) {
            crate::rule_telemetry::record_hit("aec_rooms.room_name_keyword");
            return 100;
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
            return 100;
        }
        let en_keys = [
            "BEDROOM", "LIVING", "KITCHEN", "BATH", "TOILET", "WC", "OFFICE", "MEETING", "CONF",
            "CORRIDOR", "HALL", "LOBBY", "BALCONY", "STUDY", "DINING", "STORAGE", "CLOSET",
            "ROOM", "STAIR", "ELEV", "MECH", "GARAGE", "FOYER", "LOUNGE", "SHOP",
        ];
        if en_keys.iter().any(|k| up.contains(k)) {
            crate::rule_telemetry::record_hit("aec_rooms.room_name_keyword");
            return 100;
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
            child_polys.iter().any(|cp| point_in_poly(pc, cp))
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
/// (`crate::scale_consensus::resolve_m_per_cad_with_scene_evidence`), returning `(unit_to_mm, unit_inferred)`.
/// A unit in `units` goes before the one in the drawing context; its scale is part of `unit_to_mm`.
fn resolve_scene_unit_to_mm(
    scene: &NormalizedScene,
    pack: Option<&cad_plugin_api::RulePack>,
    units: MeasureUnits,
) -> (f64, bool) {
    let context_to_m = pack
        .and_then(|p| crate::rule_pack_ctx::context_unit_to_mm(&p.context))
        .map(|mm| mm / 1000.0);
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
    let (resolved_to_m, _cal, _source, reason, emit_conflict) =
        crate::scale_consensus::resolve_m_per_cad_with_scene_evidence(
            units.to_m.or(context_to_m),
            units.scale,
            scene.units.insunits_code,
            scene.units.to_meters,
            raw_unit_mismatch.as_ref(),
            &declared_unit_vote,
            &local_dim_samples,
            scene.pdf_scale_provenance.as_ref(),
            &scene_evidence,
        );
    if let Some(m) = resolved_to_m.filter(|v| v.is_finite() && *v > 0.0) {
        return (m * 1000.0 * units.scale.unwrap_or(1.0), false);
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
                return (hm * 1000.0, false);
            }
        }
    }
    (estimate_geometric_unit_to_mm(scene, note_to_m), true)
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
            max_clips_per
...[truncated; full output saved as output_id=out_981375c5efed (6397 lines)]...
l_column_room(u, insunits, off, cols);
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
            }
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
}
