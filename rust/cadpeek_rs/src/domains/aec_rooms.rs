//! AEC Double-Line Wall Virtual Doorway Closure & Room Usable Floor Area (D1).
//!
//! Solves architectural room area takeoff on real-world double-line walls with open
//! `500..2600 mm` doorway/window gaps:
//! 1. Detects parallel double-line wall pairs (`w ∈ [60, 500] mm`, overlap `>= 1.5 w`).
//! 2. Bridges colinear facing doorway gaps (corroborated by parallel track gaps, jamb caps,
//!    door swing `ARC`s, or door/window `INSERT`/TArch openings) with virtual closure segments.
//! 3. Nodes the combined wall + virtual-bridge planar graph, extracts minimal bounded interior
//!    room faces via a planar half-edge rotation system, filters out wall-thickness strips,
//!    subtracts interior column/shaft islands via `i_overlay`, and binds interior room labels
//!    and `AxisGrid` engineering coordinates.

use crate::domains::aec::AxisGrid;
use crate::domains::tarch::{decode_tarch_entities, TarchEntityKind};
use crate::render::load_cached_doc;
use crate::{
    build_layer_states, check_block_expand, compute_block_bboxes, detect_ucs_deg,
    entity_is_visible, ocs_to_wcs_xy, resolve_active_layout, rot_xy, BlockExpandGuard,
    DrawingScaleContext, MAX_BLOCK_DEPTH,
};
use acadrust::{CadDocument, EntityType};
use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::float::overlay::FloatOverlay;
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::f64::consts::TAU;
use std::path::Path;

#[derive(Debug, Clone, Serialize)]
pub struct VirtualRoom {
    pub id: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub labels: Vec<String>,
    pub area_cad: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area_m2: Option<f64>,
    pub perimeter_cad: f64,
    pub centroid: [f64; 2],
    pub bbox: [f64; 4],
    pub vertices: Vec<[f64; 2]>,
    pub virtual_bridges_used: usize,
    pub subtracted_islands: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub axis_location: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct VirtualRoomsReport {
    pub unit_to_mm: f64,
    pub unit_inferred: bool,
    pub wall_pairs_detected: usize,
    pub virtual_bridges_inserted: usize,
    pub virtual_rooms: Vec<VirtualRoom>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub virtual_rooms_total_area_m2: Option<f64>,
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
    clips: &[Vec<[f64; 2]>],
    bb: [f64; 4],
) -> (f64, Option<[f64; 2]>) {
    let ox = bb[0];
    let oy = bb[1];
    let subj: Vec<Vec<[f64; 2]>> = vec![subj_ccw
        .iter()
        .map(|p| [p[0] - ox, p[1] - oy])
        .collect()];
    let raw_clips: Vec<Vec<[f64; 2]>> = clips
        .iter()
        .filter(|c| c.len() >= 3)
        .map(|c| {
            let mut v: Vec<[f64; 2]> = c.iter().map(|p| [p[0] - ox, p[1] - oy]).collect();
            if poly_signed_area(&v) < 0.0 {
                v.reverse();
            }
            v
        })
        .collect();
    if raw_clips.is_empty() {
        return (poly_signed_area(subj_ccw).abs(), None);
    }
    let clip_union = crate::scene_ir::union_polygons_i64(&raw_clips);
    if clip_union.is_empty() {
        return (poly_signed_area(subj_ccw).abs(), None);
    }
    let mut clip_oriented: Vec<Vec<[f64; 2]>> = Vec::new();
    for sh in clip_union {
        for (ri, ring) in sh.into_iter().enumerate() {
            if ring.len() < 3 {
                continue;
            }
            let mut r = ring;
            let want_pos = ri == 0;
            let sa = poly_signed_area(&r);
            if (want_pos && sa < 0.0) || (!want_pos && sa > 0.0) {
                r.reverse();
            }
            clip_oriented.push(r);
        }
    }
    let shapes = FloatOverlay::<[f64; 2], i64>::from_subj_and_clip(&subj, &clip_oriented)
        .overlay(OverlayRule::Difference, FillRule::NonZero);
    let mut sum_net = 0.0_f64;
    let mut best_shell: Option<(f64, Vec<[f64; 2]>)> = None;
    for sh in shapes {
        if sh.is_empty() {
            continue;
        }
        let mut a = poly_signed_area(&sh[0]).abs();
        for hole in &sh[1..] {
            a -= poly_signed_area(hole).abs();
        }
        let a_pos = a.max(0.0);
        sum_net += a_pos;
        if best_shell.as_ref().map(|b| a_pos > b.0).unwrap_or(true) && sh[0].len() >= 3 {
            let shell_world: Vec<[f64; 2]> =
                sh[0].iter().map(|p| [p[0] + ox, p[1] + oy]).collect();
            best_shell = Some((a_pos, shell_world));
        }
    }
    let pt = best_shell.map(|(_, shell)| poly_interior_point(&shell));
    (sum_net, pt)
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
        || layer.contains('轴')
        || layer.contains("标注")
        || layer.contains("尺寸")
        || layer.contains("文字")
        || layer.contains("家具")
        || layer.contains("门窗")
        || layer.contains("填充")
        || layer.contains("图框")
        || layer.contains("标高");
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
    let up = name.to_ascii_uppercase();
    if up.contains("DOOR")
        || up.contains("WIN")
        || up.contains("MEN")
        || up.contains("CHUANG")
        || up.contains("OPENING")
        || name.contains('门')
        || name.contains('窗')
    {
        return true;
    }
    // Common Chinese door/window codes like M0921, M1021, FM1221, C1518
    let b = up.as_bytes();
    if b.len() >= 4 && b.len() <= 8 {
        let starts_mc = (b[0] == b'M' || b[0] == b'C') && b[1].is_ascii_digit();
        let starts_fm = b.len() >= 5
            && (up.starts_with("FM") || up.starts_with("LM") || up.starts_with("TC"))
            && b[2].is_ascii_digit();
        if starts_mc || starts_fm {
            return true;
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

fn poly_signed_area(pts: &[[f64; 2]]) -> f64 {
    if pts.len() < 3 {
        return 0.0;
    }
    // Shift by first vertex to prevent catastrophic cancellation on large geodetic coords (e.g., CGCS2000).
    let (ox, oy) = (pts[0][0], pts[0][1]);
    let mut sum = 0.0_f64;
    let n = pts.len();
    for i in 0..n {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        let ax = a[0] - ox;
        let ay = a[1] - oy;
        let bx = b[0] - ox;
        let by = b[1] - oy;
        sum += ax * by - bx * ay;
    }
    0.5 * sum
}

fn poly_perimeter(pts: &[[f64; 2]]) -> f64 {
    if pts.len() < 2 {
        return 0.0;
    }
    let mut p = 0.0_f64;
    let n = pts.len();
    for i in 0..n {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        p += (b[0] - a[0]).hypot(b[1] - a[1]);
    }
    p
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
    let a = poly_signed_area(pts);
    if a.abs() <= 1e-12 || pts.is_empty() {
        let bb = poly_bbox(pts);
        return [0.5 * (bb[0] + bb[2]), 0.5 * (bb[1] + bb[3])];
    }
    let (ox, oy) = (pts[0][0], pts[0][1]);
    let mut cx = 0.0_f64;
    let mut cy = 0.0_f64;
    let n = pts.len();
    for i in 0..n {
        let p0 = pts[i];
        let p1 = pts[(i + 1) % n];
        let x0 = p0[0] - ox;
        let y0 = p0[1] - oy;
        let x1 = p1[0] - ox;
        let y1 = p1[1] - oy;
        let cross = x0 * y1 - x1 * y0;
        cx += (x0 + x1) * cross;
        cy += (y0 + y1) * cross;
    }
    [ox + cx / (6.0 * a), oy + cy / (6.0 * a)]
}

#[inline]
fn point_in_poly(pt: [f64; 2], poly: &[[f64; 2]]) -> bool {
    crate::scene_ir::point_in_polygon(pt[0], pt[1], poly)
}

/// Find a guaranteed interior sample point of a simple polygon (centroid if inside, otherwise
/// scanline midpoint across bbox).
fn poly_interior_point(poly: &[[f64; 2]]) -> [f64; 2] {
    let c = poly_centroid(poly);
    if point_in_poly(c, poly) {
        return c;
    }
    let bb = poly_bbox(poly);
    for frac in [0.5, 0.35, 0.65, 0.25, 0.75] {
        let y = bb[1] + frac * (bb[3] - bb[1]);
        let mut xs = Vec::new();
        let n = poly.len();
        for i in 0..n {
            let a = poly[i];
            let b = poly[(i + 1) % n];
            if (a[1] <= y && b[1] > y) || (b[1] <= y && a[1] > y) {
                let x = a[0] + (y - a[1]) * (b[0] - a[0]) / (b[1] - a[1]);
                xs.push(x);
            }
        }
        xs.sort_by(|a, b| a.total_cmp(b));
        for pair in xs.chunks_exact(2) {
            let cand = [0.5 * (pair[0] + pair[1]), y];
            if point_in_poly(cand, poly) {
                return cand;
            }
        }
    }
    c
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

#[inline]
fn dist_pt_seg(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let l2 = dx * dx + dy * dy;
    if l2 <= 1e-18 {
        return (p[0] - a[0]).hypot(p[1] - a[1]);
    }
    let t = (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / l2).clamp(0.0, 1.0);
    (p[0] - (a[0] + t * dx)).hypot(p[1] - (a[1] + t * dy))
}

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

fn text_visual_anchor_wcs(t: &acadrust::entities::Text) -> (f64, f64) {
    use acadrust::entities::{TextHorizontalAlignment, TextVerticalAlignment};
    let ap_valid = t.alignment_point.filter(|ap| {
        ap.x.abs() > 1e-6
            || ap.y.abs() > 1e-6
            || (t.insertion_point.x.abs() <= 1e-6 && t.insertion_point.y.abs() <= 1e-6)
    });
    let pt = match t.horizontal_alignment {
        TextHorizontalAlignment::Center
        | TextHorizontalAlignment::Middle
        | TextHorizontalAlignment::Right => ap_valid.unwrap_or(t.insertion_point),
        TextHorizontalAlignment::Aligned | TextHorizontalAlignment::Fit => {
            if let Some(ap) = ap_valid {
                acadrust::Vector3::new(
                    0.5 * (t.insertion_point.x + ap.x),
                    0.5 * (t.insertion_point.y + ap.y),
                    t.insertion_point.z,
                )
            } else {
                t.insertion_point
            }
        }
        _ => {
            if matches!(
                t.vertical_alignment,
                TextVerticalAlignment::Top | TextVerticalAlignment::Middle
            ) {
                ap_valid.unwrap_or(t.insertion_point)
            } else {
                t.insertion_point
            }
        }
    };
    ocs_to_wcs_xy(t.normal, pt.x, pt.y, pt.z)
}

/// Union-find for vertex snapping.
struct UnionFind {
    parent: Vec<usize>,
}

impl UnionFind {
    fn new(n: usize) -> Self {
        Self {
            parent: (0..n).collect(),
        }
    }
    fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            let p = self.parent[x];
            self.parent[x] = self.parent[p];
            x = p;
        }
        x
    }
    fn union(&mut self, a: usize, b: usize) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra != rb {
            if ra < rb {
                self.parent[rb] = ra;
            } else {
                self.parent[ra] = rb;
            }
        }
    }
}

/// Node planar segments (split at pairwise crossings & T-junctions), snap vertices within `snap_tol`,
/// peel degree-1 dangling twigs, and extract minimal bounded CCW faces via half-edge rotation.
/// Each returned face is `(ccw_vertices_world, virtual_edge_count)`.
fn extract_planar_minimal_faces(
    segs_world: &[([f64; 2], [f64; 2], bool)],
    snap_tol: f64,
    min_seg_len: f64,
) -> Vec<(Vec<[f64; 2]>, usize)> {
    if segs_world.len() < 3 {
        return Vec::new();
    }
    // Local origin translation for numerical stability on large coordinates (e.g., CGCS2000).
    let (mut ox, mut oy) = (0.0_f64, 0.0_f64);
    for &(a, b, _) in segs_world {
        ox += a[0] + b[0];
        oy += a[1] + b[1];
    }
    let denom = (segs_world.len() * 2) as f64;
    ox /= denom;
    oy /= denom;

    let local_segs: Vec<([f64; 2], [f64; 2], bool)> = segs_world
        .iter()
        .filter_map(|&(a, b, is_virt)| {
            let la = [a[0] - ox, a[1] - oy];
            let lb = [b[0] - ox, b[1] - oy];
            if (lb[0] - la[0]).hypot(lb[1] - la[1]) > min_seg_len {
                Some((la, lb, is_virt))
            } else {
                None
            }
        })
        .collect();

    let n = local_segs.len();
    if n < 3 {
        return Vec::new();
    }

    // 1. RTree-accelerated segment noding (split at intersections and T-junctions)
    let rtree_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = local_segs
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
        .collect();
    let tree = RTree::bulk_load(rtree_items);
    let mut splits: Vec<Vec<f64>> = vec![Vec::new(); n];
    let t_eps = 1e-5;
    let margin = snap_tol.max(min_seg_len);

    let project_point_to_seg = |p: [f64; 2], a: [f64; 2], b: [f64; 2]| -> Option<f64> {
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let l2 = dx * dx + dy * dy;
        if l2 <= min_seg_len * min_seg_len {
            return None;
        }
        let t = ((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / l2;
        if t <= t_eps || t >= 1.0 - t_eps {
            return None;
        }
        let px = a[0] + t * dx;
        let py = a[1] + t * dy;
        if (p[0] - px).hypot(p[1] - py) <= margin {
            Some(t)
        } else {
            None
        }
    };

    for i in 0..n {
        let (a, b, _) = local_segs[i];
        let env = AABB::from_corners(
            [a[0].min(b[0]) - margin, a[1].min(b[1]) - margin],
            [a[0].max(b[0]) + margin, a[1].max(b[1]) + margin],
        );
        for nb in tree.locate_in_envelope_intersecting(env) {
            let j = nb.data;
            if j <= i {
                continue;
            }
            let (c, d, _) = local_segs[j];
            // Endpoint-on-segment T-junctions
            if let Some(t) = project_point_to_seg(c, a, b) {
                splits[i].push(t);
            }
            if let Some(t) = project_point_to_seg(d, a, b) {
                splits[i].push(t);
            }
            if let Some(t) = project_point_to_seg(a, c, d) {
                splits[j].push(t);
            }
            if let Some(t) = project_point_to_seg(b, c, d) {
                splits[j].push(t);
            }
            // Proper segment-segment crossing
            let r = [b[0] - a[0], b[1] - a[1]];
            let s = [d[0] - c[0], d[1] - c[1]];
            let rxs = r[0] * s[1] - r[1] * s[0];
            let rlen = r[0].hypot(r[1]);
            let slen = s[0].hypot(s[1]);
            if rxs.abs() > 1e-8 * rlen * slen {
                let qp = [c[0] - a[0], c[1] - a[1]];
                let t = (qp[0] * s[1] - qp[1] * s[0]) / rxs;
                let u = (qp[0] * r[1] - qp[1] * r[0]) / rxs;
                if t > t_eps && t < 1.0 - t_eps && u > -1e-4 && u < 1.0 + 1e-4 {
                    splits[i].push(t);
                }
                if u > t_eps && u < 1.0 - t_eps && t > -1e-4 && t < 1.0 + 1e-4 {
                    splits[j].push(u);
                }
            }
        }
    }

    // Build split sub-segments
    let mut sub_segs: Vec<([f64; 2], [f64; 2], bool)> = Vec::with_capacity(n * 2);
    for (i, &(a, b, is_virt)) in local_segs.iter().enumerate() {
        let sp = &mut splits[i];
        if sp.is_empty() {
            sub_segs.push((a, b, is_virt));
            continue;
        }
        sp.sort_by(|x, y| x.total_cmp(y));
        let mut prev_t = 0.0_f64;
        for &t in sp.iter() {
            if t - prev_t > t_eps {
                let p0 = [a[0] + prev_t * (b[0] - a[0]), a[1] + prev_t * (b[1] - a[1])];
                let p1 = [a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1])];
                if (p1[0] - p0[0]).hypot(p1[1] - p0[1]) > min_seg_len {
                    sub_segs.push((p0, p1, is_virt));
                }
                prev_t = t;
            }
        }
        if 1.0 - prev_t > t_eps {
            let p0 = [a[0] + prev_t * (b[0] - a[0]), a[1] + prev_t * (b[1] - a[1])];
            if (b[0] - p0[0]).hypot(b[1] - p0[1]) > min_seg_len {
                sub_segs.push((p0, b, is_virt));
            }
        }
    }

    // 2. Snap nearby endpoints into unified vertices via spatial grid + UnionFind
    let mut raw_pts: Vec<[f64; 2]> = Vec::with_capacity(sub_segs.len() * 2);
    for &(a, b, _) in &sub_segs {
        raw_pts.push(a);
        raw_pts.push(b);
    }
    let cell = snap_tol.max(1e-4);
    let mut grid: HashMap<(i64, i64), Vec<usize>> = HashMap::new();
    let mut uf = UnionFind::new(raw_pts.len());
    for (idx, &p) in raw_pts.iter().enumerate() {
        let gx = (p[0] / cell).floor() as i64;
        let gy = (p[1] / cell).floor() as i64;
        for dx in -1..=1 {
            for dy in -1..=1 {
                if let Some(bucket) = grid.get(&(gx + dx, gy + dy)) {
                    for &other in bucket {
                        let q = raw_pts[other];
                        if (p[0] - q[0]).hypot(p[1] - q[1]) <= snap_tol {
                            uf.union(idx, other);
                        }
                    }
                }
            }
        }
        grid.entry((gx, gy)).or_default().push(idx);
    }

    // Compute canonical vertex coordinates per cluster
    let mut root_to_vid: HashMap<usize, usize> = HashMap::new();
    let mut sum_xy: Vec<([f64; 2], usize)> = Vec::new();
    let mut pt_vid: Vec<usize> = vec![0; raw_pts.len()];
    for i in 0..raw_pts.len() {
        let r = uf.find(i);
        let vid = *root_to_vid.entry(r).or_insert_with(|| {
            let id = sum_xy.len();
            sum_xy.push(([0.0, 0.0], 0));
            id
        });
        sum_xy[vid].0[0] += raw_pts[i][0];
        sum_xy[vid].0[1] += raw_pts[i][1];
        sum_xy[vid].1 += 1;
        pt_vid[i] = vid;
    }
    let verts: Vec<[f64; 2]> = sum_xy
        .into_iter()
        .map(|(s, c)| [s[0] / c as f64, s[1] / c as f64])
        .collect();

    // Deduplicate undirected edges (prefer real edge over virtual if both exist)
    let mut edge_map: HashMap<(usize, usize), bool> = HashMap::new();
    for (si, &(_, _, is_virt)) in sub_segs.iter().enumerate() {
        let u = pt_vid[si * 2];
        let v = pt_vid[si * 2 + 1];
        if u == v {
            continue;
        }
        let key = if u < v { (u, v) } else { (v, u) };
        edge_map
            .entry(key)
            .and_modify(|v_flag| *v_flag = *v_flag && is_virt)
            .or_insert(is_virt);
    }

    // 3. Iteratively peel degree-1 dangling edges
    let mut adj: Vec<Vec<(usize, bool)>> = vec![Vec::new(); verts.len()];
    for (&(u, v), &is_virt) in &edge_map {
        adj[u].push((v, is_virt));
        adj[v].push((u, is_virt));
    }
    let mut deg: Vec<usize> = adj.iter().map(|a| a.len()).collect();
    let mut alive_edge: HashSet<(usize, usize)> = edge_map.keys().copied().collect();
    let mut queue: Vec<usize> = (0..verts.len()).filter(|&v| deg[v] == 1).collect();
    while let Some(u) = queue.pop() {
        if deg[u] != 1 {
            continue;
        }
        for &(w, _) in &adj[u] {
            let key = if u < w { (u, w) } else { (w, u) };
            if alive_edge.remove(&key) {
                deg[u] = deg[u].saturating_sub(1);
                deg[w] = deg[w].saturating_sub(1);
                if deg[w] == 1 {
                    queue.push(w);
                }
            }
        }
    }

    // 4. Build polar-sorted outgoing half-edge lists at each vertex
    let mut out_edges: Vec<Vec<(usize, f64, bool)>> = vec![Vec::new(); verts.len()];
    for &(u, v) in &alive_edge {
        let is_virt = *edge_map.get(&(u, v)).unwrap_or(&false);
        let pu = verts[u];
        let pv = verts[v];
        let ang_uv = (pv[1] - pu[1]).atan2(pv[0] - pu[0]);
        let ang_vu = (pu[1] - pv[1]).atan2(pu[0] - pv[0]);
        out_edges[u].push((v, ang_uv, is_virt));
        out_edges[v].push((u, ang_vu, is_virt));
    }
    for list in &mut out_edges {
        list.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    }

    // 5. Trace all minimal faces via half-edge rotation
    let mut visited: HashSet<(usize, usize)> = HashSet::new();
    let mut faces: Vec<(Vec<[f64; 2]>, usize)> = Vec::new();
    let max_steps = alive_edge.len().min(2000) + 4;

    for u0 in 0..verts.len() {
        for &(v0, _, is_virt0) in &out_edges[u0] {
            if visited.contains(&(u0, v0)) {
                continue;
            }
            let mut cur_u = u0;
            let mut cur_v = v0;
            let mut cur_virt = is_virt0;
            let mut ring_vids: Vec<usize> = Vec::new();
            let mut virt_count = 0usize;
            let mut closed_ok = false;

            for _ in 0..max_steps {
                if !visited.insert((cur_u, cur_v)) {
                    break;
                }
                ring_vids.push(cur_u);
                if cur_virt {
                    virt_count += 1;
                }
                if cur_v == u0 && ring_vids.len() >= 3 {
                    closed_ok = true;
                    break;
                }
                let list = &out_edges[cur_v];
                let d = list.len();
                if d < 2 {
                    break;
                }
                let Some(back_idx) = list.iter().position(|&(nb, _, _)| nb == cur_u) else {
                    break;
                };
                // Previous edge in CCW polar order gives minimal CCW interior faces (signed area > 0).
                let next_idx = (back_idx + d - 1) % d;
                let (next_v, _, next_virt) = list[next_idx];
                cur_u = cur_v;
                cur_v = next_v;
                cur_virt = next_virt;
            }

            if !closed_ok || ring_vids.len() < 3 {
                continue;
            }
            let pts_world: Vec<[f64; 2]> = ring_vids
                .iter()
                .map(|&vid| [verts[vid][0] + ox, verts[vid][1] + oy])
                .collect();
            if poly_signed_area(&pts_world) > 0.0 {
                faces.push((pts_world, virt_count));
            }
        }
    }

    faces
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

/// Extract virtual enclosed rooms from parallel double-line walls with open doorways
/// directly from an already-loaded `CadDocument`.
pub fn extract_virtual_rooms_from_doc(
    doc: &CadDocument,
    file_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    axis_grid: Option<&AxisGrid>,
) -> Result<VirtualRoomsReport, String> {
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
    let ctx_unit_to_mm = crate::v7_bridge::active_project_context()
        .and_then(|c| c.base_unit)
        .and_then(|u| match u.trim().to_ascii_lowercase().as_str() {
            "mm" | "millimeter" | "millimeters" => Some(1.0),
            "cm" | "centimeter" | "centimeters" => Some(10.0),
            "dm" | "decimeter" | "decimeters" => Some(100.0),
            "m" | "meter" | "meters" => Some(1000.0),
            "in" | "inch" | "inches" => Some(25.4),
            "ft" | "foot" | "feet" => Some(304.8),
            _ => None,
        });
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
        parent_layer: &str,
        mat: [f64; 6],
        do_rot: bool,
        cos_a: f64,
        sin_a: f64,
        depth: usize,
        stack: &mut Vec<String>,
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
    ) {
        if depth > MAX_BLOCK_DEPTH || !entity_is_visible(e, layer_states) {
            return;
        }
        let raw_ly = e.common().layer.as_str();
        let layer = if raw_ly == "0" && !parent_layer.is_empty() {
            parent_layer.to_string()
        } else {
            raw_ly.to_string()
        };
        let xform = |x: f64, y: f64| -> [f64; 2] {
            let wx = mat[0] * x + mat[1] * y + mat[4];
            let wy = mat[2] * x + mat[3] * y + mat[5];
            if do_rot {
                let (rx, ry) = rot_xy(wx, wy, cos_a, sin_a);
                [rx, ry]
            } else {
                [wx, wy]
            }
        };
        let scale_mag = 0.5 * (mat[0].hypot(mat[2]) + mat[1].hypot(mat[3])).max(1e-9);
        let common = e.common();
        let sem_layer = crate::v7_bridge::resolve_active_semantic_layer(
            &layer,
            Some(common.color.approximate_index()),
            common.line_weight.millimeters(),
            if common.linetype.is_empty() {
                None
            } else {
                Some(common.linetype.as_str())
            },
            None,
        );
        let sem_is_wall = sem_layer
            .as_deref()
            .map(|s| s.eq_ignore_ascii_case("wall"))
            .unwrap_or(false);
        if sem_is_wall {
            crate::rule_telemetry::record_hit("aec_rooms.semantic_layer_wall_override");
        }
        let is_wall_ly = is_explicit_wall_layer(&layer) || sem_is_wall;
        let non_wall_ly = !sem_is_wall && is_non_wall_layer(&layer);

        match e {
            EntityType::Line(ln) => {
                let is_col = is_column_or_shaft_layer(&layer);
                let a = xform(ln.start.x, ln.start.y);
                let b = xform(ln.end.x, ln.end.y);
                if is_col {
                    if (b[0] - a[0]).hypot(b[1] - a[1]) >= w_min * 0.25 {
                        col_segs.push((a, b));
                    }
                } else if !non_wall_ly || is_wall_ly {
                    if (b[0] - a[0]).hypot(b[1] - a[1]) >= w_min * 0.4 {
                        all_segs.push(RawSeg {
                            a,
                            b,
                            layer,
                            is_wall_layer: is_wall_ly,
                            from_line: true,
                        });
                    }
                }
            }
            EntityType::LwPolyline(lp) => {
                let pts: Vec<[f64; 2]> = lp
                    .vertices
                    .iter()
                    .map(|v| {
                        let (wx, wy) =
                            ocs_to_wcs_xy(lp.normal, v.location.x, v.location.y, lp.elevation);
                        xform(wx, wy)
                    })
                    .collect();
                if pts.len() >= 2 {
                    let is_col = is_column_or_shaft_layer(&layer);
                    if lp.is_closed && pts.len() >= 3 {
                        let area = poly_signed_area(&pts).abs();
                        if area >= min_island_area && area <= max_island_area && (!non_wall_ly || is_col) {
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
                                });
                            }
                        }
                    }
                }
            }
            EntityType::Polyline2D(p2) => {
                let pts: Vec<[f64; 2]> = p2
                    .vertices
                    .iter()
                    .map(|v| {
                        let (wx, wy) =
                            ocs_to_wcs_xy(p2.normal, v.location.x, v.location.y, p2.elevation);
                        xform(wx, wy)
                    })
                    .collect();
                let closed = p2.flags.is_closed();
                if pts.len() >= 2 {
                    let is_col = is_column_or_shaft_layer(&layer);
                    if closed && pts.len() >= 3 {
                        let area = poly_signed_area(&pts).abs();
                        if area >= min_island_area && area <= max_island_area && (!non_wall_ly || is_col) {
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
                                });
                            }
                        }
                    }
                }
            }
            EntityType::Arc(arc) => {
                let r = arc.radius.abs() * scale_mag;
                let sweep = (arc.end_angle - arc.start_angle).rem_euclid(TAU);
                let sweep_deg = sweep.to_degrees();
                if r >= g_min * 0.4 && r <= g_max * 1.25 && (25.0..=190.0).contains(&sweep_deg) {
                    let (cx, cy) =
                        ocs_to_wcs_xy(arc.normal, arc.center.x, arc.center.y, arc.center.z);
                    let sx = cx + arc.radius * arc.start_angle.cos();
                    let sy = cy + arc.radius * arc.start_angle.sin();
                    let ex = cx + arc.radius * arc.end_angle.cos();
                    let ey = cy + arc.radius * arc.end_angle.sin();
                    door_arcs.push(DoorArc {
                        center: xform(cx, cy),
                        radius: r,
                        start_pt: xform(sx, sy),
                        end_pt: xform(ex, ey),
                    });
                }
            }
            EntityType::Text(t) => {
                let txt = decode_ctx.decode_text(&t.value, "").trim().to_string();
                if !txt.is_empty() {
                    let (ax, ay) = text_visual_anchor_wcs(t);
                    room_texts.push(RoomText {
                        text: txt,
                        xy: xform(ax, ay),
                    });
                }
            }
            EntityType::MText(m) => {
                let txt = decode_ctx.strip_mtext(&m.value, "").trim().to_string();
                if !txt.is_empty() {
                    room_texts.push(RoomText {
                        text: txt,
                        xy: xform(m.insertion_point.x, m.insertion_point.y),
                    });
                }
            }
            other if cad_kernel::is_insert(other) => {
                let ins = cad_kernel::as_insert(other).unwrap();
                for att in &ins.attributes {
                    if !att.flags.invisible {
                        let txt = decode_ctx.extract_attrib_text(doc, att, "").trim().to_string();
                        if !txt.is_empty() {
                            let use_ap = (att.horizontal_alignment
                                != acadrust::entities::HorizontalAlignment::Left
                                || att.vertical_alignment
                                    != acadrust::entities::VerticalAlignment::Baseline)
                                && (att.alignment_point.x.abs() > 1e-6
                                    || att.alignment_point.y.abs() > 1e-6);
                            let pt = if use_ap {
                                att.alignment_point
                            } else {
                                att.insertion_point
                            };
                            room_texts.push(RoomText {
                                text: txt,
                                xy: xform(pt.x, pt.y),
                            });
                        }
                    }
                }
                let is_open_blk = is_opening_name(&ins.block_name) || is_opening_name(&layer);
                if is_open_blk {
                    let p = xform(ins.insert_point.x, ins.insert_point.y);
                    let pad = g_min * 0.5;
                    opening_hints.push(OpeningHint {
                        bbox: [p[0] - pad, p[1] - pad, p[0] + pad, p[1] + pad],
                    });
                }
                if check_block_expand(depth, &ins.block_name, stack) != BlockExpandGuard::Allow {
                    return;
                }
                if let Some(br) = cad_kernel::resolve_insert_block(doc, ins) {
                    let (cells, _) = cad_kernel::expand_insert_cells_se3(
                        ins,
                        br.base_point,
                        None,
                        cad_kernel::MAX_MINSERT_DIM,
                    );
                    // If this INSERT is a door/window block, still scan its arcs for door swings
                    // but do NOT push its internal door leaf strokes as wall segments.
                    stack.push(ins.block_name.clone());
                    let child_parent_layer = if is_open_blk { "DOOR" } else { layer.as_str() };
                    for cell in cells.into_iter().take(256) {
                        let cur = cad_kernel::compose_mat2d(mat, cell.mat2d());
                        for &bh in &br.entity_handles {
                            if let Some(be) = doc.get_entity(bh) {
                                visit_aec_entity(
                                    doc,
                                    decode_ctx,
                                    be,
                                    layer_states,
                                    child_parent_layer,
                                    cur,
                                    do_rot,
                                    cos_a,
                                    sin_a,
                                    depth + 1,
                                    stack,
                                    w_min,
                                    g_min,
                                    g_max,
                                    min_island_area,
                                    max_island_area,
                                    all_segs,
                                    col_segs,
                                    door_arcs,
                                    opening_hints,
                                    room_texts,
                                    island_polys,
                                );
                            }
                        }
                    }
                    stack.pop();
                }
            }
            _ => {}
        }
    }

    let id_mat = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut stack = Vec::with_capacity(8);
    for &e in &ents {
        visit_aec_entity(
            doc,
            &decode_ctx,
            e,
            &layer_states,
            "",
            id_mat,
            do_rot,
            cos_a,
            sin_a,
            0,
            &mut stack,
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
    }

    // Also incorporate native TArch walls/openings if decoded
    let tarch = decode_tarch_entities(doc);
    let xf_pt = |p: [f64; 2]| -> [f64; 2] {
        if do_rot {
            let (rx, ry) = rot_xy(p[0], p[1], cos_a, sin_a);
            [rx, ry]
        } else {
            p
        }
    };
    for te in &tarch.entities {
        match te.kind {
            TarchEntityKind::Wall => {
                if let (Some(st), Some(en)) = (te.start, te.end) {
                    let a = xf_pt(st);
                    let b = xf_pt(en);
                    let thick = te.thickness.unwrap_or(200.0 * mm_to_unit).clamp(w_min, w_max);
                    if let Some((_, n, _)) = canonical_dir(a, b) {
                        let hw = 0.5 * thick;
                        all_segs.push(RawSeg {
                            a: [a[0] + n[0] * hw, a[1] + n[1] * hw],
                            b: [b[0] + n[0] * hw, b[1] + n[1] * hw],
                            layer: te.layer.clone(),
                            is_wall_layer: true,
                            from_line: false,
                        });
                        all_segs.push(RawSeg {
                            a: [a[0] - n[0] * hw, a[1] - n[1] * hw],
                            b: [b[0] - n[0] * hw, b[1] - n[1] * hw],
                            layer: te.layer.clone(),
                            is_wall_layer: true,
                            from_line: false,
                        });
                    }
                }
            }
            TarchEntityKind::Opening => {
                if let Some(c) = te.center {
                    let p = xf_pt(c);
                    let hw = 0.5 * te.width.unwrap_or(900.0 * mm_to_unit);
                    opening_hints.push(OpeningHint {
                        bbox: [p[0] - hw, p[1] - hw, p[0] + hw, p[1] + hw],
                    });
                }
            }
            _ => {}
        }
    }

    // If huge drawing with explicit wall layers, focus on explicit wall layers to keep runtime crisp.
    let explicit_wall_count = all_segs.iter().filter(|s| s.is_wall_layer).count();
    let cand_segs: Vec<RawSeg> = if explicit_wall_count >= 4 && all_segs.len() > 4000 {
        all_segs.into_iter().filter(|s| s.is_wall_layer).collect()
    } else if all_segs.len() > 16_000 {
        // Keep longest 16,000 segments to bound worst-case complexity
        let mut indexed: Vec<(f64, RawSeg)> = all_segs
            .into_iter()
            .map(|s| ((s.b[0] - s.a[0]).hypot(s.b[1] - s.a[1]), s))
            .collect();
        indexed.sort_by(|a, b| b.0.total_cmp(&a.0));
        indexed.into_iter().take(16_000).map(|(_, s)| s).collect()
    } else {
        all_segs
    };

    if cand_segs.len() < 4 {
        return Ok(VirtualRoomsReport {
            unit_to_mm,
            unit_inferred,
            wall_pairs_detected: 0,
            virtual_bridges_inserted: 0,
            virtual_rooms: Vec::new(),
            virtual_rooms_total_area_m2: None,
        });
    }

    // ========================================================================
    // Step 1: Parallel Double-Line Wall Pair Detector
    // ========================================================================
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
    let mut wall_pairs_detected = 0usize;
    let mut max_detected_wall_thick = 0.0_f64;
    let mut short_pair_cands: Vec<(usize, usize, f64, [f64; 2], [f64; 2], f64, f64, f64, f64)> =
        Vec::new();

    for i in 0..cand_segs.len() {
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
                wall_strips.push(WallStrip {
                    u: u_i,
                    n: n_i,
                    t_min: ov_lo,
                    t_max: ov_hi,
                    n_min: ni_off.min(nj_off),
                    n_max: ni_off.max(nj_off),
                });
            } else if overlap >= d_perp * 0.35
                && ((si.is_wall_layer && sj.is_wall_layer)
                    || (si.layer.eq_ignore_ascii_case(&sj.layer) && !is_non_wall_layer(&si.layer)))
            {
                short_pair_cands.push((i, j, d_perp, u_i, n_i, ov_lo, ov_hi, ni_off, nj_off));
            }
        }
    }

    // Second pass: promote short corner door nibs (>= 0.35 * d_perp) adjacent to corners/parallel walls
    let jamb_snap = (w_min * 0.4).max(15.0 * mm_to_unit);
    if !short_pair_cands.is_empty() {
        let confirmed_primary = confirmed_wall.clone();
        let touches_confirmed_corner = |pt: [f64; 2], u_ref: [f64; 2]| -> bool {
            let env = AABB::from_corners(
                [pt[0] - jamb_snap * 1.6, pt[1] - jamb_snap * 1.6],
                [pt[0] + jamb_snap * 1.6, pt[1] + jamb_snap * 1.6],
            );
            seg_tree.locate_in_envelope_intersecting(env).any(|nb| {
                let k = nb.data;
                if !confirmed_primary[k] {
                    return false;
                }
                let Some((uk, _, _)) = seg_dirs[k] else {
                    return false;
                };
                let sk = &cand_segs[k];
                let d = dist_pt_seg(pt, sk.a, sk.b);
                d <= jamb_snap * 1.5
                    && ((uk[0] * u_ref[0] + uk[1] * u_ref[1]).abs() < 0.35
                        || (uk[0] * u_ref[0] + uk[1] * u_ref[1]).abs() > 0.95)
            })
        };
        for (i, j, d_perp, u_i, n_i, ov_lo, ov_hi, ni_off, nj_off) in short_pair_cands {
            let si = &cand_segs[i];
            let sj = &cand_segs[j];
            let corner_adj = touches_confirmed_corner(si.a, u_i)
                || touches_confirmed_corner(si.b, u_i)
                || touches_confirmed_corner(sj.a, u_i)
                || touches_confirmed_corner(sj.b, u_i);
            if corner_adj {
                confirmed_wall[i] = true;
                confirmed_wall[j] = true;
                wall_pairs_detected += 1;
                max_detected_wall_thick = max_detected_wall_thick.max(d_perp);
                wall_strips.push(WallStrip {
                    u: u_i,
                    n: n_i,
                    t_min: ov_lo,
                    t_max: ov_hi,
                    n_min: ni_off.min(nj_off),
                    n_max: ni_off.max(nj_off),
                });
            }
        }
    }

    if wall_pairs_detected == 0 {
        return Ok(VirtualRoomsReport {
            unit_to_mm,
            unit_inferred,
            wall_pairs_detected: 0,
            virtual_bridges_inserted: 0,
            virtual_rooms: Vec::new(),
            virtual_rooms_total_area_m2: None,
        });
    }

    // Identify jamb caps (short perpendicular end-caps connecting paired wall ends)
    let mut is_jamb_cap: Vec<bool> = vec![false; cand_segs.len()];
    let confirmed_indices: Vec<usize> = (0..cand_segs.len()).filter(|&i| confirmed_wall[i]).collect();
    for i in 0..cand_segs.len() {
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
        }
        if touches_a && touches_b {
            is_jamb_cap[i] = true;
        }
    }

    // ========================================================================
    // Step 2: Colinear Wall Track Clustering & Virtual Doorway Bridging
    // ========================================================================
    struct WallTrack {
        u: [f64; 2],
        n: [f64; 2],
        n_off: f64,
        /// Merged projection intervals `(t_lo, t_hi, p_lo, p_hi)` sorted by `t_lo`
        spans: Vec<(f64, f64, [f64; 2], [f64; 2])>,
    }

    let mut tracks: Vec<WallTrack> = Vec::new();
    let track_n_tol = (w_min * 0.2).max(12.0 * mm_to_unit);
    let track_cos_tol = 2.5_f64.to_radians().cos();

    for &idx in &confirmed_indices {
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

        let found = tracks.iter_mut().find(|tr| {
            let dot = tr.u[0] * u[0] + tr.u[1] * u[1];
            dot.abs() >= track_cos_tol && {
                let signed_n = if dot >= 0.0 { n_off } else { -n_off };
                (tr.n_off - signed_n).abs() <= track_n_tol
            }
        });
        if let Some(tr) = found {
            // Project onto track's canonical frame
            let t0p = s.a[0] * tr.u[0] + s.a[1] * tr.u[1];
            let t1p = s.b[0] * tr.u[0] + s.b[1] * tr.u[1];
            let span = if t0p <= t1p {
                (t0p, t1p, s.a, s.b)
            } else {
                (t1p, t0p, s.b, s.a)
            };
            tr.spans.push(span);
        } else {
            tracks.push(WallTrack {
                u,
                n,
                n_off,
                spans: vec![(t_lo, t_hi, p_lo, p_hi)],
            });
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

    // Collect candidate colinear gaps across tracks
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
            if g >= g_min && g <= g_max {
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

    let has_door_arc_near = |p0: [f64; 2], p1: [f64; 2], g: f64| -> bool {
        let mid = [0.5 * (p0[0] + p1[0]), 0.5 * (p0[1] + p1[1])];
        let reach = g * 0.45 + w_max;
        door_arcs.iter().any(|da| {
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

    let has_opening_hint_near = |p0: [f64; 2], p1: [f64; 2]| -> bool {
        let gx0 = p0[0].min(p1[0]) - w_max;
        let gy0 = p0[1].min(p1[1]) - w_max;
        let gx1 = p0[0].max(p1[0]) + w_max;
        let gy1 = p0[1].max(p1[1]) + w_max;
        opening_hints.iter().any(|oh| {
            oh.bbox[2] >= gx0 && oh.bbox[0] <= gx1 && oh.bbox[3] >= gy0 && oh.bbox[1] <= gy1
        })
    };

    let has_jamb_at = |pt: [f64; 2]| -> bool {
        cand_segs
            .iter()
            .enumerate()
            .filter(|&(i, _)| is_jamb_cap[i])
            .any(|(_, s)| dist_pt_seg(pt, s.a, s.b) <= jamb_snap * 1.5)
    };

    let mut virtual_bridges: Vec<([f64; 2], [f64; 2])> = Vec::new();
    let mut bridge_strips: Vec<WallStrip> = Vec::new();

    for (gi, gap) in all_gaps.iter().enumerate() {
        let tr = &tracks[gap.track_idx];
        // Check parallel track gap (the opposite wall face of the same double-line wall!)
        let parallel_match = all_gaps.iter().enumerate().find(|&(oj, og)| {
            if oj == gi || og.track_idx == gap.track_idx {
                return false;
            }
            let otr = &tracks[og.track_idx];
            let dot = tr.u[0] * otr.u[0] + tr.u[1] * otr.u[1];
            if dot.abs() < track_cos_tol {
                return false;
            }
            let signed_n = if dot >= 0.0 { otr.n_off } else { -otr.n_off };
            let dn = (tr.n_off - signed_n).abs();
            if dn < w_min || dn > w_max {
                return false;
            }
            let (ot0, ot1) = if dot >= 0.0 {
                (og.t0, og.t1)
            } else {
                (-og.t1, -og.t0)
            };
            (ot0 - gap.t0).abs() <= w_max * 1.3 && (ot1 - gap.t1).abs() <= w_max * 1.3
        });

        let corroborated = parallel_match.is_some()
            || has_door_arc_near(gap.p0, gap.p1, gap.span)
            || has_opening_hint_near(gap.p0, gap.p1)
            || (has_jamb_at(gap.p0) && has_jamb_at(gap.p1));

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
                // Continuous opposite wall face across doorway gap
                for (oi, otr) in tracks.iter().enumerate() {
                    if oi == gap.track_idx {
                        continue;
                    }
                    let dot = tr.u[0] * otr.u[0] + tr.u[1] * otr.u[1];
                    if dot.abs() < track_cos_tol {
                        continue;
                    }
                    let signed_n = if dot >= 0.0 { otr.n_off } else { -otr.n_off };
                    let dn = (tr.n_off - signed_n).abs();
                    if dn < w_min || dn > w_max {
                        continue;
                    }
                    let covered = otr.spans.iter().any(|&(st0, st1, _, _)| {
                        let (ot0, ot1) = if dot >= 0.0 { (st0, st1) } else { (-st1, -st0) };
                        let ov = ot1.min(gap.t1) - ot0.max(gap.t0);
                        ov >= gap.span * 0.5
                    });
                    if covered {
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

    // T-junction corner doorway bridging: free wall track end facing a perpendicular wall
    // across a doorway gap corroborated by a door arc or opening block.
    let mut t_junction_bridges: Vec<(usize, f64, f64)> = Vec::new();
    for (ti, tr) in tracks.iter().enumerate() {
        for &(t_lo, t_hi, p_lo, p_hi) in &tr.spans {
            for (end_pt, dir_sign) in [(p_lo, -1.0_f64), (p_hi, 1.0_f64)] {
                let ray_dir = [tr.u[0] * dir_sign, tr.u[1] * dir_sign];
                // Skip if end_pt already touches another confirmed wall (perpendicular wall)
                let already_connected = confirmed_indices.iter().any(|&ci| {
                    let cs = &cand_segs[ci];
                    if let Some((cu, _, _)) = seg_dirs[ci] {
                        (cu[0] * tr.u[0] + cu[1] * tr.u[1]).abs() < 0.3
                            && dist_pt_seg(end_pt, cs.a, cs.b) <= jamb_snap * 1.5
                    } else {
                        false
                    }
                });
                if already_connected {
                    continue;
                }
                let _ = (t_lo, t_hi);
                // Cast ray along ray_dir in [g_min, g_max] to find nearest perpendicular confirmed wall
                let mut best_hit: Option<(f64, [f64; 2])> = None;
                for &ci in &confirmed_indices {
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
                    if t_ray >= g_min
                        && t_ray <= g_max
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
                    if has_door_arc_near(end_pt, hit_pt, dist)
                        || has_opening_hint_near(end_pt, hit_pt)
                    {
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
    for &(ti, bt_lo, bt_hi) in &t_junction_bridges {
        let tr = &tracks[ti];
        let b_span = (bt_hi - bt_lo).max(1e-6);
        for (oi, otr) in tracks.iter().enumerate() {
            if oi == ti {
                continue;
            }
            let dot = tr.u[0] * otr.u[0] + tr.u[1] * otr.u[1];
            if dot.abs() < track_cos_tol {
                continue;
            }
            let signed_n = if dot >= 0.0 { otr.n_off } else { -otr.n_off };
            let dn = (tr.n_off - signed_n).abs();
            if dn < w_min || dn > w_max {
                continue;
            }
            let overlaps_other_bridge = t_junction_bridges.iter().any(|&(oti, ob_lo, ob_hi)| {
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

    wall_strips.extend(bridge_strips);

    let snap_tol = (w_min * 0.15).clamp(2.0 * mm_to_unit, 20.0 * mm_to_unit);
    let min_seg_len = (1.0 * mm_to_unit).max(1e-5);

    // Extract closed 4-LINE / small stitched-segment obstacle cycles on column/wall layers into `island_polys`
    if col_segs.len() >= 3 {
        let col_graph: Vec<([f64; 2], [f64; 2], bool)> =
            col_segs.iter().map(|&(a, b)| (a, b, false)).collect();
        for (pts, _) in extract_planar_minimal_faces(&col_graph, snap_tol, min_seg_len) {
            let area = poly_signed_area(&pts).abs();
            if area >= min_island_area_cad && area <= max_island_area_cad {
                island_polys.push((pts, true));
            }
        }
    }
    let unconf_line_graph: Vec<([f64; 2], [f64; 2], bool)> = cand_segs
        .iter()
        .enumerate()
        .filter(|&(i, s)| s.from_line && !confirmed_wall[i] && !is_jamb_cap[i])
        .map(|(_, s)| (s.a, s.b, false))
        .collect();
    if unconf_line_graph.len() >= 3 {
        for (pts, _) in extract_planar_minimal_faces(&unconf_line_graph, snap_tol, min_seg_len) {
            let area = poly_signed_area(&pts).abs();
            if area >= min_island_area_cad && area <= max_island_area_cad {
                let bb = poly_bbox(&pts);
                let has_text_inside = room_texts.iter().any(|rt| {
                    rt.xy[0] >= bb[0]
                        && rt.xy[0] <= bb[2]
                        && rt.xy[1] >= bb[1]
                        && rt.xy[1] <= bb[3]
                        && point_in_poly(rt.xy, &pts)
                });
                let has_opening_inside = opening_hints.iter().any(|oh| {
                    oh.bbox[2] >= bb[0]
                        && oh.bbox[0] <= bb[2]
                        && oh.bbox[3] >= bb[1]
                        && oh.bbox[1] <= bb[3]
                });
                if !has_text_inside && !has_opening_inside {
                    island_polys.push((pts, false));
                }
            }
        }
    }

    // ========================================================================
    // Step 3: Planar Noding, Minimal Face Extraction, Containment Hierarchy & Subtraction
    // ========================================================================
    let mut graph_segs: Vec<([f64; 2], [f64; 2], bool)> = Vec::new();
    for (i, s) in cand_segs.iter().enumerate() {
        if confirmed_wall[i] || is_jamb_cap[i] {
            graph_segs.push((s.a, s.b, false));
        }
    }
    for &(a, b) in &virtual_bridges {
        graph_segs.push((a, b, true));
    }

    let raw_faces = extract_planar_minimal_faces(&graph_segs, snap_tol, min_seg_len);

    struct CandFace {
        pts: Vec<[f64; 2]>,
        vcount: usize,
        gross_area: f64,
        perim: f64,
        bb: [f64; 4],
        interior_pt: [f64; 2],
    }

    let mut cand_faces: Vec<CandFace> = Vec::with_capacity(raw_faces.len());
    for (pts_raw, vcount) in raw_faces {
        let pts = ensure_ccw(pts_raw);
        let gross_area = poly_signed_area(&pts).abs();
        if gross_area < min_island_area_cad {
            continue;
        }
        let perim = poly_perimeter(&pts);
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

    // Build strict geometric containment hierarchy across ALL positive-area candidate faces.
    let nf = cand_faces.len();
    let mut contains: Vec<Vec<bool>> = vec![vec![false; nf]; nf];
    for f in 0..nf {
        let f_bb = cand_faces[f].bb;
        for c in 0..nf {
            if c == f || cand_faces[c].gross_area >= cand_faces[f].gross_area - min_island_area_cad * 0.1 {
                continue;
            }
            let c_bb = cand_faces[c].bb;
            if c_bb[0] < f_bb[0] - snap_tol
                || c_bb[2] > f_bb[2] + snap_tol
                || c_bb[1] < f_bb[1] - snap_tol
                || c_bb[3] > f_bb[3] + snap_tol
            {
                continue;
            }
            if point_in_poly(cand_faces[c].interior_pt, &cand_faces[f].pts) {
                contains[f][c] = true;
            }
        }
    }

    let mut direct_children: Vec<Vec<usize>> = vec![Vec::new(); nf];
    for f in 0..nf {
        for c in 0..nf {
            if !contains[f][c] {
                continue;
            }
            let has_mid = (0..nf).any(|m| m != f && m != c && contains[f][m] && contains[m][c]);
            if !has_mid {
                direct_children[f].push(c);
            }
        }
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

    struct KeptRoom {
        pts: Vec<[f64; 2]>,
        vcount: usize,
        net_area: f64,
        perim: f64,
        bb: [f64; 4],
        centroid: [f64; 2],
        direct_child_polys: Vec<Vec<[f64; 2]>>,
        enclosed_islands: Vec<Vec<[f64; 2]>>,
        subtracted_count: usize,
    }

    let mut kept_rooms: Vec<KeptRoom> = Vec::new();
    for f in 0..nf {
        let cf = &cand_faces[f];
        if cf.gross_area < min_room_area_cad {
            continue;
        }
        let bb = cf.bb;
        let child_polys: Vec<Vec<[f64; 2]>> = direct_children[f]
            .iter()
            .map(|&ci| cand_faces[ci].pts.clone())
            .collect();
        let overlapping_strips: Vec<Vec<[f64; 2]>> = strip_polys
            .iter()
            .filter(|(sbb, _)| {
                sbb[2] >= bb[0] - snap_tol
                    && sbb[0] <= bb[2] + snap_tol
                    && sbb[3] >= bb[1] - snap_tol
                    && sbb[1] <= bb[3] + snap_tol
            })
            .map(|(_, sp)| sp.clone())
            .collect();

        // Find strictly enclosed interior column/shaft islands NOT already inside a direct child face
        let mut enclosed_islands: Vec<Vec<[f64; 2]>> = Vec::new();
        let mut seen_island_keys: HashSet<(i64, i64, i64)> = HashSet::new();
        for (ipoly, _is_col) in &island_polys {
            let iarea = poly_signed_area(ipoly).abs();
            if iarea >= cf.gross_area * 0.35 || iarea < min_island_area_cad {
                continue;
            }
            let ibb = poly_bbox(ipoly);
            if ibb[0] < bb[0] - snap_tol
                || ibb[2] > bb[2] + snap_tol
                || ibb[1] < bb[1] - snap_tol
                || ibb[3] > bb[3] + snap_tol
            {
                continue;
            }
            let ic = poly_interior_point(ipoly);
            if !point_in_poly(ic, &cf.pts) {
                continue;
            }
            if child_polys.iter().any(|cp| point_in_poly(ic, cp)) {
                continue;
            }
            let key = (
                (ic[0] / snap_tol.max(1e-3)).round() as i64,
                (ic[1] / snap_tol.max(1e-3)).round() as i64,
                (iarea / min_island_area_cad.max(1e-6)).round() as i64,
            );
            if seen_island_keys.insert(key) {
                enclosed_islands.push(ipoly.clone());
            }
        }

        let mut base_clips: Vec<Vec<[f64; 2]>> =
            Vec::with_capacity(child_polys.len() + overlapping_strips.len());
        base_clips.extend(child_polys.iter().cloned());
        base_clips.extend(overlapping_strips);

        let (area_after_walls_children, pt_base) = if base_clips.is_empty() {
            (cf.gross_area, None)
        } else {
            overlay_difference_area_and_pt(&cf.pts, &base_clips, bb)
        };

        let (net_area_cad, pt_net) = if enclosed_islands.is_empty() {
            (area_after_walls_children, pt_base)
        } else {
            let mut all_clips = base_clips;
            all_clips.extend(enclosed_islands.iter().cloned());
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
        let inside_wall_strip = wall_strips
            .iter()
            .any(|ws| ws.contains_point(sample_pt, strip_margin));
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
                    if wall_strips.iter().any(|ws| ws.contains_point(probe, strip_margin)) {
                        in_hits += 1;
                    }
                }
            }
            if total_checks > 0 && in_hits * 2 >= total_checks {
                continue;
            }
        }

        let centroid = if child_polys.is_empty() && enclosed_islands.is_empty() {
            cf.interior_pt
        } else {
            pt_net.unwrap_or(cf.interior_pt)
        };
        let subtracted_count = child_polys.len() + enclosed_islands.len();
        kept_rooms.push(KeptRoom {
            pts: cf.pts.clone(),
            vcount: cf.vcount,
            net_area: net_area_cad,
            perim: cf.perim,
            bb,
            centroid,
            direct_child_polys: child_polys,
            enclosed_islands,
            subtracted_count,
        });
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

        // Bind interior room texts (excluding texts sitting inside subtracted islands or direct inner cores)
        let mut inside_texts: Vec<(&RoomText, i32, f64)> = Vec::new();
        for rt in &room_texts {
            if rt.xy[0] < bb[0] || rt.xy[0] > bb[2] || rt.xy[1] < bb[1] || rt.xy[1] > bb[3] {
                continue;
            }
            if !point_in_poly(rt.xy, &kr.pts) {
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
        let area_m2 = Some(r3(kr.net_area * area_to_m2));

        virtual_rooms.push(VirtualRoom {
            id: virtual_rooms.len() + 1,
            name,
            labels,
            area_cad: r2(kr.net_area),
            area_m2,
            perimeter_cad: r2(kr.perim),
            centroid: [r2(centroid[0]), r2(centroid[1])],
            bbox: [r2(bb[0]), r2(bb[1]), r2(bb[2]), r2(bb[3])],
            vertices: kr.pts.iter().map(|p| [r2(p[0]), r2(p[1])]).collect(),
            virtual_bridges_used: kr.vcount,
            subtracted_islands: kr.subtracted_count,
            axis_location,
        });
    }

    let total_m2 = if virtual_rooms.is_empty() {
        None
    } else {
        Some(r3(virtual_rooms
            .iter()
            .filter_map(|r| r.area_m2)
            .sum::<f64>()))
    };

    Ok(VirtualRoomsReport {
        unit_to_mm,
        unit_inferred,
        wall_pairs_detected,
        virtual_bridges_inserted: virtual_bridges.len(),
        virtual_rooms,
        virtual_rooms_total_area_m2: total_m2,
    })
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
}
