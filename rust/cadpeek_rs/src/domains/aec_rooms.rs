//! AEC Double-Line Wall Virtual Doorway Closure & Room Usable Floor Area (D1).
//!
//! Solves architectural room area takeoff on real-world double-line walls with open
//! `500..2600 mm` doorway/window gaps:
//! 1. Detects parallel double-line wall pairs (`w ∈ [60, 500] mm`, overlap `>= 1.5 w`).
//! 2. Bridges colinear facing doorway gaps (corroborated by parallel track gaps, jamb caps,
//!    door swing `ARC`s, or door/window `INSERT`/TArch openings) with virtual closure segments.
//! 3. Nodes the combined wall + virtual-bridge planar graph, extracts minimal bounded interior
//!    room faces via a planar half-edge rotation system, filters out wall-thickness strips,
//!    subtracts interior column/shaft islands via `scene_ir::polygon_difference_net_and_largest_shell`,
//!    and binds interior room labels and `AxisGrid` engineering coordinates.

use crate::domains::aec::AxisGrid;
use crate::domains::tarch::{decode_tarch_entities, TarchEntityKind};
use crate::render::load_cached_doc;
use crate::scene_ir::{
    contour_signed_area as poly_signed_area, polygon_centroid,
    polygon_difference_net_and_largest_shell, polyline_perimeter,
};
use crate::{
    build_layer_states, compute_block_bboxes, detect_ucs_deg, entity_is_visible,
    resolve_active_layout, rot_xy, DrawingScaleContext,
};
use acadrust::{CadDocument, EntityType};
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::Path;

#[derive(Debug, Clone, Serialize)]
pub struct VirtualRoom {
    pub id: usize,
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
    pub vertices: Vec<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub holes: Vec<Vec<[f64; 2]>>,
    pub virtual_bridges_used: usize,
    pub subtracted_islands: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub axis_location: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoorOpeningItem {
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
struct RawSeg {
    a: [f64; 2],
    b: [f64; 2],
    layer: String,
    is_wall_layer: bool,
    from_line: bool,
    // Short tessellation chords cannot individually meet straight-wall overlap thresholds.
    curved_wall: bool,
}

#[derive(Clone)]
struct DoorArc {
    center: [f64; 2],
    radius: f64,
    start_pt: [f64; 2],
    end_pt: [f64; 2],
}

#[derive(Clone)]
struct OpeningHint {
    bbox: [f64; 4],
    /// Rotation-invariant center point for Euclidean narrow-phase distance tests.
    center: [f64; 2],
    /// Rotation-invariant radius/half-extent around `center`.
    radius: f64,
    /// Optional line/chord endpoints for stroke-based door/window hints.
    seg: Option<([f64; 2], [f64; 2])>,
    /// Optional stroke span for doorway width ratio validation (`[0.42*g, 1.45*g]`).
    span: Option<f64>,
}

#[derive(Clone)]
struct RoomText {
    text: String,
    xy: [f64; 2],
}

#[derive(Clone)]
struct WallStrip {
    /// Unit direction vector (ux, uy)
    u: [f64; 2],
    /// Unit normal (-uy, ux)
    n: [f64; 2],
    t_min: f64,
    t_max: f64,
    n_min: f64,
    n_max: f64,
}

impl WallStrip {
    fn contains_point(&self, p: [f64; 2], margin: f64) -> bool {
        let t = p[0] * self.u[0] + p[1] * self.u[1];
        let nv = p[0] * self.n[0] + p[1] * self.n[1];
        t >= self.t_min - margin
            && t <= self.t_max + margin
            && nv >= self.n_min - margin
            && nv <= self.n_max + margin
    }

    fn to_ccw_poly(&self) -> Vec<[f64; 2]> {
        let p = |t: f64, nv: f64| -> [f64; 2] {
            [
                t * self.u[0] + nv * self.n[0],
                t * self.u[1] + nv * self.n[1],
            ]
        };
        vec![
            p(self.t_min, self.n_min),
            p(self.t_max, self.n_min),
            p(self.t_max, self.n_max),
            p(self.t_min, self.n_max),
        ]
    }
}

fn ensure_ccw(mut pts: Vec<[f64; 2]>) -> Vec<[f64; 2]> {
    if poly_signed_area(&pts) < 0.0 {
        pts.reverse();
    }
    pts
}

fn overlay_difference_area_and_pt(
    subj_ccw: &[[f64; 2]],
    clips: &[&[[f64; 2]]],
    bb: [f64; 4],
) -> (f64, Option<[f64; 2]>) {
    let origin = [bb[0], bb[1]];
    let outcome = polygon_difference_net_and_largest_shell(subj_ccw, clips, origin);
    let pt = outcome.largest_shell.and_then(|shape| {
        let mut rings = shape.into_iter().map(|ring| {
            geo::LineString::from(
                ring.into_iter()
                    .map(|p| [p[0] - origin[0], p[1] - origin[1]])
                    .collect::<Vec<_>>(),
            )
        });
        let polygon = geo::Polygon::new(rings.next()?, rings.collect());
        room_sample(&polygon).map(|p| [p.x() + origin[0], p.y() + origin[1]])
    });
    (outcome.net_area, pt)
}

fn is_explicit_wall_layer(layer: &str) -> bool {
    let up = layer.to_ascii_uppercase();
    let hit = up.contains("WALL") || layer.contains('墙') || up.contains("A-WA") || up.contains("S-WA");
    if hit {
        crate::rule_telemetry::record_hit("aec_rooms.explicit_wall_layer");
    }
    hit
}

fn is_non_wall_layer(layer: &str) -> bool {
    let up = layer.to_ascii_uppercase();
    let hit = up.contains("AXIS")
        || up.contains("AXES")
        || up.contains("GRID")
        || up.contains("DOTE")
        || up.contains("DIM")
        || up.contains("TEXT")
        || up.contains("ANNO")
        || up.contains("FURN")
        || up.contains("DOOR")
        || up.contains("WIND")
        || up.contains("HATCH")
        || up.contains("DEFPOINTS")
        || up.contains("TITLE")
        || up.contains("BORDER")
        || up.contains("FRAME")
        || up.contains("ELEV")
        || up.contains("SYM")
        || up.contains("TABLE")
        || up.contains("SCHED")
        || layer.contains('轴')
        || layer.contains("标注")
        || layer.contains("尺寸")
        || layer.contains("文字")
        || layer.contains("家具")
        || layer.contains("门窗")
        || layer.contains("填充")
        || layer.contains("图框")
        || layer.contains("标高")
        || layer.contains("明细")
        || layer.contains("附表")
        || layer.contains("图例");
    if hit {
        crate::rule_telemetry::record_hit("aec_rooms.non_wall_layer_excluded");
    }
    hit
}

fn is_column_or_shaft_layer(layer: &str) -> bool {
    let up = layer.to_ascii_uppercase();
    let hit = up.contains("COL")
        || up.contains("PILLAR")
        || up.contains("SHAFT")
        || up.contains("DUCT")
        || layer.contains('柱')
        || layer.contains("管井")
        || layer.contains("风井");
    if hit {
        crate::rule_telemetry::record_hit("aec_rooms.column_or_shaft_island");
    }
    hit
}

fn is_opening_name(name: &str) -> bool {
    if name.contains('门') || name.contains('窗') {
        return true;
    }
    let up = name.to_ascii_uppercase();
    // Require token boundaries so ordinary words like `APARTMENT`, `BASEMENT`, `ELEMENT`,
    // `DIMENSION`, `DRAWING`, or `VIEWING` never match `MEN` or `WIN` (#8.8).
    for tok in up
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
    {
        if matches!(
            tok,
            "DOOR" | "DOORS" | "WIN" | "WINDOW" | "WINDOWS" | "MEN" | "CHUANG" | "OPENING"
                | "OPENINGS" | "GATE" | "SHUTTER"
        ) || tok.starts_with("DOOR")
            || tok.starts_with("WINDOW")
            || tok.starts_with("OPENING")
        {
            return true;
        }
        // Common Chinese door/window codes like M0921, M1021, FM1221, C1518
        let b = tok.as_bytes();
        if b.len() >= 4 && b.len() <= 8 {
            let starts_mc = (b[0] == b'M' || b[0] == b'C') && b[1].is_ascii_digit();
            let starts_fm = b.len() >= 5
                && (tok.starts_with("FM") || tok.starts_with("LM") || tok.starts_with("TC"))
                && b[2].is_ascii_digit();
            if starts_mc || starts_fm {
                return true;
            }
        }
    }
    false
}

fn is_room_name_candidate(s: &str) -> i32 {
    let t = s.trim();
    if t.is_empty() || t.chars().count() > 24 {
        return -10;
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
    // High score for architectural room keywords (CN + EN)
    let cn_keys = [
        "卧", "客厅", "起居", "餐厅", "厨房", "厨", "卫", "浴", "阳台", "书房", "储藏", "玄关",
        "过道", "走道", "走廊", "门厅", "大堂", "办公", "会议", "电梯", "楼梯", "机房", "配电",
        "设备", "茶水", "衣帽", "车库", "教室", "病房", "大厅", "间", "室", "厅", "房", "库",
    ];
    if cn_keys.iter().any(|k| t.contains(k)) {
        return 100;
    }
    let en_keys = [
        "BEDROOM", "LIVING", "KITCHEN", "BATH", "TOILET", "WC", "OFFICE", "MEETING", "CONF",
        "CORRIDOR", "HALL", "LOBBY", "BALCONY", "STUDY", "DINING", "STORAGE", "CLOSET", "ROOM",
        "STAIR", "ELEV", "MECH", "GARAGE", "FOYER", "LOUNGE", "SHOP",
    ];
    if en_keys.iter().any(|k| up.contains(k)) {
        return 100;
    }
    // Moderate score for any short non-numeric CJK or multi-letter word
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

use crate::dist_pt_seg;

fn infer_unit_to_mm(
    scale_ctx: &DrawingScaleContext,
    has_real_texts: bool,
    note_unit_to_mm: Option<f64>,
) -> (f64, bool) {
    if let Some(s) = scale_ctx.insunits_to_mm {
        return (s, false);
    }
    if let Some(s) = note_unit_to_mm {
        return (s, true);
    }
    // Heuristic for unitless ($INSUNITS=0) architectural drawings:
    // Meter-scale plans usually have span 5..300 and text height 0.05..1.5;
    // Millimeter-scale plans have span > 1500 and text height >= 20.
    if scale_ctx.sheet_diag <= 400.0 && scale_ctx.median_text_h <= 2.0 {
        (1000.0, true)
    } else if has_real_texts && scale_ctx.sheet_diag <= 1500.0 && scale_ctx.median_text_h <= 15.0 {
        // Could be cm (10mm) or m, check text height
        if scale_ctx.median_text_h >= 2.0 {
            (10.0, true)
        } else {
            (1000.0, true)
        }
    } else {
        (1.0, true)
    }
}

/// Union-find for vertex snapping.
/// Delegate planar noding + minimal bounded CCW face extraction to the single kernel
/// engine (`scene_ir::extract_minimal_faces_with_tag_checked`), eliminating duplicate DCEL logic.
fn extract_planar_minimal_faces(
    segs_world: &[([f64; 2], [f64; 2], bool)],
    snap_tol: f64,
    min_seg_len: f64,
) -> (Vec<(Vec<[f64; 2]>, usize)>, Option<String>) {
    crate::scene_ir::extract_minimal_faces_with_tag_checked(segs_world, snap_tol, min_seg_len)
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
    /// Maximum segments admitted into auxiliary obstacle face extraction (`col_segs`, unconfirmed lines).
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
    /// Maximum clip polygons passed into a single per-face Boolean difference call.
    pub max_clips_per_face: usize,
    /// Total deterministic work budget across all per-face Boolean difference calls.
    pub max_overlay_work: u64,
}

impl Default for AecRoomsBudget {
    fn default() -> Self {
        Self {
            max_cand_segments: 12_000,
            max_aux_segments: 4_000,
            max_graph_segments: 16_000,
            max_step1_checks: 1_500_000,
            max_wall_strips: 8_000,
            max_step2_ops: 1_000_000,
            max_candidate_faces: 4_000,
            max_containment_checks: 1_500_000,
            max_clips_per_face: 512,
            max_overlay_work: 20_000,
        }
    }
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

fn cap_segments_by_length(segs: &mut Vec<([f64; 2], [f64; 2])>, max_len: usize) -> usize {
    if segs.len() <= max_len {
        return 0;
    }
    let dropped = segs.len() - max_len;
    segs.sort_by(|a, b| {
        let la = (a.1[0] - a.0[0]).hypot(a.1[1] - a.0[1]);
        let lb = (b.1[0] - b.0[0]).hypot(b.1[1] - b.0[1]);
        lb.total_cmp(&la)
            .then_with(|| a.0[0].total_cmp(&b.0[0]))
            .then_with(|| a.0[1].total_cmp(&b.0[1]))
    });
    segs.truncate(max_len);
    dropped
}

/// Optional context for [`extract_rooms_on_layers_with_context`].
pub(crate) struct RoomExtractContext<'a> {
    pub axis_grid: Option<&'a AxisGrid>,
    pub selected: &'a std::collections::HashSet<String>,
    pub predecoded_tarch: Option<&'a crate::domains::tarch::TarchDecodeReport>,
    pub pack: Option<&'a cad_plugin_api::RulePack>,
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
    extract_rooms_on_layers_with_budget(
        doc,
        file_str,
        layout_arg,
        auto_rotate,
        &RoomExtractContext {
            axis_grid: None,
            selected: &empty,
            predecoded_tarch: None,
            pack: None,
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
            axis_grid,
            selected: &empty,
            predecoded_tarch: None,
            pack,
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
    extract_rooms_on_layers_with_budget(
        doc,
        file_str,
        layout_arg,
        auto_rotate,
        ctx,
        AecRoomsBudget::default(),
    )
}

fn extract_rooms_on_layers_with_budget(
    doc: &CadDocument,
    file_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    ctx: &RoomExtractContext<'_>,
    budget: AecRoomsBudget,
) -> Result<VirtualRoomsReport, String> {
    crate::cache_version::check_cancelled()?;
    let RoomExtractContext {
        axis_grid,
        selected,
        predecoded_tarch,
        pack,
    } = *ctx;
    let layer_states = build_layer_states(doc);
    let (raw_layout, _br_h, ents, _) = resolve_active_layout(doc, layout_arg, &layer_states)?;
    let ucs_deg = if auto_rotate {
        detect_ucs_deg(doc, &raw_layout, &ents, &layer_states)
    } else {
        0.0
    };
    let do_rot = ucs_deg.abs() > 1.0;
    let rad = -ucs_deg.to_radians();
    let (cos_a, sin_a) = (rad.cos(), rad.sin());

    let blk_bboxes = compute_block_bboxes(doc, &layer_states);
    let scale_ctx = DrawingScaleContext::from_doc_and_ents(doc, &ents, &layer_states, &blk_bboxes);
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, Some(Path::new(file_str)));
    let mut pre_texts: Vec<String> = Vec::new();
    for &e in &ents {
        match e {
            EntityType::Text(t) if entity_is_visible(e, &layer_states) => {
                let s = decode_ctx.decode_text(&t.value, "").trim().to_string();
                if !s.is_empty() {
                    pre_texts.push(s);
                }
            }
            EntityType::MText(m) if entity_is_visible(e, &layer_states) => {
                let s = decode_ctx.strip_mtext(&m.value, "").trim().to_string();
                if !s.is_empty() {
                    pre_texts.push(s);
                }
            }
            _ => {}
        }
    }
    let note_unit_to_mm = crate::detect_declared_unit_from_texts(pre_texts.iter().map(|s| s.as_str()))
        .map(|(_, _, len_to_m, _, _)| len_to_m * 1000.0);
    let ctx_unit_to_mm =
        pack.and_then(|p| crate::rule_pack_ctx::context_unit_to_mm(&p.context));
    let (unit_to_mm, unit_inferred) = if let Some(u_mm) = ctx_unit_to_mm {
        (u_mm, false)
    } else {
        infer_unit_to_mm(&scale_ctx, !pre_texts.is_empty(), note_unit_to_mm)
    };
    let mm_to_unit = 1.0 / unit_to_mm.max(1e-9);
    let area_to_m2 = (unit_to_mm / 1000.0).powi(2);

    // Physical architectural thresholds scaled adaptively to drawing units
    let w_min = 60.0 * mm_to_unit;
    let w_max = 500.0 * mm_to_unit;
    let g_min = 500.0 * mm_to_unit;
    let g_max = 2600.0 * mm_to_unit;
    let min_room_area_cad = 0.45 / area_to_m2.max(1e-12); // >= 0.45 m²
    let min_island_area_cad = 0.02 / area_to_m2.max(1e-12); // >= 0.02 m² (e.g., 150x150 column)
    let max_island_area_cad = 4.0 / area_to_m2.max(1e-12); // <= 4.0 m²

    let mut all_segs: Vec<RawSeg> = Vec::new();
    let mut col_segs: Vec<([f64; 2], [f64; 2])> = Vec::new();
    let mut door_arcs: Vec<DoorArc> = Vec::new();
    let mut opening_hints: Vec<OpeningHint> = Vec::new();
    let mut room_texts: Vec<RoomText> = Vec::new();
    let mut island_polys: Vec<(Vec<[f64; 2]>, bool)> = Vec::new(); // (poly, is_explicit_col_layer)

    #[allow(clippy::too_many_arguments)]
    fn visit_aec_entity(
        doc: &CadDocument,
        decode_ctx: &crate::decode_ctx::DocDecodeCtx,
        e: &EntityType,
        layer_states: &HashMap<String, crate::LayerState>,
        selected: &std::collections::HashSet<String>,
        pack: Option<&cad_plugin_api::RulePack>,
        vis_ly: &str,
        in_opening_block: bool,
        mat: cad_kernel::KernelMat2D,
        do_rot: bool,
        cos_a: f64,
        sin_a: f64,
        depth: usize,
        w_min: f64,
        g_min: f64,
        g_max: f64,
        min_island_area: f64,
        max_island_area: f64,
        all_segs: &mut Vec<RawSeg>,
        col_segs: &mut Vec<([f64; 2], [f64; 2])>,
        door_arcs: &mut Vec<DoorArc>,
        opening_hints: &mut Vec<OpeningHint>,
        room_texts: &mut Vec<RoomText>,
        island_polys: &mut Vec<(Vec<[f64; 2]>, bool)>,
    ) -> bool {
        let raw_ly = e.common().layer.as_str();
        let layer = if in_opening_block && depth > 0 && (raw_ly.is_empty() || raw_ly == "0") {
            "DOOR".to_string()
        } else {
            vis_ly.to_string()
        };
        let on_layer = selected.is_empty() || selected.contains(&layer.to_ascii_lowercase());
        if !on_layer && !cad_kernel::is_insert(e) {
            return in_opening_block;
        }
        let xform = |x: f64, y: f64| -> [f64; 2] {
            let (wx, wy) = mat.apply(x, y);
            if do_rot {
                let (rx, ry) = rot_xy(wx, wy, cos_a, sin_a);
                [rx, ry]
            } else {
                [wx, wy]
            }
        };
        let scale_mag = mat.scale_est().max(1e-9);
        let common = e.common();
        let sem_layer = pack.and_then(|p| {
            crate::rule_pack_ctx::resolve_semantic_layer(
                p,
                &layer,
                Some(common.color.approximate_index()),
                common.line_weight.millimeters(),
                if common.linetype.is_empty() {
                    None
                } else {
                    Some(common.linetype.as_str())
                },
                None,
            )
        });
        let sem_is_wall = sem_layer.is_some_and(|s| s.eq_ignore_ascii_case("wall"));
        if sem_is_wall {
            crate::rule_telemetry::record_hit("aec_rooms.semantic_layer_wall_override");
        }
        let is_wall_ly = is_explicit_wall_layer(&layer) || sem_is_wall;
        let non_wall_ly = !sem_is_wall && is_non_wall_layer(&layer);
        let is_open_ly = !is_wall_ly && is_opening_name(&layer);

        // Keep angular sampling finer than display tessellation. Bound segment count
        // by wall scale so short chords survive topology snapping.
        let steps = |angle: f64, radius: f64| {
            let max_steps = (radius * angle * scale_mag / w_min).floor().max(1.) as usize;
            ((angle / 0.02).ceil() as usize).clamp(1, 320).min(max_steps)
        };
        match e {
            EntityType::Line(ln) => {
                let is_col = is_column_or_shaft_layer(&layer);
                let a = xform(ln.start.x, ln.start.y);
                let b = xform(ln.end.x, ln.end.y);
                let seg_len = (b[0] - a[0]).hypot(b[1] - a[1]);
                if is_col {
                    if seg_len >= w_min * 0.25 {
                        col_segs.push((a, b));
                    }
                } else if is_open_ly {
                    // Straight door-leaf / window-sill LINEs on door/window layers (no ARC,
                    // e.g. slanted unblocked door leaves in European/Russian architectural DWGs).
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
                    }
                } else if !non_wall_ly || is_wall_ly {
                    if seg_len >= w_min * 0.4 {
                        all_segs.push(RawSeg {
                            a,
                            b,
                            layer,
                            is_wall_layer: is_wall_ly,
                            from_line: true,
                            curved_wall: false,
                        });
                    }
                }
            }
            EntityType::LwPolyline(lp) => {
                let curved_wall = is_wall_ly && lp.vertices.iter().any(|v| v.bulge.abs() >= 1e-6);
                let pts = crate::curves::project_bulge_poly(
                    lp.vertices.iter().map(|v| ([v.location.x, v.location.y], v.bulge)),
                    lp.is_closed, lp.elevation, lp.normal, steps, |p| Some(xform(p.x, p.y)),
                );
                if pts.len() >= 2 {
                    let is_col = is_column_or_shaft_layer(&layer);
                    if is_open_ly && !is_col {
                        let bb = poly_bbox(&pts);
                        // Compute rotation-invariant diameter & centroid from polyline vertices.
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
                        }
                    }
                    if lp.is_closed && pts.len() >= 3 {
                        let area = poly_signed_area(&pts).abs();
                        if area >= min_island_area && area <= max_island_area && (is_wall_ly || is_col) {
                            island_polys.push((pts.clone(), is_col));
                        }
                    } else if is_col {
                        for win in pts.windows(2) {
                            if (win[1][0] - win[0][0]).hypot(win[1][1] - win[0][1]) >= w_min * 0.25 {
                                col_segs.push((win[0], win[1]));
                            }
                        }
                    }
                    if (!non_wall_ly || is_wall_ly) && !is_col {
                        let n = pts.len();
                        let count = if lp.is_closed { n } else { n - 1 };
                        for i in 0..count {
                            let a = pts[i];
                            let b = pts[(i + 1) % n];
                            if (b[0] - a[0]).hypot(b[1] - a[1]) >= w_min * 0.4 {
                                all_segs.push(RawSeg {
                                    a,
                                    b,
                                    layer: layer.clone(),
                                    is_wall_layer: is_wall_ly,
                                    from_line: false,
                                    curved_wall,
                                });
                            }
                        }
                    }
                }
            }
            EntityType::Polyline2D(p2) => {
                let curved_wall = is_wall_ly && p2.vertices.iter().any(|v| v.bulge.abs() >= 1e-6);
                let closed = p2.flags.is_closed();
                let pts = crate::curves::project_bulge_poly(
                    p2.vertices.iter().map(|v| ([v.location.x, v.location.y], v.bulge)),
                    closed, p2.elevation, p2.normal, steps, |p| Some(xform(p.x, p.y)),
                );
                if pts.len() >= 2 {
                    let is_col = is_column_or_shaft_layer(&layer);
                    if is_open_ly && !is_col {
                        let bb = poly_bbox(&pts);
                        // Compute rotation-invariant diameter & centroid from polyline vertices.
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
                        }
                    }
                    if closed && pts.len() >= 3 {
                        let area = poly_signed_area(&pts).abs();
                        if area >= min_island_area && area <= max_island_area && (is_wall_ly || is_col) {
                            island_polys.push((pts.clone(), is_col));
                        }
                    } else if is_col {
                        for win in pts.windows(2) {
                            if (win[1][0] - win[0][0]).hypot(win[1][1] - win[0][1]) >= w_min * 0.25 {
                                col_segs.push((win[0], win[1]));
                            }
                        }
                    }
                    if (!non_wall_ly || is_wall_ly) && !is_col {
                        let n = pts.len();
                        let count = if closed { n } else { n - 1 };
                        for i in 0..count {
                            let a = pts[i];
                            let b = pts[(i + 1) % n];
                            if (b[0] - a[0]).hypot(b[1] - a[1]) >= w_min * 0.4 {
                                all_segs.push(RawSeg {
                                    a,
                                    b,
                                    layer: layer.clone(),
                                    is_wall_layer: is_wall_ly,
                                    from_line: false,
                                    curved_wall,
                                });
                            }
                        }
                    }
                }
            }
            EntityType::Arc(arc) => {
                let w_arc = crate::wcs_view::arc_wcs(arc);
                let r = w_arc.radius * scale_mag;
                let sweep_deg = w_arc.sweep_rad.to_degrees();
                if is_wall_ly && w_arc.sweep_rad > 0.0 {
                    let points = crate::wcs_view::project_arc_poly_wcs(arc, steps);
                    all_segs.extend(points.windows(2).map(|pair| RawSeg {
                        a: xform(pair[0][0], pair[0][1]),
                        b: xform(pair[1][0], pair[1][1]),
                        layer: layer.clone(), is_wall_layer: true, from_line: false, curved_wall: true,
                    }));
                    return in_opening_block;
                }
                if r >= g_min * 0.4 && r <= g_max * 1.25 && (25.0..=190.0).contains(&sweep_deg) {
                    door_arcs.push(DoorArc {
                        center: xform(w_arc.center[0], w_arc.center[1]),
                        radius: r,
                        start_pt: xform(w_arc.start_pt[0], w_arc.start_pt[1]),
                        end_pt: xform(w_arc.end_pt[0], w_arc.end_pt[1]),
                    });
                }
            }
            EntityType::Text(t) => {
                let txt = decode_ctx.decode_text(&t.value, "").trim().to_string();
                if !txt.is_empty() {
                    let [ax, ay] = crate::wcs_view::text_visual_anchor_wcs(t);
                    room_texts.push(RoomText {
                        text: txt,
                        xy: xform(ax, ay),
                    });
                }
            }
            EntityType::MText(m) => {
                let txt = decode_ctx.strip_mtext(&m.value, "").trim().to_string();
                if !txt.is_empty() {
                    let [mx, my] = crate::wcs_view::mtext_anchor_wcs(m);
                    room_texts.push(RoomText {
                        text: txt,
                        xy: xform(mx, my),
                    });
                }
            }
            other if cad_kernel::is_insert(other) => {
                let Some(ins) = cad_kernel::as_insert(other) else {
                    return in_opening_block;
                };
                for att in &ins.attributes {
                    let att_vis_ly = cad_kernel::effective_child_layer(&att.common.layer, vis_ly, 1);
                    let att_layer = cad_kernel::effective_child_layer(&att.common.layer, &layer, 1);
                    let att_vis = !att.flags.invisible
                        && !att.common.invisible
                        && layer_states
                            .get(&att_vis_ly.to_ascii_lowercase())
                            .map(|ls| ls.visible)
                            .unwrap_or(true);
                    if att_vis
                        && (selected.is_empty() || selected.contains(&att_layer.to_ascii_lowercase())) {
                        let txt = decode_ctx.extract_attrib_text(doc, att, "").trim().to_string();
                        if !txt.is_empty() {
                            let [ax, ay] = crate::wcs_view::attrib_anchor_wcs_2d(att);
                            room_texts.push(RoomText {
                                text: txt,
                                xy: xform(ax, ay),
                            });
                        }
                    }
                }
                let is_open_blk = is_opening_name(&ins.block_name) || is_opening_name(&layer);
                if is_open_blk && on_layer {
                    let p = xform(ins.insert_point.x, ins.insert_point.y);
                    let pad = g_min * 0.5;
                    opening_hints.push(OpeningHint {
                        bbox: [p[0] - pad, p[1] - pad, p[0] + pad, p[1] + pad],
                        center: p,
                        radius: pad,
                        seg: None,
                        span: None,
                    });
                }
                // Propagate `in_opening_block` to nested children via `walk_entity_dag_with_ctx`
                // so door/window arcs are scanned while internal door leaf strokes stay excluded.
                return in_opening_block || is_open_blk;
            }
            _ => {}
        }
        in_opening_block
    }

    let mut dag_visited = 0u64;
    let mut dag_cancelled = false;
    cad_kernel::walk_entity_dag_with_ctx(
        doc,
        &ents,
        &layer_states,
        cad_kernel::transform::Mat4::IDENTITY,
        false,
        cad_kernel::DagWalkOpts {
            max_entities: usize::MAX,
            max_minsert_cells: 256,
            ..Default::default()
        },
        &mut |d, e, mat4, eff_ly, depth, in_opening_block| {
            dag_visited += 1;
            if dag_visited.is_multiple_of(1024) && crate::mcp_stdio::request_cancelled() {
                dag_cancelled = true;
                return (cad_kernel::WalkControl::Stop, in_opening_block);
            }
            let next_in_opening = visit_aec_entity(
                d,
                &decode_ctx,
                e,
                &layer_states,
                selected,
                pack,
                eff_ly,
                in_opening_block,
                cad_kernel::KernelMat2D::projected(*mat4),
                do_rot,
                cos_a,
                sin_a,
                depth,
                w_min,
                g_min,
                g_max,
                min_island_area_cad,
                max_island_area_cad,
                &mut all_segs,
                &mut col_segs,
                &mut door_arcs,
                &mut opening_hints,
                &mut room_texts,
                &mut island_polys,
            );
            (cad_kernel::WalkControl::Continue, next_in_opening)
        },
    );
    if dag_cancelled {
        crate::cache_version::check_cancelled()?;
    }

    // Also incorporate native TArch walls/openings if decoded (reusing caller's predecoded report when provided)
    let owned_tarch;
    let tarch = match predecoded_tarch {
        Some(t) => t,
        None => {
            owned_tarch = decode_tarch_entities(doc);
            &owned_tarch
        }
    };
    let xf_pt = |p: [f64; 2]| -> [f64; 2] {
        if do_rot {
            let (rx, ry) = rot_xy(p[0], p[1], cos_a, sin_a);
            [rx, ry]
        } else {
            p
        }
    };
    for te in &tarch.entities {
        if !selected.is_empty() && !selected.contains(&te.layer.to_ascii_lowercase()) {
            continue;
        }
        match te.kind {
            TarchEntityKind::Wall => {
                if let (Some(st), Some(en)) = (te.start, te.end) {
                    let a = xf_pt(st);
                    let b = xf_pt(en);
                    let Some(thick) = te.thickness.filter(|v| v.is_finite() && *v > 0.) else { continue };
                    if let Some((_, n, _)) = canonical_dir(a, b) {
                        let hw = 0.5 * thick;
                        all_segs.push(RawSeg {
                            a: [a[0] + n[0] * hw, a[1] + n[1] * hw],
                            b: [b[0] + n[0] * hw, b[1] + n[1] * hw],
                            layer: te.layer.clone(),
                            is_wall_layer: true,
                            from_line: false,
                            curved_wall: false,
                        });
                        all_segs.push(RawSeg {
                            a: [a[0] - n[0] * hw, a[1] - n[1] * hw],
                            b: [b[0] - n[0] * hw, b[1] - n[1] * hw],
                            layer: te.layer.clone(),
                            is_wall_layer: true,
                            from_line: false,
                            curved_wall: false,
                        });
                    }
                }
            }
            TarchEntityKind::Opening => {
                if let Some(c) = te.center {
                    let p = xf_pt(c);
                    let Some(width) = te.width.filter(|v| v.is_finite() && *v > 0.) else { continue };
                    let hw = 0.5 * width;
                    opening_hints.push(OpeningHint {
                        bbox: [p[0] - hw, p[1] - hw, p[0] + hw, p[1] + hw],
                        center: p,
                        radius: hw,
                        seg: None,
                        span: Some(width),
                    });
                }
            }
            _ => {}
        }
    }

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
        cand_segs = indexed
            .into_iter()
            .take(budget.max_cand_segments)
            .map(|(_, s)| s)
            .collect();
    }

    if cand_segs.len() < 4 {
        return Ok(VirtualRoomsReport {
            unit_to_mm,
            unit_inferred,
            area_m2_unavailable_reason: unit_inferred.then_some("unit_inferred"),
            wall_pairs_detected: 0,
            virtual_bridges_inserted: 0,
            virtual_rooms: Vec::new(),
            virtual_rooms_total_area_m2: None,
            door_openings: Vec::new(),
            segments_filtered,
            door_openings_truncated: false,
            degradation,
        });
    }

    // ========================================================================
    // Step 1: Parallel Double-Line Wall Pair Detector
    // ========================================================================
    crate::cache_version::check_cancelled()?;
    let seg_dirs: Vec<Option<([f64; 2], [f64; 2], f64)>> = cand_segs
        .iter()
        .map(|s| canonical_dir(s.a, s.b))
        .collect();
    let seg_tree_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = cand_segs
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
        .collect();
    let seg_tree = RTree::bulk_load(seg_tree_items);

    let cos_ang_tol = 3.0_f64.to_radians().cos();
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
    let mut max_detected_wall_thick = 0.0_f64;
    let mut short_pair_cands: Vec<(usize, usize, f64, [f64; 2], [f64; 2], f64, f64, f64, f64)> =
        Vec::new();
    let mut step1_checks = 0u64;
    let mut step1_budget_hit = false;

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
            // Prefer matching same layer if both are non-zero named layers
            if !si.layer.eq_ignore_ascii_case(&sj.layer)
                && si.layer != "0"
                && sj.layer != "0"
                && !(si.is_wall_layer && sj.is_wall_layer)
            {
                continue;
            }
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
                confirmed_wall[i] = true;
                confirmed_wall[j] = true;
                wall_pairs_detected += 1;
                max_detected_wall_thick = max_detected_wall_thick.max(d_perp);
                push_wall_strip(
                    WallStrip {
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
            } else if overlap >= d_perp * 0.35
                && short_pair_cands.len() < budget.max_wall_strips
                && ((si.is_wall_layer && sj.is_wall_layer)
                    || (si.layer.eq_ignore_ascii_case(&sj.layer) && !is_non_wall_layer(&si.layer)))
            {
                short_pair_cands.push((i, j, d_perp, u_i, n_i, ov_lo, ov_hi, ni_off, nj_off));
            }
        }
    }

    // Second pass: promote short corner door nibs (>= 0.35 * d_perp) adjacent to corners/parallel walls
    let jamb_snap = (w_min * 0.4).max(15.0 * mm_to_unit);
    if !short_pair_cands.is_empty() && !step1_budget_hit {
        let confirmed_primary = confirmed_wall.clone();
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
        for (i, j, d_perp, u_i, n_i, ov_lo, ov_hi, ni_off, nj_off) in short_pair_cands {
            if step1_checks > budget.max_step1_checks {
                step1_budget_hit = true;
                break;
            }
            let si = &cand_segs[i];
            let sj = &cand_segs[j];
            let corner_adj = touches_confirmed_corner(si.a, u_i, &mut step1_checks)
                || touches_confirmed_corner(si.b, u_i, &mut step1_checks)
                || touches_confirmed_corner(sj.a, u_i, &mut step1_checks)
                || touches_confirmed_corner(sj.b, u_i, &mut step1_checks);
            if corner_adj {
                confirmed_wall[i] = true;
                confirmed_wall[j] = true;
                wall_pairs_detected += 1;
                max_detected_wall_thick = max_detected_wall_thick.max(d_perp);
                push_wall_strip(
                    WallStrip {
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
    let mut is_jamb_cap: Vec<bool> = vec![false; cand_segs.len()];
    let mut virtual_bridges: Vec<([f64; 2], [f64; 2])> = Vec::new();
    let mut single_line_mode = false;

    if wall_pairs_detected == 0 {
        let mut sl_indices: Vec<usize> = Vec::new();
        if !step1_budget_hit {
            let min_sl_len = (150.0 * mm_to_unit).max(w_min * 0.5);
            let cand_explicit_wall_count = cand_segs.iter().filter(|s| s.is_wall_layer).count();
            let has_arch_signal = cand_explicit_wall_count >= 3
                || room_texts
                    .iter()
                    .any(|rt| is_room_name_candidate(&rt.text) > 0)
                || !door_arcs.is_empty()
                || !opening_hints.is_empty();
            if has_arch_signal {
                let use_only_wall_layer = cand_explicit_wall_count >= 3;
                for (i, s) in cand_segs.iter().enumerate() {
                    if use_only_wall_layer && !s.is_wall_layer {
                        continue;
                    }
                    if (s.b[0] - s.a[0]).hypot(s.b[1] - s.a[1]) >= min_sl_len {
                        sl_indices.push(i);
                    }
                }
            }
        }
        if sl_indices.len() >= 3 {
            for &i in &sl_indices {
                confirmed_wall[i] = true;
            }
            single_line_door_bridges(
                &cand_segs,
                &sl_indices,
                snap_tol,
                g_min,
                g_max,
                &mut virtual_bridges,
            );
            single_line_mode = true;
        } else {
            let mut door_openings: Vec<DoorOpeningItem> = door_arcs
                .iter()
                .filter_map(|da| {
                    let w_mm = da.radius * unit_to_mm;
                    (w_mm.is_finite() && (500.0..=2600.0).contains(&w_mm)).then_some(
                        DoorOpeningItem {
                            clear_width_mm: r2(w_mm),
                            source: "door_arc",
                            xy: [r2(da.center[0]), r2(da.center[1])],
                        },
                    )
                })
                .collect();
            door_openings.sort_by(|a, b| a.clear_width_mm.total_cmp(&b.clear_width_mm));
            let total_doors = door_openings.len();
            let door_openings_truncated = total_doors > 256;
            if door_openings_truncated {
                degradation.push(format!(
                    "virtual_rooms_door_openings_truncated(kept=256,total={total_doors})"
                ));
                door_openings.truncate(256);
            }
            return Ok(VirtualRoomsReport {
                unit_to_mm,
                unit_inferred,
                area_m2_unavailable_reason: unit_inferred.then_some("unit_inferred"),
                wall_pairs_detected: 0,
                virtual_bridges_inserted: 0,
                virtual_rooms: Vec::new(),
                virtual_rooms_total_area_m2: None,
                door_openings,
                segments_filtered,
                door_openings_truncated,
                degradation,
            });
        }
    }

    if !single_line_mode {
    // Identify jamb caps (short perpendicular end-caps connecting paired wall ends)
    let confirmed_indices: Vec<usize> = (0..cand_segs.len()).filter(|&i| confirmed_wall[i]).collect();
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
            // Perpendicular to wall track (|dot| <= 0.2)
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
    let jamb_tree = RTree::bulk_load(jamb_tree_items);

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
    let track_cos_tol = 2.5_f64.to_radians().cos();
    let quant_dir = |u: [f64; 2]| -> (i32, i32) {
        ((u[0] * 10_000.0).round() as i32, (u[1] * 10_000.0).round() as i32)
    };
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
    let has_col_seg_near = |p0: [f64; 2], p1: [f64; 2]| -> bool {
        let tol = w_min.max(100.0 * mm_to_unit);
        let broad_pad = tol + w_max;
        let env = AABB::from_corners(
            [p0[0].min(p1[0]) - broad_pad, p0[1].min(p1[1]) - broad_pad],
            [p0[0].max(p1[0]) + broad_pad, p0[1].max(p1[1]) + broad_pad],
        );
        col_seg_tree.locate_in_envelope_intersecting(env).any(|nb| {
            let (ca, cb) = col_segs[nb.data];
            let cm = [0.5 * (ca[0] + cb[0]), 0.5 * (ca[1] + cb[1])];
            dist_pt_seg(ca, p0, p1) <= tol
                || dist_pt_seg(cb, p0, p1) <= tol
                || dist_pt_seg(cm, p0, p1) <= tol
                || dist_pt_seg(p0, ca, cb) <= tol
                || dist_pt_seg(p1, ca, cb) <= tol
        })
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
        let mid = [0.5 * (p0[0] + p1[0]), 0.5 * (p0[1] + p1[1])];
        let reach = g * 0.45 + w_max;
        let pad = reach.max(w_max * 1.2);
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
            let dc = (da.center[0] - p0[0])
                .hypot(da.center[1] - p0[1])
                .min((da.center[0] - p1[0]).hypot(da.center[1] - p1[1]))
                .min((da.center[0] - mid[0]).hypot(da.center[1] - mid[1]));
            let ds = (da.start_pt[0] - p0[0])
                .hypot(da.start_pt[1] - p0[1])
                .min((da.start_pt[0] - p1[0]).hypot(da.start_pt[1] - p1[1]));
            let de = (da.end_pt[0] - p0[0])
                .hypot(da.end_pt[1] - p0[1])
                .min((da.end_pt[0] - p1[0]).hypot(da.end_pt[1] - p1[1]));
            dc <= reach || ds <= w_max * 1.2 || de <= w_max * 1.2
        })
    };

    let has_opening_hint_near = |p0: [f64; 2], p1: [f64; 2], g: f64| -> bool {
        let mid = [0.5 * (p0[0] + p1[0]), 0.5 * (p0[1] + p1[1])];
        let reach = g * 0.55 + w_max;
        let broad_pad = reach.max(w_max * 1.5);
        let env = AABB::from_corners(
            [p0[0].min(p1[0]) - broad_pad, p0[1].min(p1[1]) - broad_pad],
            [p0[0].max(p1[0]) + broad_pad, p0[1].max(p1[1]) + broad_pad],
        );
        opening_hint_tree
            .locate_in_envelope_intersecting(env)
            .any(|nb| {
                let oh = &opening_hints[nb.data];
                if let Some(sp) = oh.span {
                    if sp < g * 0.42 || sp > g * 1.45 {
                        return false;
                    }
                }
                if let Some((sa, sb)) = oh.seg {
                    let end_tol = w_max * 1.2;
                    let d_end = (sa[0] - p0[0])
                        .hypot(sa[1] - p0[1])
                        .min((sa[0] - p1[0]).hypot(sa[1] - p1[1]))
                        .min((sb[0] - p0[0]).hypot(sb[1] - p0[1]))
                        .min((sb[0] - p1[0]).hypot(sb[1] - p1[1]));
                    let d_mid = (oh.center[0] - mid[0]).hypot(oh.center[1] - mid[1]);
                    d_end <= end_tol && d_mid <= reach + oh.radius
                } else {
                    dist_pt_seg(oh.center, p0, p1) <= w_max + oh.radius
                }
            })
    };

    let has_jamb_at = |pt: [f64; 2]| -> bool {
        let tol = jamb_snap * 1.5;
        let env = AABB::from_corners([pt[0] - tol, pt[1] - tol], [pt[0] + tol, pt[1] + tol]);
        jamb_tree.locate_in_envelope_intersecting(env).any(|nb| {
            let s = &cand_segs[nb.data];
            dist_pt_seg(pt, s.a, s.b) <= tol
        })
    };

    let mut bridge_strips: Vec<WallStrip> = Vec::new();

    'gap_loop: for (gi, gap) in all_gaps.iter().enumerate() {
        if gi.is_multiple_of(256) {
            crate::cache_version::check_cancelled()?;
        }
        if step2_ops > budget.max_step2_ops {
            step2_budget_hit = true;
            break;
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
            if oj == gi {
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
                || has_opening_hint_near(gap.p0, gap.p1, gap.span)
                || (has_jamb_at(gap.p0) && has_jamb_at(gap.p1))
        } else {
            // Sub-doorway colinear pocket (e.g. structural column interrupting a straight wall)
            (parallel_match.is_some()
                && (gap.span <= w_max * 0.6 || has_col_seg_near(gap.p0, gap.p1)))
                || (gap.span <= w_max * 0.4 && has_col_seg_near(gap.p0, gap.p1))
                || (has_jamb_at(gap.p0) && has_jamb_at(gap.p1) && gap.span <= w_max * 0.5)
        };

        if corroborated {
            virtual_bridges.push((gap.p0, gap.p1));
            if let Some((_, og)) = parallel_match {
                let otr = &tracks[og.track_idx];
                let dot = tr.u[0] * otr.u[0] + tr.u[1] * otr.u[1];
                let signed_n = if dot >= 0.0 { otr.n_off } else { -otr.n_off };
                bridge_strips.push(WallStrip {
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
                            || has_opening_hint_near(end_pt, hit_pt, dist)
                    } else {
                        // Structural column pocket or small wall-to-wall drafting clearance
                        dist <= w_max * 0.35
                            || (dist <= w_max
                                && (has_col_seg_near(end_pt, hit_pt) || has_jamb_at(end_pt)))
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

    let text_tree = RTree::bulk_load(
        room_texts
            .iter()
            .enumerate()
            .map(|(i, rt)| GeomWithData::new(Rectangle::from_corners(rt.xy, rt.xy), i))
            .collect::<Vec<_>>(),
    );

    // Extract closed 4-LINE / small stitched-segment obstacle cycles on column/wall layers into `island_polys`
    if col_segs.len() >= 3 {
        crate::cache_version::check_cancelled()?;
        let col_dropped = cap_segments_by_length(&mut col_segs, budget.max_aux_segments);
        if col_dropped > 0 {
            degradation.push(format!(
                "virtual_rooms_column_segment_cap_applied(kept={},dropped={col_dropped})",
                budget.max_aux_segments
            ));
        }
        let col_graph: Vec<([f64; 2], [f64; 2], bool)> =
            col_segs.iter().map(|&(a, b)| (a, b, false)).collect();
        let (col_faces, col_abort) = extract_planar_minimal_faces(&col_graph, snap_tol, min_seg_len);
        if let Some(reason) = col_abort {
            degradation.push(format!("virtual_rooms_column_faces_aborted({reason})"));
        }
        for (pts, _) in col_faces {
            let area = poly_signed_area(&pts).abs();
            if area >= min_island_area_cad && area <= max_island_area_cad {
                island_polys.push((pts, true));
            }
        }
    }
    let mut unconf_line_segs: Vec<([f64; 2], [f64; 2])> = cand_segs
        .iter()
        .enumerate()
        .filter(|&(i, s)| s.from_line && s.is_wall_layer && !confirmed_wall[i] && !is_jamb_cap[i])
        .map(|(_, s)| (s.a, s.b))
        .collect();
    if unconf_line_segs.len() >= 3 {
        crate::cache_version::check_cancelled()?;
        let unconf_dropped = cap_segments_by_length(&mut unconf_line_segs, budget.max_aux_segments);
        if unconf_dropped > 0 {
            degradation.push(format!(
                "virtual_rooms_island_segment_cap_applied(kept={},dropped={unconf_dropped})",
                budget.max_aux_segments
            ));
        }
        let unconf_line_graph: Vec<([f64; 2], [f64; 2], bool)> = unconf_line_segs
            .into_iter()
            .map(|(a, b)| (a, b, false))
            .collect();
        let (unconf_faces, unconf_abort) =
            extract_planar_minimal_faces(&unconf_line_graph, snap_tol, min_seg_len);
        if let Some(reason) = unconf_abort {
            degradation.push(format!("virtual_rooms_island_faces_aborted({reason})"));
        }
        for (pts, _) in unconf_faces {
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
                    island_polys.push((pts, false));
                }
            }
        }
    }

    // ========================================================================
    // Step 3: Planar Noding, Minimal Face Extraction, Containment Hierarchy & Subtraction
    // ========================================================================
    crate::cache_version::check_cancelled()?;
    let mut graph_segs: Vec<([f64; 2], [f64; 2], bool)> = Vec::new();
    for (i, s) in cand_segs.iter().enumerate() {
        if confirmed_wall[i] || is_jamb_cap[i] || s.curved_wall {
            graph_segs.push((s.a, s.b, false));
        }
    }
    for &(a, b) in &virtual_bridges {
        graph_segs.push((a, b, true));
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

    let (raw_faces, face_abort) = extract_planar_minimal_faces(&graph_segs, snap_tol, min_seg_len);
    if let Some(reason) = face_abort {
        degradation.push(format!("virtual_rooms_face_extraction_aborted({reason})"));
    }

    struct CandFace {
        pts: Vec<[f64; 2]>,
        vcount: usize,
        gross_area: f64,
        perim: f64,
        bb: [f64; 4],
        interior_pt: [f64; 2],
    }

    let mut cand_faces: Vec<CandFace> = Vec::with_capacity(raw_faces.len().min(budget.max_candidate_faces));
    for (ri, (pts_raw, vcount)) in raw_faces.into_iter().enumerate() {
        if ri.is_multiple_of(512) {
            crate::cache_version::check_cancelled()?;
        }
        let pts = ensure_ccw(pts_raw);
        let gross_area = poly_signed_area(&pts).abs();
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
            pts,
            vcount,
            gross_area,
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

    let strip_margin = (w_min * 0.12).max(5.0 * mm_to_unit);
    let wall_thick_ref = max_detected_wall_thick.max(w_min);
    let strip_polys: Vec<([f64; 4], Vec<[f64; 2]>)> = wall_strips
        .iter()
        .map(|ws| {
            let p = ws.to_ccw_poly();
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
    let point_in_any_wall_strip = |pt: [f64; 2]| -> bool {
        let env = AABB::from_corners(
            [pt[0] - strip_margin, pt[1] - strip_margin],
            [pt[0] + strip_margin, pt[1] + strip_margin],
        );
        strip_tree
            .locate_in_envelope_intersecting(env)
            .any(|nb| wall_strips[nb.data].contains_point(pt, strip_margin))
    };

    // Precompute island area, bbox, and interior point ONCE outside the room loop + index in R*-Tree.
    struct PrecompIsland<'a> {
        poly: &'a Vec<[f64; 2]>,
        area: f64,
        bb: [f64; 4],
        ic: [f64; 2],
    }
    let precomp_islands: Vec<PrecompIsland<'_>> = island_polys
        .iter()
        .filter_map(|(ipoly, _)| {
            let iarea = poly_signed_area(ipoly).abs();
            if iarea < min_island_area_cad {
                return None;
            }
            let ibb = poly_bbox(ipoly);
            let ic = poly_interior_point(ipoly);
            Some(PrecompIsland {
                poly: ipoly,
                area: iarea,
                bb: ibb,
                ic,
            })
        })
        .collect();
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
        pts: &'a [[f64; 2]],
        vcount: usize,
        net_area: f64,
        gross_area: f64,
        perim: f64,
        bb: [f64; 4],
        centroid: [f64; 2],
        direct_child_polys: Vec<&'a [[f64; 2]]>,
        enclosed_islands: Vec<&'a [[f64; 2]]>,
        subtracted_count: usize,
    }

    let mut kept_rooms: Vec<KeptRoom> = Vec::new();
    let mut overlay_work_used = 0u64;
    let mut faces_skipped_clip_cap = 0usize;
    let mut max_clips_seen = 0usize;
    for f in 0..nf {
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
        let overlapping_strips: Vec<&[[f64; 2]]> = strip_tree
            .locate_in_envelope_intersecting(f_env)
            .map(|nb| strip_polys[nb.data].1.as_slice())
            .collect();

        let pre_clip_count = child_polys.len() + overlapping_strips.len();
        if pre_clip_count > budget.max_clips_per_face {
            faces_skipped_clip_cap += 1;
            max_clips_seen = max_clips_seen.max(pre_clip_count);
            continue;
        }

        // Find strictly enclosed interior column/shaft islands NOT already inside a direct child face
        let mut enclosed_islands: Vec<&[[f64; 2]]> = Vec::new();
        let mut seen_island_keys: HashSet<(i64, i64, i64)> = HashSet::new();
        let mut island_cands: Vec<usize> = island_tree
            .locate_in_envelope_intersecting(f_env)
            .map(|nb| nb.data)
            .collect();
        island_cands.sort_unstable();
        for ii in island_cands {
            let isl = &precomp_islands[ii];
            let iarea = isl.area;
            if iarea >= cf.gross_area * 0.35 {
                continue;
            }
            let ibb = isl.bb;
            if ibb[0] < bb[0] - snap_tol
                || ibb[2] > bb[2] + snap_tol
                || ibb[1] < bb[1] - snap_tol
                || ibb[3] > bb[3] + snap_tol
            {
                continue;
            }
            let ic = isl.ic;
            if !point_in_poly(ic, &cf.pts) {
                continue;
            }
            if child_polys.iter().any(|cp| point_in_poly(ic, cp)) {
                continue;
            }
            let ipoly = isl.poly;
            let key = (
                (ic[0] / snap_tol.max(1e-3)).round() as i64,
                (ic[1] / snap_tol.max(1e-3)).round() as i64,
                (iarea / min_island_area_cad.max(1e-6)).round() as i64,
            );
            if seen_island_keys.insert(key) {
                enclosed_islands.push(ipoly);
            }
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
        base_clips.extend(overlapping_strips);

        let overlay_call_cost = |clips: &[&[[f64; 2]]]| -> u64 {
            let verts: usize = clips.iter().map(|c| c.len()).sum();
            1 + clips.len() as u64 + (verts as u64 / 4)
        };

        let need_base_pass = !base_clips.is_empty()
            && (enclosed_islands.is_empty() || child_polys.is_empty());
        let (area_after_walls_children, pt_base) = if !need_base_pass {
            (cf.gross_area, None)
        } else {
            let cost = overlay_call_cost(&base_clips);
            if overlay_work_used.saturating_add(cost) > budget.max_overlay_work {
                degradation.push(format!(
                    "virtual_rooms_overlay_budget_exceeded(processed={f},total={nf},budget={})",
                    budget.max_overlay_work
                ));
                break;
            }
            overlay_work_used = overlay_work_used.saturating_add(cost);
            overlay_difference_area_and_pt(&cf.pts, &base_clips, bb)
        };

        let (net_area_cad, pt_net) = if enclosed_islands.is_empty() {
            (area_after_walls_children, pt_base)
        } else {
            let mut all_clips = base_clips;
            all_clips.extend_from_slice(&enclosed_islands);
            let cost = overlay_call_cost(&all_clips);
            if overlay_work_used.saturating_add(cost) > budget.max_overlay_work {
                degradation.push(format!(
                    "virtual_rooms_overlay_budget_exceeded(processed={f},total={nf},budget={})",
                    budget.max_overlay_work
                ));
                break;
            }
            overlay_work_used = overlay_work_used.saturating_add(cost);
            overlay_difference_area_and_pt(&cf.pts, &all_clips, bb)
        };

        if net_area_cad < min_room_area_cad {
            continue;
        }

        // Discard annular wall-flesh rings and narrow wall strips after subtracting
        // directly-contained inner faces and wall strips.
        let net_perim_ratio = net_area_cad / cf.perim;
        if net_perim_ratio <= 0.75 * wall_thick_ref {
            continue;
        }
        let eroded_by_walls_or_children = !child_polys.is_empty()
            || (cf.gross_area - area_after_walls_children) > cf.gross_area * 0.25;
        if eroded_by_walls_or_children && net_perim_ratio <= 350.0 * mm_to_unit {
            continue;
        }

        let approx_width = 2.0 * net_area_cad / cf.perim;
        let sample_pt = pt_net.unwrap_or(cf.interior_pt);
        let inside_wall_strip = point_in_any_wall_strip(sample_pt);
        let narrow_strip = approx_width <= wall_thick_ref * 1.15;
        if inside_wall_strip && approx_width <= wall_thick_ref * 1.6 {
            continue;
        }
        if narrow_strip {
            let mut in_hits = 0usize;
            let mut total_checks = 0usize;
            for win in cf.pts.windows(2).take(16) {
                let mx = 0.5 * (win[0][0] + win[1][0]);
                let my = 0.5 * (win[0][1] + win[1][1]);
                let dx = win[1][0] - win[0][0];
                let dy = win[1][1] - win[0][1];
                let l = dx.hypot(dy);
                if l > 1e-6 {
                    let probe = [
                        mx - dy / l * (wall_thick_ref * 0.2),
                        my + dx / l * (wall_thick_ref * 0.2),
                    ];
                    total_checks += 1;
                    if point_in_any_wall_strip(probe) {
                        in_hits += 1;
                    }
                }
            }
            if total_checks > 0 && in_hits * 2 >= total_checks {
                continue;
            }
        }

        let centroid = sample_pt;
        let subtracted_count = child_polys.len() + enclosed_islands.len();
        kept_rooms.push(KeptRoom {
            pts: &cf.pts,
            vcount: cf.vcount,
            net_area: net_area_cad,
            gross_area: cf.gross_area,
            perim: cf.perim,
            bb,
            centroid,
            direct_child_polys: child_polys,
            enclosed_islands,
            subtracted_count,
        });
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
    for kr in kept_rooms {
        let bb = kr.bb;
        let centroid = kr.centroid;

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
            if !point_in_poly(rt.xy, kr.pts) {
                continue;
            }
            if kr.enclosed_islands.iter().any(|ip| point_in_poly(rt.xy, ip))
                || kr.direct_child_polys.iter().any(|cp| point_in_poly(rt.xy, cp))
            {
                continue;
            }
            let sc = is_room_name_candidate(&rt.text);
            let dist = (rt.xy[0] - centroid[0]).hypot(rt.xy[1] - centroid[1]);
            inside_texts.push((rt, sc, dist));
        }
        inside_texts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.2.total_cmp(&b.2)));

        let name = inside_texts
            .first()
            .filter(|t| t.1 > 0)
            .map(|t| t.0.text.clone());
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

        let mut holes: Vec<Vec<[f64; 2]>> =
            Vec::with_capacity(kr.direct_child_polys.len() + kr.enclosed_islands.len());
        for cp in &kr.direct_child_polys {
            holes.push(cp.iter().map(|p| [r2(p[0]), r2(p[1])]).collect());
        }
        for ip in &kr.enclosed_islands {
            holes.push(ip.iter().map(|p| [r2(p[0]), r2(p[1])]).collect());
        }

        virtual_rooms.push(VirtualRoom {
            id: virtual_rooms.len() + 1,
            name,
            labels,
            area_cad: r2(kr.net_area),
            gross_area_cad: r2(kr.gross_area),
            area_m2,
            perimeter_cad: r2(kr.perim),
            centroid: [r2(centroid[0]), r2(centroid[1])],
            bbox: [r2(bb[0]), r2(bb[1]), r2(bb[2]), r2(bb[3])],
            vertices: kr.pts.iter().map(|p| [r2(p[0]), r2(p[1])]).collect(),
            holes,
            virtual_bridges_used: kr.vcount,
            subtracted_islands: kr.subtracted_count,
            axis_location,
        });
    }

    let total_m2 = if unit_inferred || virtual_rooms.is_empty() {
        None
    } else {
        Some(r3(virtual_rooms
            .iter()
            .filter_map(|r| r.area_m2)
            .sum::<f64>()))
    };

    let mut door_openings: Vec<DoorOpeningItem> = Vec::new();
    for da in &door_arcs {
        let w_mm = da.radius * unit_to_mm;
        if w_mm.is_finite() && (500.0..=2600.0).contains(&w_mm) {
            door_openings.push(DoorOpeningItem {
                clear_width_mm: r2(w_mm),
                source: "door_arc",
                xy: [r2(da.center[0]), r2(da.center[1])],
            });
        }
    }
    let arc_opening_tree = RTree::bulk_load(
        door_openings
            .iter()
            .enumerate()
            .map(|(i, d)| GeomWithData::new(Rectangle::from_corners(d.xy, d.xy), i))
            .collect::<Vec<_>>(),
    );
    let mut bridge_openings: Vec<DoorOpeningItem> = Vec::new();
    for &(a, b) in &virtual_bridges {
        let w_mm = (b[0] - a[0]).hypot(b[1] - a[1]) * unit_to_mm;
        if w_mm.is_finite() && (500.0..=2600.0).contains(&w_mm) {
            let mid = [0.5 * (a[0] + b[0]), 0.5 * (a[1] + b[1])];
            let tol_cad = w_mm.max(600.0) * mm_to_unit;
            let env = AABB::from_corners(
                [mid[0] - tol_cad, mid[1] - tol_cad],
                [mid[0] + tol_cad, mid[1] + tol_cad],
            );
            // Avoid double-counting a doorway already represented by a nearby door swing arc.
            let near_arc = arc_opening_tree
                .locate_in_envelope_intersecting(env)
                .any(|nb| {
                    let d = &door_openings[nb.data];
                    ((d.xy[0] - mid[0]).hypot(d.xy[1] - mid[1]) * unit_to_mm) < w_mm.max(600.0)
                });
            if !near_arc {
                bridge_openings.push(DoorOpeningItem {
                    clear_width_mm: r2(w_mm),
                    source: "virtual_bridge",
                    xy: [r2(mid[0]), r2(mid[1])],
                });
            }
        }
    }
    door_openings.extend(bridge_openings);
    door_openings.sort_by(|a, b| a.clear_width_mm.total_cmp(&b.clear_width_mm));
    let total_doors = door_openings.len();
    let door_openings_truncated = total_doors > 256;
    if door_openings_truncated {
        degradation.push(format!(
            "virtual_rooms_door_openings_truncated(kept=256,total={total_doors})"
        ));
        door_openings.truncate(256);
    }

    Ok(VirtualRoomsReport {
        unit_to_mm,
        unit_inferred,
        area_m2_unavailable_reason: unit_inferred.then_some("unit_inferred"),
        wall_pairs_detected,
        virtual_bridges_inserted: virtual_bridges.len(),
        virtual_rooms,
        virtual_rooms_total_area_m2: total_m2,
        door_openings,
        segments_filtered,
        door_openings_truncated,
        degradation,
    })
}

/// Insert doorway bridges across free endpoints of single-line architectural walls
/// (arbitrary orientation + corner ray-cast, inspired by pdf2takeoff's `doorBridges`).
fn single_line_door_bridges(
    cand_segs: &[RawSeg],
    sl_indices: &[usize],
    snap_tol: f64,
    g_min: f64,
    g_max: f64,
    out_bridges: &mut Vec<([f64; 2], [f64; 2])>,
) {
    if sl_indices.len() < 2 {
        return;
    }
    let sl_snap = snap_tol.max(1e-3);
    let sl_tree = RTree::bulk_load(
        sl_indices
            .iter()
            .map(|&si| {
                let s = &cand_segs[si];
                GeomWithData::new(
                    Rectangle::from_corners(
                        [s.a[0].min(s.b[0]), s.a[1].min(s.b[1])],
                        [s.a[0].max(s.b[0]), s.a[1].max(s.b[1])],
                    ),
                    si,
                )
            })
            .collect::<Vec<_>>(),
    );

    // Collect degree-1 free endpoints (not touching any other wall segment within `sl_snap`).
    let mut free_ends: Vec<(usize, [f64; 2], [f64; 2])> = Vec::new();
    for &si in sl_indices {
        let s = &cand_segs[si];
        let dx = s.b[0] - s.a[0];
        let dy = s.b[1] - s.a[1];
        let len = dx.hypot(dy);
        if len <= sl_snap * 2.0 {
            continue;
        }
        let ux = dx / len;
        let uy = dy / len;
        for (pt, out_dir) in [(s.a, [-ux, -uy]), (s.b, [ux, uy])] {
            let env = AABB::from_corners(
                [pt[0] - sl_snap, pt[1] - sl_snap],
                [pt[0] + sl_snap, pt[1] + sl_snap],
            );
            let touches_other = sl_tree.locate_in_envelope_intersecting(env).any(|nb| {
                let oi = nb.data;
                if oi == si {
                    return false;
                }
                let os = &cand_segs[oi];
                dist_pt_seg(pt, os.a, os.b) <= sl_snap
            });
            if !touches_other {
                free_ends.push((si, pt, out_dir));
            }
        }
    }
    if free_ends.is_empty() {
        return;
    }

    free_ends.sort_by(|a, b| {
        a.1[0]
            .total_cmp(&b.1[0])
            .then_with(|| a.1[1].total_cmp(&b.1[1]))
            .then_with(|| a.2[0].total_cmp(&b.2[0]))
            .then_with(|| a.2[1].total_cmp(&b.2[1]))
    });

    let sl_g_min = g_min * 0.85;
    let cos_face = 15.0_f64.to_radians().cos();

    let seg_crosses_open_interior =
        |p0: [f64; 2], p1: [f64; 2], skip_a: usize, skip_b: usize| -> bool {
            let env = AABB::from_corners(
                [p0[0].min(p1[0]) - sl_snap, p0[1].min(p1[1]) - sl_snap],
                [p0[0].max(p1[0]) + sl_snap, p0[1].max(p1[1]) + sl_snap],
            );
            let d = [p1[0] - p0[0], p1[1] - p0[1]];
            sl_tree.locate_in_envelope_intersecting(env).any(|nb| {
                let oi = nb.data;
                if oi == skip_a || oi == skip_b {
                    return false;
                }
                let os = &cand_segs[oi];
                let s = [os.b[0] - os.a[0], os.b[1] - os.a[1]];
                let denom = d[0] * s[1] - d[1] * s[0];
                if denom.abs() < 1e-8 {
                    return false;
                }
                let qp = [os.a[0] - p0[0], os.a[1] - p0[1]];
                let t = (qp[0] * s[1] - qp[1] * s[0]) / denom;
                let u = (qp[0] * d[1] - qp[1] * d[0]) / denom;
                t > 0.05 && t < 0.95 && (-0.02..=1.02).contains(&u)
            })
        };

    // Pass 1: Facing free wall ends (arbitrary angle, <= 15 deg deviation)
    let mut pairs: Vec<(f64, usize, usize)> = Vec::new();
    for i in 0..free_ends.len() {
        let (sa, pa, da) = free_ends[i];
        for j in (i + 1)..free_ends.len() {
            let (sb, pb, db) = free_ends[j];
            if sa == sb {
                continue;
            }
            let vx = pb[0] - pa[0];
            let vy = pb[1] - pa[1];
            let dist = vx.hypot(vy);
            if dist < sl_g_min || dist > g_max {
                continue;
            }
            let inv_d = 1.0 / dist;
            let ux = vx * inv_d;
            let uy = vy * inv_d;
            if da[0] * ux + da[1] * uy >= cos_face
                && -(db[0] * ux + db[1] * uy) >= cos_face
                && !seg_crosses_open_interior(pa, pb, sa, sb)
            {
                pairs.push((dist, i, j));
            }
        }
    }
    pairs.sort_by(|a, b| {
        a.0.total_cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });

    let mut used = vec![false; free_ends.len()];
    for (_, i, j) in pairs {
        if used[i] || used[j] {
            continue;
        }
        used[i] = true;
        used[j] = true;
        out_bridges.push((free_ends[i].1, free_ends[j].1));
    }

    // Pass 2: Corner doorway ray-cast from remaining unused free wall ends into another wall
    for (idx, &(sa, pa, da)) in free_ends.iter().enumerate() {
        if used[idx] {
            continue;
        }
        let r1 = [pa[0] + da[0] * g_max, pa[1] + da[1] * g_max];
        let pad = sl_snap * 2.0;
        let ray_env = AABB::from_corners(
            [pa[0].min(r1[0]) - pad, pa[1].min(r1[1]) - pad],
            [pa[0].max(r1[0]) + pad, pa[1].max(r1[1]) + pad],
        );
        let mut best: Option<(f64, usize, [f64; 2])> = None;
        for nb in sl_tree.locate_in_envelope_intersecting(ray_env) {
            let oi = nb.data;
            if oi == sa {
                continue;
            }
            let os = &cand_segs[oi];
            let s = [os.b[0] - os.a[0], os.b[1] - os.a[1]];
            let slen = s[0].hypot(s[1]);
            if slen <= 1e-6 {
                continue;
            }
            let cos_par = (da[0] * s[0] + da[1] * s[1]).abs() / slen;
            if cos_par > 0.7 {
                continue;
            }
            let denom = da[0] * s[1] - da[1] * s[0];
            if denom.abs() < 1e-8 {
                continue;
            }
            let qp = [os.a[0] - pa[0], os.a[1] - pa[1]];
            let t = (qp[0] * s[1] - qp[1] * s[0]) / denom;
            let u = (qp[0] * da[1] - qp[1] * da[0]) / denom;
            if t >= sl_g_min && t <= g_max && (-0.02..=1.02).contains(&u) {
                let hit = [pa[0] + da[0] * t, pa[1] + da[1] * t];
                if best.map(|b| t < b.0).unwrap_or(true) {
                    best = Some((t, oi, hit));
                }
            }
        }
        if let Some((_, oi, hit)) = best {
            if !seg_crosses_open_interior(pa, hit, sa, oi) {
                used[idx] = true;
                out_bridges.push((pa, hit));
            }
        }
    }
}

pub fn extract_virtual_rooms_rs(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    axis_grid: Option<&AxisGrid>,
) -> Result<VirtualRoomsReport, String> {
    let (doc, _, _) = load_cached_doc(Path::new(path_str))?;
    extract_virtual_rooms_from_doc(&doc, path_str, layout_arg, auto_rotate, axis_grid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{Arc, Line, LwPolyline, LwVertex, Text};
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
            let (area, sample) = overlay_difference_area_and_pt(&outer, &[&hole], poly_bbox(&outer));
            assert!((area - 84.).abs() < 1e-6);
            let [x, y] = sample.unwrap().map(|v| v - offset);
            assert!(x > 0. && x < 10. && y > 0. && y < 10.);
            assert!(x < 3. || x > 7. || y < 3. || y > 7.);
        }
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
            Text::with_value("主卧".to_string(), Vector3::new(1800.0, 1500.0, 0.0))
                .with_height(180.0),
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
            Text::with_value("办公区".to_string(), Vector3::new(1500.0, 8000.0, 0.0))
                .with_height(250.0),
        ))
        .unwrap();
        doc.add_entity(EntityType::Text(
            Text::with_value("核心筒".to_string(), Vector3::new(4500.0, 4800.0, 0.0))
                .with_height(250.0),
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
        let err = crate::mcp_stdio::with_request(Some(flag), || {
            extract_virtual_rooms_from_doc(&doc, "cancel.dxf", "Model", false, None)
        })
        .expect_err("pre-cancelled request must abort cleanly");
        assert!(err.contains("Cancelled"), "unexpected err: {err}");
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
            Text::with_value("斜角办公室".to_string(), Vector3::new(2200.0, 2600.0, 0.0))
                .with_height(250.0),
        ))
        .unwrap();

        let rep = extract_virtual_rooms_from_doc(&doc, "chamfer.dxf", "Model", false, None).unwrap();
        assert_eq!(rep.virtual_rooms.len(), 1, "rooms={:?}", rep.virtual_rooms);
        let r = &rep.virtual_rooms[0];
        assert_eq!(r.name.as_deref(), Some("斜角办公室"));
        assert!((r.area_m2.unwrap() - 28.0).abs() < 0.05, "room={:?}", r);
        assert_eq!(r.virtual_bridges_used, 1);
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
            Text::with_value("101 会议室".to_string(), Vector3::new(1200.0, 4200.0, 0.0))
                .with_height(260.0),
        ))
        .unwrap();

        let rep = extract_virtual_rooms_from_doc(&doc, "axes_room.dxf", "Model", false, None).unwrap();
        assert_eq!(rep.virtual_rooms.len(), 1, "rooms={:?}", rep.virtual_rooms);
        let r = &rep.virtual_rooms[0];
        assert_eq!(r.name.as_deref(), Some("101 会议室"));
        assert!((r.area_m2.unwrap() - 48.0).abs() < 0.05, "room={:?}", r);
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
            Text::with_value("左室".to_string(), Vector3::new(1400.0, 1500.0, 0.0)).with_height(200.0),
        )).unwrap();
        doc.add_entity(EntityType::Text(
            Text::with_value("右室".to_string(), Vector3::new(4400.0, 1500.0, 0.0)).with_height(200.0),
        )).unwrap();

        let rep = extract_virtual_rooms_from_doc(&doc, "split_col.dxf", "Model", false, None).unwrap();
        assert_eq!(rep.virtual_rooms.len(), 2, "rooms={:?}", rep.virtual_rooms);
        let names: Vec<&str> = rep.virtual_rooms.iter().filter_map(|r| r.name.as_deref()).collect();
        assert!(names.contains(&"左室") && names.contains(&"右室"), "names={names:?}");
        for r in &rep.virtual_rooms {
            assert!((r.area_m2.unwrap() - 8.88).abs() < 0.25, "room={:?}", r);
        }
    }
}
