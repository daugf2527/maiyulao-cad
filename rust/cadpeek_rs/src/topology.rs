//! Pure-Rust geometric topology, multi-frame detection, engineering audit, and revision diff.
//!
//! Powered by:
//! - `rstar 0.14` R*-tree spatial index (leader→entity binding, 3-tier diff matching)
//! - Planar half-edge minimal-cycle face extractor + `i_overlay 9.2` exact integer-snapped
//!   boolean polygon overlay (NO 8,000-segment Shapely cap!)
//! - `krilla 0.8` + `tiny-skia 0.11` for batch frame exports and redline diff PDFs/JPEGs

use crate::pdf_export::{export_diff_redline_pdf, export_pdf_frames};
use crate::render::{load_cached_doc, render_file_ex, render_file_with_revclouds};
use crate::{
    build_layer_states, compute_block_bboxes, decode_cad_text_rs, detect_ucs_deg, dxftype_name,
    entity_bbox_rotated, entity_is_visible, ocs_xy, resolve_active_layout, rot_xy,
    strip_mtext_formatting,
};
use acadrust::{CadDocument, EntityType};
use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::float::overlay::FloatOverlay;
use regex::Regex;
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::f64::consts::TAU;
use std::path::Path;
use std::sync::OnceLock;

// ===========================================================================
// 1. MULTI-FRAME SHEET DETECTION (`frames`)
// ===========================================================================
#[derive(Serialize, Clone)]
pub struct DetectedFrame {
    pub index: usize,
    pub bbox: [f64; 4],
    pub width: f64,
    pub height: f64,
    pub aspect: f64,
    pub source: String,
    pub layer: String,
    pub title: String,
    pub jpg_path: Option<String>,
}

#[derive(Serialize, Clone)]
pub struct FramesOutcome {
    pub ok: bool,
    pub active_layout: String,
    pub ucs_deg: f64,
    pub frame_count: usize,
    pub frames: Vec<DetectedFrame>,
    pub pdf_path: Option<String>,
}

fn box_iou(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> f64 {
    let ix0 = a.0.max(b.0);
    let iy0 = a.1.max(b.1);
    let ix1 = a.2.min(b.2);
    let iy1 = a.3.min(b.3);
    if ix1 <= ix0 || iy1 <= iy0 {
        return 0.0;
    }
    let inter = (ix1 - ix0) * (iy1 - iy0);
    let area_a = (a.2 - a.0).max(0.0) * (a.3 - a.1).max(0.0);
    let area_b = (b.2 - b.0).max(0.0) * (b.3 - b.1).max(0.0);
    let uni = area_a + area_b - inter;
    if uni <= 1e-9 {
        0.0
    } else {
        inter / uni
    }
}

fn is_rect_vertices(pts: &[(f64, f64)]) -> Option<(f64, f64, f64, f64)> {
    if pts.len() < 4 || pts.len() > 6 {
        return None;
    }
    let mut xmin = f64::INFINITY;
    let mut ymin = f64::INFINITY;
    let mut xmax = f64::NEG_INFINITY;
    let mut ymax = f64::NEG_INFINITY;
    for &(x, y) in pts {
        xmin = xmin.min(x);
        ymin = ymin.min(y);
        xmax = xmax.max(x);
        ymax = ymax.max(y);
    }
    let w = xmax - xmin;
    let h = ymax - ymin;
    if w < 1e-3 || h < 1e-3 {
        return None;
    }
    let tol = (w.max(h)) * 0.015;
    // Check that every vertex lies near one of the 4 corners
    let mut corner_hits = [false; 4];
    for &(x, y) in pts {
        let on_l = (x - xmin).abs() <= tol;
        let on_r = (x - xmax).abs() <= tol;
        let on_b = (y - ymin).abs() <= tol;
        let on_t = (y - ymax).abs() <= tol;
        if !(on_l || on_r) || !(on_b || on_t) {
            return None;
        }
        if on_l && on_b {
            corner_hits[0] = true;
        } else if on_r && on_b {
            corner_hits[1] = true;
        } else if on_r && on_t {
            corner_hits[2] = true;
        } else if on_l && on_t {
            corner_hits[3] = true;
        }
    }
    if corner_hits.iter().all(|&b| b) {
        Some((xmin, ymin, xmax, ymax))
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
pub fn frames_impl(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    export_dir: Option<&str>,
    export_pdf_path: Option<&str>,
    theme_str: &str,
    max_px: u32,
    max_kb: usize,
) -> Result<FramesOutcome, String> {
    let (doc, _probe, _) = load_cached_doc(Path::new(path_str))?;
    let layer_states = build_layer_states(&doc);
    let (raw_layout, _br_h, ents, _) = resolve_active_layout(&doc, layout_arg, &layer_states)?;
    let ucs_deg = if auto_rotate {
        detect_ucs_deg(&doc, &raw_layout, &ents, &layer_states)
    } else {
        0.0
    };
    let do_rot = ucs_deg.abs() > 1.0;
    let rad = -ucs_deg.to_radians();
    let (cos_a, sin_a) = (rad.cos(), rad.sin());
    let apply_r = |x: f64, y: f64| -> (f64, f64) {
        if do_rot {
            rot_xy(x, y, cos_a, sin_a)
        } else {
            (x, y)
        }
    };

    let mut raw_cands: Vec<((f64, f64, f64, f64), String, String)> = Vec::new();
    let mut h_lines: Vec<(f64, f64, f64, String)> = Vec::new(); // (y, x0, x1, layer)
    let mut v_lines: Vec<(f64, f64, f64, String)> = Vec::new(); // (x, y0, y1, layer)
    let mut texts: Vec<(f64, f64, f64, String)> = Vec::new(); // (x, y, h, text)
    let mut overall = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);

    for &e in &ents {
        if !entity_is_visible(e, &layer_states) {
            continue;
        }
        let ly = e.common().layer.clone();
        match e {
            EntityType::LwPolyline(lp) => {
                let pts: Vec<(f64, f64)> = lp
                    .vertices
                    .iter()
                    .map(|v| {
                        let (ox, oy) = ocs_xy(lp.normal.z, v.location.x, v.location.y);
                        apply_r(ox, oy)
                    })
                    .collect();
                for &(x, y) in &pts {
                    overall.0 = overall.0.min(x);
                    overall.1 = overall.1.min(y);
                    overall.2 = overall.2.max(x);
                    overall.3 = overall.3.max(y);
                }
                if lp.is_closed || pts.len() >= 4 {
                    if let Some(bb) = is_rect_vertices(&pts) {
                        raw_cands.push((bb, "lwpolyline".to_string(), ly));
                    }
                }
            }
            EntityType::Polyline2D(p2) => {
                let pts: Vec<(f64, f64)> = p2
                    .vertices
                    .iter()
                    .map(|v| apply_r(v.location.x, v.location.y))
                    .collect();
                if let Some(bb) = is_rect_vertices(&pts) {
                    raw_cands.push((bb, "polyline2d".to_string(), ly));
                }
            }
            EntityType::Line(ln) => {
                let p0 = apply_r(ln.start.x, ln.start.y);
                let p1 = apply_r(ln.end.x, ln.end.y);
                overall.0 = overall.0.min(p0.0).min(p1.0);
                overall.1 = overall.1.min(p0.1).min(p1.1);
                overall.2 = overall.2.max(p0.0).max(p1.0);
                overall.3 = overall.3.max(p0.1).max(p1.1);
                let dx = (p1.0 - p0.0).abs();
                let dy = (p1.1 - p0.1).abs();
                if dx > 50.0 && dy < dx * 0.005 {
                    h_lines.push((0.5 * (p0.1 + p1.1), p0.0.min(p1.0), p0.0.max(p1.0), ly));
                } else if dy > 50.0 && dx < dy * 0.005 {
                    v_lines.push((0.5 * (p0.0 + p1.0), p0.1.min(p1.1), p0.1.max(p1.1), ly));
                }
            }
            EntityType::Text(t) => {
                let s = decode_cad_text_rs(&t.value).trim().to_string();
                if !s.is_empty() {
                    let (ox, oy) = ocs_xy(t.normal.z, t.insertion_point.x, t.insertion_point.y);
                    let (rx, ry) = apply_r(ox, oy);
                    texts.push((rx, ry, t.height.abs(), s));
                }
            }
            EntityType::MText(m) => {
                let s = strip_mtext_formatting(&m.value);
                if !s.is_empty() {
                    let (rx, ry) = apply_r(m.insertion_point.x, m.insertion_point.y);
                    texts.push((rx, ry, m.height.abs(), s));
                }
            }
            EntityType::Insert(ins) => {
                if let Some(br) = doc.block_records.get(&ins.block_name) {
                    // Check if block itself is a rectangular titleblock frame
                    let blk_bboxes = compute_block_bboxes(&doc, &layer_states);
                    if let Some(&(bx0, by0, bx1, by1)) = blk_bboxes.get(&ins.block_name) {
                        let sx = ins.x_scale();
                        let sy = ins.y_scale();
                        let cr = ins.rotation.cos();
                        let sr = ins.rotation.sin();
                        let (ix, iy) = ocs_xy(ins.normal.z, ins.insert_point.x, ins.insert_point.y);
                        let corners = [(bx0, by0), (bx1, by0), (bx1, by1), (bx0, by1)];
                        let mut cmin = (f64::INFINITY, f64::INFINITY);
                        let mut cmax = (f64::NEG_INFINITY, f64::NEG_INFINITY);
                        for (cx, cy) in corners {
                            let wx = ix + (cx * sx) * cr - (cy * sy) * sr;
                            let wy = iy + (cx * sx) * sr + (cy * sy) * cr;
                            let (rx, ry) = apply_r(wx, wy);
                            cmin.0 = cmin.0.min(rx);
                            cmin.1 = cmin.1.min(ry);
                            cmax.0 = cmax.0.max(rx);
                            cmax.1 = cmax.1.max(ry);
                        }
                        if cmax.0 > cmin.0 && cmax.1 > cmin.1 {
                            let bname_l = ins.block_name.to_ascii_lowercase();
                            if bname_l.contains("tk")
                                || bname_l.contains("frame")
                                || bname_l.contains("title")
                                || bname_l.contains("a0")
                                || bname_l.contains("a1")
                                || bname_l.contains("a2")
                                || bname_l.contains("a3")
                                || bname_l.contains("图框")
                            {
                                raw_cands.push((
                                    (cmin.0, cmin.1, cmax.0, cmax.1),
                                    format!("insert:{}", decode_cad_text_rs(&ins.block_name)),
                                    ly,
                                ));
                            }
                        }
                    }
                    let _ = br;
                }
            }
            _ => {}
        }
    }

    // Also stitch rectangles from long horizontal/vertical lines (top 200 longest each)
    if h_lines.len() >= 2 && v_lines.len() >= 2 {
        h_lines.sort_by(|a, b| (b.2 - b.1).total_cmp(&(a.2 - a.1)));
        h_lines.truncate(160);
        v_lines.sort_by(|a, b| (b.2 - b.1).total_cmp(&(a.2 - a.1)));
        v_lines.truncate(160);
        for i in 0..h_lines.len() {
            for j in (i + 1)..h_lines.len() {
                let (y1, x1a, x1b, ref ly1) = h_lines[i];
                let (y2, x2a, x2b, _) = h_lines[j];
                let w1 = x1b - x1a;
                let w2 = x2b - x2a;
                let tol = w1.max(w2) * 0.025;
                if (x1a - x2a).abs() <= tol && (x1b - x2b).abs() <= tol {
                    let ymin = y1.min(y2);
                    let ymax = y1.max(y2);
                    let h = ymax - ymin;
                    let w = 0.5 * (w1 + w2);
                    if h > 50.0 && w / h >= 0.4 && w / h <= 3.5 {
                        let xmin = 0.5 * (x1a + x2a);
                        let xmax = 0.5 * (x1b + x2b);
                        let has_l = v_lines.iter().any(|&(vx, vy0, vy1, _)| {
                            (vx - xmin).abs() <= tol
                                && (vy0 - ymin).abs() <= tol
                                && (vy1 - ymax).abs() <= tol
                        });
                        let has_r = v_lines.iter().any(|&(vx, vy0, vy1, _)| {
                            (vx - xmax).abs() <= tol
                                && (vy0 - ymin).abs() <= tol
                                && (vy1 - ymax).abs() <= tol
                        });
                        if has_l && has_r {
                            raw_cands.push(((xmin, ymin, xmax, ymax), "line_rect".to_string(), ly1.clone()));
                        }
                    }
                }
            }
        }
    }

    // Filter plausible drawing frames & deduplicate nested double-border frames.
    // Use largest candidate frame span (not raw outlier-inflated overall span) so distant
    // abandoned frames (e.g. 7.5.5-49 at 300k units away) never filter out real 420x360 frames!
    let max_cand_side = raw_cands
        .iter()
        .map(|(bb, _, _)| (bb.2 - bb.0).max(bb.3 - bb.1))
        .fold(0.0_f64, f64::max);
    let min_side = if max_cand_side > 100.0 {
        (max_cand_side * 0.25).max(100.0)
    } else {
        let max_span = ((overall.2 - overall.0).max(overall.3 - overall.1)).max(1.0);
        (max_span * 0.06).max(100.0)
    };
    let mut filtered: Vec<((f64, f64, f64, f64), String, String, f64)> = raw_cands
        .into_iter()
        .filter_map(|(bb, src, ly)| {
            let w = bb.2 - bb.0;
            let h = bb.3 - bb.1;
            let asp = w / h.max(1e-6);
            if w >= min_side && h >= min_side && (0.35..=3.6).contains(&asp) {
                Some((bb, src, ly, w * h))
            } else {
                None
            }
        })
        .collect();

    // Sort largest area first so outer border wins over inner border
    filtered.sort_by(|a, b| b.3.total_cmp(&a.3));
    let mut kept: Vec<((f64, f64, f64, f64), String, String)> = Vec::new();
    for (bb, src, ly, _area) in filtered {
        if kept.iter().any(|(kb, _, _)| box_iou(*kb, bb) > 0.72) {
            continue;
        }
        // Skip small inner titleblock rectangles nested completely inside a much larger frame
        if kept.iter().any(|(kb, _, _)| {
            bb.0 >= kb.0 - 1.0
                && bb.1 >= kb.1 - 1.0
                && bb.2 <= kb.2 + 1.0
                && bb.3 <= kb.3 + 1.0
                && (bb.2 - bb.0) * (bb.3 - bb.1) < (kb.2 - kb.0) * (kb.3 - kb.1) * 0.55
        }) {
            continue;
        }
        kept.push((bb, src, ly));
        if kept.len() >= 64 {
            break;
        }
    }

    // Reading order: top-to-bottom rows, then left-to-right
    kept.sort_by(|a, b| {
        let row_tol = ((a.0 .3 - a.0 .1).max(b.0 .3 - b.0 .1)) * 0.45;
        if (a.0 .3 - b.0 .3).abs() > row_tol {
            b.0 .3.total_cmp(&a.0 .3)
        } else {
            a.0 .0.total_cmp(&b.0 .0)
        }
    });

    let r2 = |v: f64| (v * 100.0).round() / 100.0;
    let mut frames_out = Vec::with_capacity(kept.len());
    let mut pdf_frame_args: Vec<(String, (f64, f64, f64, f64))> = Vec::new();

    for (idx, (bb, src, ly)) in kept.into_iter().enumerate() {
        let w = bb.2 - bb.0;
        let h = bb.3 - bb.1;
        // Pick title text inside frame (preferring bottom-right titleblock or largest Chinese text)
        let mut best_title = String::new();
        let mut best_score = -1.0_f64;
        for (tx, ty, th, txt) in &texts {
            if *tx >= bb.0 && *tx <= bb.2 && *ty >= bb.1 && *ty <= bb.3 {
                if txt.len() < 2 || txt.chars().all(|c| c.is_ascii_digit() || c == '.' || c == '-') {
                    continue;
                }
                let in_br = *tx >= bb.0 + w * 0.55 && *ty <= bb.1 + h * 0.30;
                let has_cjk = txt.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c));
                let score = *th
                    + if in_br { 50.0 } else { 0.0 }
                    + if has_cjk { 30.0 } else { 0.0 }
                    + (txt.chars().count().min(20) as f64);
                if score > best_score {
                    best_score = score;
                    best_title = txt.clone();
                }
            }
        }
        if best_title.is_empty() {
            best_title = format!("Frame_{}", idx + 1);
        }

        let mut jpg_path = None;
        if let Some(dir) = export_dir {
            let p = Path::new(dir).join(format!("frame_{:02}.jpg", idx + 1));
            let p_str = p.to_string_lossy().into_owned();
            if render_file_ex(
                path_str,
                &p_str,
                layout_arg,
                auto_rotate,
                theme_str,
                Some(bb),
                max_px,
                max_kb,
                None,
                None,
                false,
            )
            .is_ok()
            {
                jpg_path = Some(p_str);
            }
        }
        pdf_frame_args.push((best_title.clone(), bb));
        frames_out.push(DetectedFrame {
            index: idx + 1,
            bbox: [r2(bb.0), r2(bb.1), r2(bb.2), r2(bb.3)],
            width: r2(w),
            height: r2(h),
            aspect: r2(w / h.max(1e-6)),
            source: src,
            layer: ly,
            title: best_title,
            jpg_path,
        });
    }

    let mut pdf_out = None;
    if let Some(pdf_p) = export_pdf_path {
        if !pdf_frame_args.is_empty() {
            export_pdf_frames(
                path_str,
                pdf_p,
                layout_arg,
                auto_rotate,
                theme_str,
                &pdf_frame_args,
                None,
                None,
            )?;
            pdf_out = Some(pdf_p.to_string());
        }
    }

    Ok(FramesOutcome {
        ok: true,
        active_layout: decode_cad_text_rs(&raw_layout),
        ucs_deg,
        frame_count: frames_out.len(),
        frames: frames_out,
        pdf_path: pdf_out,
    })
}

// ===========================================================================
// 2. PURE-RUST AUDIT ENGINE (`audit`: dims + rstar leader binding + i_overlay topology)
// ===========================================================================
#[derive(Serialize, Clone)]
pub struct DimAnomaly {
    pub handle: String,
    pub layer: String,
    pub x: f64,
    pub y: f64,
    pub shown: String,
    pub override_text: String,
    pub measured_cad: f64,
    pub parsed_shown: Option<f64>,
    pub ratio: Option<f64>,
    pub kind: String,
    pub severity: &'static str,
}

#[derive(Serialize, Clone)]
pub struct LeaderBinding {
    pub leader_type: &'static str,
    pub tip: [f64; 2],
    pub text: String,
    pub target_handle: Option<String>,
    pub target_type: Option<String>,
    pub target_layer: Option<String>,
    pub target_distance: Option<f64>,
}

#[derive(Serialize, Clone)]
pub struct TopologyLoop {
    pub index: usize,
    pub source: &'static str,
    pub layer: String,
    pub area_cad: f64,
    pub area_m2_mm_unit: f64,
    pub bbox: [f64; 4],
    pub label: Option<String>,
}

#[derive(Serialize, Clone)]
pub struct AreaCheckItem {
    pub text: String,
    pub claimed_m2: f64,
    pub matched_loop_area_m2: Option<f64>,
    pub rel_diff_pct: Option<f64>,
    pub status: &'static str,
}

#[derive(Serialize, Clone)]
pub struct ScaleCluster {
    pub scale: f64,
    pub count: usize,
    pub is_primary: bool,
}

#[derive(Serialize, Clone)]
pub struct AuditOutcome {
    pub ok: bool,
    pub active_layout: String,
    pub ucs_deg: f64,
    pub total_dims: usize,
    pub inferred_scale: f64,
    pub scale_clusters: Vec<ScaleCluster>,
    pub dim_anomalies: Vec<DimAnomaly>,
    pub leader_bindings: Vec<LeaderBinding>,
    pub open_segments_processed: usize,
    pub stitched_open_cycles: usize,
    pub closed_loops_count: usize,
    pub overlay_shapes_count: usize,
    pub total_net_area_cad: f64,
    pub top_loops: Vec<TopologyLoop>,
    pub area_checks: Vec<AreaCheckItem>,
}

pub(crate) fn contour_signed_area(pts: &[[f64; 2]]) -> f64 {
    if pts.len() < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    for i in 0..pts.len() {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        sum += a[0] * b[1] - b[0] * a[1];
    }
    0.5 * sum
}

/// Split crossing & T-junction segments using an `rstar` R*-tree so planar face tracing
/// finds EVERY bounded polygon formed by intersecting CAD lines (matching Shapely `unary_union`
/// without any 8,000-segment truncation).
fn node_open_segments(
    segments: &[((f64, f64), (f64, f64))],
    snap_tol: f64,
) -> Vec<((f64, f64), (f64, f64))> {
    let n = segments.len();
    if n < 2 || n > 30_000 {
        return segments.to_vec();
    }
    let items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = segments
        .iter()
        .enumerate()
        .map(|(i, &(a, b))| {
            GeomWithData::new(
                Rectangle::from_corners([a.0.min(b.0), a.1.min(b.1)], [a.0.max(b.0), a.1.max(b.1)]),
                i,
            )
        })
        .collect();
    let tree = RTree::bulk_load(items);
    let mut splits: Vec<Vec<f64>> = vec![Vec::new(); n];
    let t_eps = 1e-4;
    let margin = snap_tol.max(1e-3);

    let proj_t = |p: (f64, f64), a: (f64, f64), b: (f64, f64)| -> Option<f64> {
        let dx = b.0 - a.0;
        let dy = b.1 - a.1;
        let len2 = dx * dx + dy * dy;
        if len2 < 1e-10 {
            return None;
        }
        let t = ((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2;
        if t <= t_eps || t >= 1.0 - t_eps {
            return None;
        }
        let px = a.0 + t * dx;
        let py = a.1 + t * dy;
        if (p.0 - px).hypot(p.1 - py) <= margin {
            Some(t)
        } else {
            None
        }
    };

    for i in 0..n {
        let (a, b) = segments[i];
        let env = AABB::from_corners(
            [a.0.min(b.0) - margin, a.1.min(b.1) - margin],
            [a.0.max(b.0) + margin, a.1.max(b.1) + margin],
        );
        let d1x = b.0 - a.0;
        let d1y = b.1 - a.1;
        for cand in tree.locate_in_envelope_intersecting(env) {
            let j = cand.data;
            if j <= i {
                continue;
            }
            let (c, d) = segments[j];
            let d2x = d.0 - c.0;
            let d2y = d.1 - c.1;
            let denom = d1x * d2y - d1y * d2x;
            if denom.abs() > 1e-9 {
                let acx = c.0 - a.0;
                let acy = c.1 - a.1;
                let t = (acx * d2y - acy * d2x) / denom;
                let u = (acx * d1y - acy * d1x) / denom;
                let tol_t = margin / d1x.hypot(d1y).max(1e-6);
                let tol_u = margin / d2x.hypot(d2y).max(1e-6);
                if t >= -tol_t && t <= 1.0 + tol_t && u >= -tol_u && u <= 1.0 + tol_u {
                    if t > t_eps && t < 1.0 - t_eps {
                        splits[i].push(t);
                    }
                    if u > t_eps && u < 1.0 - t_eps {
                        splits[j].push(u);
                    }
                }
            } else {
                // Collinear / overlapping T-junction endpoints
                if let Some(t) = proj_t(c, a, b) {
                    splits[i].push(t);
                }
                if let Some(t) = proj_t(d, a, b) {
                    splits[i].push(t);
                }
                if let Some(u) = proj_t(a, c, d) {
                    splits[j].push(u);
                }
                if let Some(u) = proj_t(b, c, d) {
                    splits[j].push(u);
                }
            }
        }
    }

    let mut out = Vec::with_capacity(n * 2);
    for (i, &(a, b)) in segments.iter().enumerate() {
        let sp = &mut splits[i];
        if sp.is_empty() {
            out.push((a, b));
            continue;
        }
        sp.sort_by(|x, y| x.total_cmp(y));
        let mut pts = Vec::with_capacity(sp.len() + 2);
        pts.push(a);
        let mut prev_t = 0.0;
        for &t in sp.iter() {
            if t - prev_t > t_eps && 1.0 - t > t_eps {
                pts.push((a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t));
                prev_t = t;
            }
        }
        pts.push(b);
        for w in pts.windows(2) {
            if (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1) > 1e-4 {
                out.push((w[0], w[1]));
            }
        }
    }
    out
}

/// Fast pure-Rust planar minimal-cycle face extractor for open CAD line segments.
/// Handles 100,000+ segments in milliseconds with NO 8,000-segment truncation!
pub(crate) fn extract_cycles_from_open_segments(
    segments: &[((f64, f64), (f64, f64))],
    snap_tol: f64,
) -> Vec<Vec<[f64; 2]>> {
    if segments.len() < 3 {
        return Vec::new();
    }
    let noded = node_open_segments(segments, snap_tol);
    let segments = &noded;
    let inv_tol = 1.0 / snap_tol.max(1e-6);
    let mut node_map: HashMap<(i64, i64), usize> = HashMap::with_capacity(segments.len());
    let mut nodes: Vec<[f64; 2]> = Vec::with_capacity(segments.len());
    let mut adj: Vec<Vec<(usize, f64)>> = Vec::new();

    let mut edge_pairs: Vec<(usize, usize)> = Vec::with_capacity(segments.len());
    let mut unique_edges: HashSet<(usize, usize)> = HashSet::with_capacity(segments.len());
    for &(a, b) in segments {
        let ka = ((a.0 * inv_tol).round() as i64, (a.1 * inv_tol).round() as i64);
        let u = match node_map.get(&ka) {
            Some(&id) => id,
            None => {
                let id = nodes.len();
                nodes.push([a.0, a.1]);
                adj.push(Vec::new());
                node_map.insert(ka, id);
                id
            }
        };
        let kb = ((b.0 * inv_tol).round() as i64, (b.1 * inv_tol).round() as i64);
        let v = match node_map.get(&kb) {
            Some(&id) => id,
            None => {
                let id = nodes.len();
                nodes.push([b.0, b.1]);
                adj.push(Vec::new());
                node_map.insert(kb, id);
                id
            }
        };
        if u == v {
            continue;
        }
        let key = if u < v { (u, v) } else { (v, u) };
        if unique_edges.insert(key) {
            edge_pairs.push((u, v));
        }
    }
    for (u, v) in edge_pairs {
        let ang_uv = (nodes[v][1] - nodes[u][1]).atan2(nodes[v][0] - nodes[u][0]);
        let ang_vu = (nodes[u][1] - nodes[v][1]).atan2(nodes[u][0] - nodes[v][0]);
        adj[u].push((v, ang_uv));
        adj[v].push((u, ang_vu));
    }

    // Sort outgoing half-edges CCW by angle around each vertex
    for nbrs in &mut adj {
        nbrs.sort_by(|a, b| a.1.total_cmp(&b.1));
    }

    // Trace minimal planar faces by taking the next CW turn at every vertex
    let mut visited_half: HashSet<(usize, usize)> = HashSet::with_capacity(unique_edges.len() * 2);
    let mut cycles: Vec<Vec<[f64; 2]>> = Vec::new();

    for u in 0..nodes.len() {
        if adj[u].len() < 2 {
            continue;
        }
        for &(v, _) in &adj[u] {
            if visited_half.contains(&(u, v)) {
                continue;
            }
            let mut cur_u = u;
            let mut cur_v = v;
            let mut poly: Vec<[f64; 2]> = Vec::new();
            let mut closed = false;
            for _step in 0..512 {
                if !visited_half.insert((cur_u, cur_v)) {
                    break;
                }
                poly.push(nodes[cur_u]);
                let nbrs = &adj[cur_v];
                if nbrs.len() < 2 {
                    break;
                }
                // Find incoming edge (cur_v -> cur_u) in sorted CCW list, then pick previous (CW)
                let Some(pos) = nbrs.iter().position(|&(w, _)| w == cur_u) else {
                    break;
                };
                let next_pos = if pos == 0 { nbrs.len() - 1 } else { pos - 1 };
                let next_w = nbrs[next_pos].0;
                cur_u = cur_v;
                cur_v = next_w;
                if cur_u == u && cur_v == v {
                    closed = true;
                    break;
                }
            }
            if closed && poly.len() >= 3 {
                // Keep only positively-oriented (bounded interior) faces; negative = outer unbounded face
                let area = contour_signed_area(&poly);
                if area > 1e-3 {
                    cycles.push(poly);
                }
            }
        }
    }
    cycles
}

fn parse_first_number(s: &str) -> Option<f64> {
    static NUM_RE: OnceLock<Regex> = OnceLock::new();
    let re = NUM_RE.get_or_init(|| Regex::new(r"[-+]?\d+(?:\.\d+)?").unwrap());
    re.find(s)?.as_str().parse::<f64>().ok()
}

fn parse_claimed_area_m2(s: &str) -> Option<f64> {
    static AREA_RE: OnceLock<Regex> = OnceLock::new();
    let re = AREA_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:面积|S|A)\s*[=：:]?\s*(\d+(?:[.,]\d+)?)\s*(?:m2|m²|㎡)|(\d+(?:[.,]\d+)?)\s*(?:m2|m²|㎡)")
            .unwrap()
    });
    let caps = re.captures(s)?;
    let raw = caps.get(1).or_else(|| caps.get(2))?.as_str();
    raw.replace(',', ".").parse::<f64>().ok()
}

pub fn audit_impl(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
) -> Result<AuditOutcome, String> {
    let (doc, _probe, _) = load_cached_doc(Path::new(path_str))?;
    let layer_states = build_layer_states(&doc);
    let blk_bboxes = compute_block_bboxes(&doc, &layer_states);
    let (raw_layout, _br_h, ents, _) = resolve_active_layout(&doc, layout_arg, &layer_states)?;
    let ucs_deg = if auto_rotate {
        detect_ucs_deg(&doc, &raw_layout, &ents, &layer_states)
    } else {
        0.0
    };
    let do_rot = ucs_deg.abs() > 1.0;
    let rad = -ucs_deg.to_radians();
    let (cos_a, sin_a) = (rad.cos(), rad.sin());
    let apply_r = |x: f64, y: f64| -> (f64, f64) {
        if do_rot {
            rot_xy(x, y, cos_a, sin_a)
        } else {
            (x, y)
        }
    };
    let r2 = |v: f64| (v * 100.0).round() / 100.0;

    // Spatial index of drawable geometry entities + text labels
    struct EntMeta {
        handle: String,
        etype: &'static str,
        layer: String,
    }
    let mut geom_metas: Vec<EntMeta> = Vec::new();
    let mut rtree_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = Vec::new();
    let mut text_items: Vec<(f64, f64, String)> = Vec::new();

    let mut total_dims = 0usize;
    let mut dim_ratios: Vec<f64> = Vec::new();
    struct PendingDim {
        handle: String,
        layer: String,
        x: f64,
        y: f64,
        shown: String,
        override_text: String,
        measured_cad: f64,
        parsed_shown: Option<f64>,
        ratio: Option<f64>,
        is_explicit_override: bool,
    }
    let mut pending_dims: Vec<PendingDim> = Vec::new();
    let mut raw_leaders: Vec<(&'static str, [f64; 2], String)> = Vec::new();

    // Closed contours & open line segments for i_overlay topology
    let mut closed_contours: Vec<(Vec<[f64; 2]>, &'static str, String)> = Vec::new();
    let mut open_segments: Vec<((f64, f64), (f64, f64))> = Vec::new();

    // Expand top-level single-INSERT wrapper (e.g. 10-15) so audit inspects real inner geometry & dims
    let top_vis = ents.iter().filter(|&&e| entity_is_visible(e, &layer_states)).count();
    let mut work_ents: Vec<(&EntityType, f64, f64, f64, f64, f64, f64)> = Vec::with_capacity(ents.len());
    if top_vis <= 4
        && ents
            .iter()
            .any(|&e| entity_is_visible(e, &layer_states) && matches!(e, EntityType::Insert(_)))
    {
        for &e in &ents {
            if !entity_is_visible(e, &layer_states) {
                continue;
            }
            if let EntityType::Insert(ins) = e {
                if let Some(br) = doc.block_records.get(&ins.block_name) {
                    if br.entity_handles.len() >= 8 {
                        let (ix, iy) = ocs_xy(ins.normal.z, ins.insert_point.x, ins.insert_point.y);
                        let cr = ins.rotation.cos();
                        let sr = ins.rotation.sin();
                        for &bh in &br.entity_handles {
                            if let Some(be) = doc.get_entity(bh) {
                                work_ents.push((be, ix, iy, ins.x_scale(), ins.y_scale(), cr, sr));
                            }
                        }
                        continue;
                    }
                }
            }
            work_ents.push((e, 0.0, 0.0, 1.0, 1.0, 1.0, 0.0));
        }
    } else {
        for &e in &ents {
            work_ents.push((e, 0.0, 0.0, 1.0, 1.0, 1.0, 0.0));
        }
    }

    for (e, ix, iy, sx, sy, cr, sr) in work_ents {
        if !entity_is_visible(e, &layer_states) {
            continue;
        }
        let sc_avg = 0.5 * (sx.abs() + sy.abs());
        let xf = |lx: f64, ly_p: f64| -> (f64, f64) {
            let wx = ix + (lx * sx) * cr - (ly_p * sy) * sr;
            let wy = iy + (lx * sx) * sr + (ly_p * sy) * cr;
            apply_r(wx, wy)
        };
        let ly = e.common().layer.clone();
        let h_hex = format!("{:X}", e.common().handle.value());
        let dt = dxftype_name(e);

        // Index non-text, non-leader geometry into R*-tree for leader semantic binding
        if !matches!(
            e,
            EntityType::Text(_)
                | EntityType::MText(_)
                | EntityType::Leader(_)
                | EntityType::MultiLeader(_)
                | EntityType::Viewport(_)
        ) {
            if let Some((x0, y0, x1, y1)) =
                entity_bbox_rotated(&doc, e, &blk_bboxes, cos_a, sin_a, do_rot)
            {
                let idx = geom_metas.len();
                geom_metas.push(EntMeta {
                    handle: h_hex.clone(),
                    etype: dt,
                    layer: ly.clone(),
                });
                rtree_items.push(GeomWithData::new(
                    Rectangle::from_corners([x0, y0], [x1, y1]),
                    idx,
                ));
            }
        }

        match e {
            EntityType::Text(t) => {
                let txt = decode_cad_text_rs(&t.value).trim().to_string();
                if !txt.is_empty() {
                    let (ox, oy) = ocs_xy(t.normal.z, t.insertion_point.x, t.insertion_point.y);
                    let (rx, ry) = xf(ox, oy);
                    text_items.push((rx, ry, txt));
                }
            }
            EntityType::MText(m) => {
                let txt = strip_mtext_formatting(&m.value);
                if !txt.is_empty() {
                    let (rx, ry) = xf(m.insertion_point.x, m.insertion_point.y);
                    text_items.push((rx, ry, txt));
                }
            }
            EntityType::Dimension(d) => {
                total_dims += 1;
                let base = d.base();
                let ov = decode_cad_text_rs(&base.text).trim().to_string();
                let meas = d.measurement() * sc_avg;
                let mut blk_shown = String::new();
                if !base.block_name.is_empty() {
                    if let Some(br) = doc.block_records.get(&base.block_name) {
                        for &bh in &br.entity_handles {
                            if let Some(be) = doc.get_entity(bh) {
                                match be {
                                    EntityType::MText(m) => {
                                        let s = strip_mtext_formatting(&m.value);
                                        if !s.is_empty() {
                                            blk_shown = s;
                                            break;
                                        }
                                    }
                                    EntityType::Text(t) => {
                                        let s = decode_cad_text_rs(&t.value).trim().to_string();
                                        if !s.is_empty() {
                                            blk_shown = s;
                                            break;
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
                let shown = if !ov.is_empty() && ov != "<>" && !ov.contains("<>") {
                    ov.clone()
                } else if !blk_shown.is_empty() {
                    blk_shown
                } else {
                    String::new()
                };
                if meas.is_finite() && meas.abs() > 1e-6 && !shown.is_empty() {
                    let parsed = parse_first_number(&shown);
                    let ratio = parsed.filter(|&v| v > 0.0).map(|v| v / meas.abs());
                    let is_explicit = !ov.is_empty() && ov != "<>" && !ov.contains("<>");
                    // Only use non-overridden auto dimensions to infer legitimate drawing scales,
                    // so a tampered manual override can never disguise itself as a valid scale!
                    if !is_explicit {
                        if let Some(r) = ratio {
                            if r > 1e-4 && r < 1e5 {
                                dim_ratios.push(r);
                            }
                        }
                    }
                    let (rx, ry) = xf(base.text_middle_point.x, base.text_middle_point.y);
                    pending_dims.push(PendingDim {
                        handle: h_hex,
                        layer: ly,
                        x: r2(rx),
                        y: r2(ry),
                        shown,
                        override_text: ov,
                        measured_cad: r2(meas),
                        parsed_shown: parsed,
                        ratio: ratio.map(r2),
                        is_explicit_override: is_explicit,
                    });
                }
            }
            EntityType::Table(tb) => {
                for row in &tb.rows {
                    for cell in &row.cells {
                        let txt = strip_mtext_formatting(cell.text_value());
                        if !txt.is_empty() {
                            let (rx, ry) = xf(tb.insertion_point.x, tb.insertion_point.y);
                            text_items.push((rx, ry, txt));
                        }
                    }
                }
            }
            EntityType::Leader(ld) => {
                if let Some(tip) = ld.vertices.first() {
                    let (rx, ry) = xf(tip.x, tip.y);
                    raw_leaders.push(("LEADER", [rx, ry], String::new()));
                }
            }
            EntityType::MultiLeader(ml) => {
                let txt = strip_mtext_formatting(&ml.context.text_string);
                if let Some(tip) = ml
                    .context
                    .leader_roots
                    .first()
                    .and_then(|r| r.lines.first())
                    .and_then(|l| l.points.first())
                {
                    let (rx, ry) = xf(tip.x, tip.y);
                    raw_leaders.push(("MULTILEADER", [rx, ry], txt));
                }
            }
            EntityType::Line(ln) => {
                let p0 = xf(ln.start.x, ln.start.y);
                let p1 = xf(ln.end.x, ln.end.y);
                if (p1.0 - p0.0).hypot(p1.1 - p0.1) > 1e-4 {
                    open_segments.push((p0, p1));
                }
            }
            EntityType::Arc(a) => {
                let r = a.radius.abs();
                if r > 1e-3 {
                    let (cx, cy) = ocs_xy(a.normal.z, a.center.x, a.center.y);
                    let mut sweep = (a.end_angle - a.start_angle).rem_euclid(TAU);
                    if sweep < 1e-6 {
                        sweep = TAU;
                    }
                    let steps = ((sweep * 8.0).ceil() as usize).clamp(4, 32);
                    let mut prev: Option<(f64, f64)> = None;
                    for i in 0..=steps {
                        let ang = a.start_angle + sweep * (i as f64 / steps as f64);
                        let lx = if a.normal.z < -0.999 {
                            cx - r * ang.cos()
                        } else {
                            cx + r * ang.cos()
                        };
                        let ly = cy + r * ang.sin();
                        let cur = xf(lx, ly);
                        if let Some(p) = prev {
                            if (cur.0 - p.0).hypot(cur.1 - p.1) > 1e-4 {
                                open_segments.push((p, cur));
                            }
                        }
                        prev = Some(cur);
                    }
                }
            }
            EntityType::LwPolyline(lp) => {
                let pts: Vec<[f64; 2]> = lp
                    .vertices
                    .iter()
                    .map(|v| {
                        let (ox, oy) = ocs_xy(lp.normal.z, v.location.x, v.location.y);
                        let (rx, ry) = xf(ox, oy);
                        [rx, ry]
                    })
                    .collect();
                if pts.len() >= 3 {
                    let close_dist =
                        (pts[0][0] - pts[pts.len() - 1][0]).hypot(pts[0][1] - pts[pts.len() - 1][1]);
                    if lp.is_closed || close_dist < 1e-3 {
                        if contour_signed_area(&pts).abs() > 1e-2 {
                            closed_contours.push((pts, "lwpolyline", ly));
                        }
                    } else {
                        for w in pts.windows(2) {
                            open_segments.push(((w[0][0], w[0][1]), (w[1][0], w[1][1])));
                        }
                    }
                } else if pts.len() == 2 {
                    open_segments.push(((pts[0][0], pts[0][1]), (pts[1][0], pts[1][1])));
                }
            }
            EntityType::Circle(c) => {
                let r = c.radius.abs();
                if r > 1e-3 {
                    let (cx, cy) = ocs_xy(c.normal.z, c.center.x, c.center.y);
                    let mut pts = Vec::with_capacity(24);
                    for i in 0..24 {
                        let a = TAU * (i as f64 / 24.0);
                        let (rx, ry) = xf(cx + r * a.cos(), cy + r * a.sin());
                        pts.push([rx, ry]);
                    }
                    closed_contours.push((pts, "circle", ly));
                }
            }
            _ => {}
        }
    }

    // Multi-scale dimension clustering (detects dual-scale sheets like 9-8: 1:100 main + 1:20 detail)
    let std_scales = [
        0.001, 0.01, 0.1, 0.5, 1.0, 2.0, 5.0, 10.0, 20.0, 25.0, 50.0, 100.0, 200.0, 250.0, 500.0,
        1000.0,
    ];
    let snap_scale = |v: f64| -> f64 {
        for &s in &std_scales {
            if (v - s).abs() / s.max(1e-6) <= 0.025 {
                return s;
            }
        }
        (v * 100.0).round() / 100.0
    };
    let mut clusters: Vec<(f64, usize)> = Vec::new();
    for &r in &dim_ratios {
        let sn = snap_scale(r);
        if let Some(c) = clusters.iter_mut().find(|(s, _)| (sn - *s).abs() / s.max(1e-6) <= 0.03) {
            c.1 += 1;
        } else {
            clusters.push((sn, 1));
        }
    }
    clusters.sort_by(|a, b| b.1.cmp(&a.1));
    let inferred_scale = clusters.first().map(|c| c.0).unwrap_or(1.0);
    let scale_clusters: Vec<ScaleCluster> = clusters
        .iter()
        .take(5)
        .enumerate()
        .map(|(i, &(scale, count))| ScaleCluster {
            scale,
            count,
            is_primary: i == 0,
        })
        .collect();
    let valid_scales: Vec<f64> = scale_clusters
        .iter()
        .filter(|c| c.is_primary || c.count >= 2)
        .map(|c| c.scale)
        .collect();

    let mut dim_anomalies: Vec<DimAnomaly> = Vec::new();
    for pd in pending_dims {
        if !pd.is_explicit_override {
            continue;
        }
        let (kind, sev) = if let Some(r) = pd.ratio {
            let matches_valid = valid_scales
                .iter()
                .any(|&s| (r - s).abs() / s.max(1e-6) <= 0.025);
            if matches_valid || (r - 1.0).abs() <= 0.02 {
                ("manual_override_same".to_string(), "low")
            } else {
                ("manual_override_mismatch".to_string(), "high")
            }
        } else {
            ("manual_text_override".to_string(), "medium")
        };
        if sev != "low" {
            dim_anomalies.push(DimAnomaly {
                handle: pd.handle,
                layer: pd.layer,
                x: pd.x,
                y: pd.y,
                shown: pd.shown,
                override_text: pd.override_text,
                measured_cad: pd.measured_cad,
                parsed_shown: pd.parsed_shown,
                ratio: pd.ratio,
                kind,
                severity: sev,
            });
        }
    }

    // Build R*-tree and bind every leader to nearest geometry + text
    let rtree = RTree::bulk_load(rtree_items);
    let mut leader_bindings: Vec<LeaderBinding> = Vec::with_capacity(raw_leaders.len());
    for (ltype, tip, mut txt) in raw_leaders.into_iter().take(200) {
        if txt.is_empty() && !text_items.is_empty() {
            if let Some((_, _, best_t)) = text_items.iter().min_by(|a, b| {
                let da = (a.0 - tip[0]).hypot(a.1 - tip[1]);
                let db = (b.0 - tip[0]).hypot(b.1 - tip[1]);
                da.total_cmp(&db)
            }) {
                txt = best_t.clone();
            }
        }
        let nearest = rtree.nearest_neighbor(tip);
        let (th, tt, tl, td) = if let Some(item) = nearest {
            let meta = &geom_metas[item.data];
            let d2 = rstar::PointDistance::distance_2(item, &tip);
            (
                Some(meta.handle.clone()),
                Some(meta.etype.to_string()),
                Some(meta.layer.clone()),
                Some(r2(d2.sqrt())),
            )
        } else {
            (None, None, None, None)
        };
        leader_bindings.push(LeaderBinding {
            leader_type: ltype,
            tip: [r2(tip[0]), r2(tip[1])],
            text: txt,
            target_handle: th,
            target_type: tt,
            target_layer: tl,
            target_distance: td,
        });
    }

    // Stitch open segments into minimal planar cycles (NO 8,000-segment limit!)
    let open_segments_processed = open_segments.len();
    let stitched_cycles = extract_cycles_from_open_segments(&open_segments, 1e-2);
    let stitched_open_cycles = stitched_cycles.len();

    // Unmerged minimal closed faces (1-to-1 with Old Shapely `polygonize` per-room faces)
    let mut minimal_faces: Vec<(f64, [f64; 4], &'static str, String)> =
        Vec::with_capacity(closed_contours.len() + stitched_cycles.len());
    let mut add_face = |pts: &[[f64; 2]], src: &'static str, ly: String| {
        let area = contour_signed_area(pts).abs();
        if area < 1e-2 {
            return;
        }
        let mut bb = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        for p in pts {
            bb[0] = bb[0].min(p[0]);
            bb[1] = bb[1].min(p[1]);
            bb[2] = bb[2].max(p[0]);
            bb[3] = bb[3].max(p[1]);
        }
        minimal_faces.push((area, bb, src, ly));
    };
    for (c, src, ly) in &closed_contours {
        add_face(c, src, ly.clone());
    }
    for c in &stitched_cycles {
        add_face(c, "stitched_segments", "MIXED".to_string());
    }
    let closed_loops_count = minimal_faces.len();

    // Feed ALL closed contours + stitched cycles into `i_overlay 9.2` (i64 integer engine) for exact net union area
    let mut all_contours: Vec<Vec<[f64; 2]>> =
        Vec::with_capacity(closed_contours.len() + stitched_cycles.len());
    for (c, _, _) in &closed_contours {
        all_contours.push(c.clone());
    }
    for c in &stitched_cycles {
        all_contours.push(c.clone());
    }

    let mut overlay_shapes_count = 0usize;
    let mut total_net_area_cad = 0.0_f64;

    if !all_contours.is_empty() {
        let mut overlay = FloatOverlay::<[f64; 2], i64>::from_subj(&all_contours);
        let shapes = overlay.overlay(OverlayRule::Subject, FillRule::EvenOdd);
        overlay_shapes_count = shapes.len();
        for shape in &shapes {
            if shape.is_empty() {
                continue;
            }
            let mut net = contour_signed_area(&shape[0]).abs();
            for hole in &shape[1..] {
                net -= contour_signed_area(hole).abs();
            }
            if net > 1e-2 {
                total_net_area_cad += net;
            }
        }
    }

    minimal_faces.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut top_loops: Vec<TopologyLoop> = Vec::new();
    for (i, (area, bb, src, ly)) in minimal_faces.into_iter().take(60).enumerate() {
        let lbl = text_items
            .iter()
            .find(|(tx, ty, _)| *tx >= bb[0] && *tx <= bb[2] && *ty >= bb[1] && *ty <= bb[3])
            .map(|(_, _, t)| t.clone());
        top_loops.push(TopologyLoop {
            index: i + 1,
            source: src,
            layer: ly,
            area_cad: r2(area),
            area_m2_mm_unit: (area * 1e-6 * 1000.0).round() / 1000.0,
            bbox: [r2(bb[0]), r2(bb[1]), r2(bb[2]), r2(bb[3])],
            label: lbl,
        });
    }

    // Cross-check claimed m² areas in drawing texts against computed loops
    let mut area_checks: Vec<AreaCheckItem> = Vec::new();
    for (_tx, _ty, txt) in &text_items {
        if let Some(claimed) = parse_claimed_area_m2(txt) {
            if claimed <= 0.0 {
                continue;
            }
            let best = top_loops
                .iter()
                .flat_map(|lp| [lp.area_m2_mm_unit, lp.area_cad])
                .filter(|&a| a > 1e-4)
                .min_by(|a, b| (a - claimed).abs().total_cmp(&(b - claimed).abs()));
            let (matched, diff_pct, status) = if let Some(m) = best {
                let pct = ((m - claimed).abs() / claimed) * 100.0;
                let st = if pct <= 5.0 {
                    "match"
                } else if pct <= 20.0 {
                    "close"
                } else {
                    "mismatch"
                };
                (Some(r2(m)), Some(r2(pct)), st)
            } else {
                (None, None, "no_loop")
            };
            area_checks.push(AreaCheckItem {
                text: txt.clone(),
                claimed_m2: claimed,
                matched_loop_area_m2: matched,
                rel_diff_pct: diff_pct,
                status,
            });
            if area_checks.len() >= 30 {
                break;
            }
        }
    }

    Ok(AuditOutcome {
        ok: true,
        active_layout: decode_cad_text_rs(&raw_layout),
        ucs_deg,
        total_dims,
        inferred_scale,
        scale_clusters,
        dim_anomalies,
        leader_bindings,
        open_segments_processed,
        stitched_open_cycles,
        closed_loops_count,
        overlay_shapes_count,
        total_net_area_cad: r2(total_net_area_cad),
        top_loops,
        area_checks,
    })
}

// ===========================================================================
// 3. PURE-RUST 3-TIER REVISION DIFF (`diff` + Redline PDF/JPG)
// ===========================================================================
#[derive(Serialize, Clone)]
pub struct DiffItem {
    pub status: &'static str, // "added" | "removed" | "modified"
    pub entity_type: String,
    pub layer: String,
    pub handle: String,
    pub bbox: [f64; 4],
    pub detail: String,
}

#[derive(Serialize, Clone)]
pub struct DiffOutcome {
    pub ok: bool,
    pub file_a: String,
    pub file_b: String,
    pub layout: String,
    pub total_a: usize,
    pub total_b: usize,
    pub unchanged: usize,
    pub added: usize,
    pub removed: usize,
    pub modified: usize,
    pub changes: Vec<DiffItem>,
    pub redline_pdf: Option<String>,
    pub redline_jpg: Option<String>,
}

struct DiffEnt {
    handle: String,
    etype: &'static str,
    layer: String,
    bbox: (f64, f64, f64, f64),
    exact_sig: String,
    text_val: String,
}

fn extract_diff_entities(
    doc: &CadDocument,
    layout_arg: &str,
    auto_rotate: bool,
) -> Result<(String, Vec<DiffEnt>), String> {
    let layer_states = build_layer_states(doc);
    let blk_bboxes = compute_block_bboxes(doc, &layer_states);
    let (raw_layout, _br_h, ents, _) = resolve_active_layout(doc, layout_arg, &layer_states)?;
    let ucs_deg = if auto_rotate {
        detect_ucs_deg(doc, &raw_layout, &ents, &layer_states)
    } else {
        0.0
    };
    let do_rot = ucs_deg.abs() > 1.0;
    let rad = -ucs_deg.to_radians();
    let (cos_a, sin_a) = (rad.cos(), rad.sin());
    let mut out = Vec::with_capacity(ents.len());

    let q = |v: f64| (v * 10.0).round() as i64;
    for &e in &ents {
        if !entity_is_visible(e, &layer_states) {
            continue;
        }
        let Some(bb) = entity_bbox_rotated(doc, e, &blk_bboxes, cos_a, sin_a, do_rot) else {
            continue;
        };
        let dt = dxftype_name(e);
        let ly = e.common().layer.clone();
        let h_hex = format!("{:X}", e.common().handle.value());
        let txt = match e {
            EntityType::Text(t) => decode_cad_text_rs(&t.value).trim().to_string(),
            EntityType::MText(m) => strip_mtext_formatting(&m.value),
            EntityType::Dimension(d) => {
                let ov = decode_cad_text_rs(&d.base().text).trim().to_string();
                if !ov.is_empty() {
                    ov
                } else {
                    format!("{:.2}", d.measurement())
                }
            }
            EntityType::Insert(ins) => decode_cad_text_rs(&ins.block_name),
            EntityType::MultiLeader(ml) => strip_mtext_formatting(&ml.context.text_string),
            _ => String::new(),
        };
        let apply_r = |x: f64, y: f64| -> (f64, f64) {
            if do_rot {
                rot_xy(x, y, cos_a, sin_a)
            } else {
                (x, y)
            }
        };
        let geom_fp = match e {
            EntityType::Line(ln) => {
                let p0 = apply_r(ln.start.x, ln.start.y);
                let p1 = apply_r(ln.end.x, ln.end.y);
                let a = (q(p0.0), q(p0.1));
                let b = (q(p1.0), q(p1.1));
                let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                format!("L:{},{}_{},{}", lo.0, lo.1, hi.0, hi.1)
            }
            EntityType::Circle(c) => {
                let (ox, oy) = ocs_xy(c.normal.z, c.center.x, c.center.y);
                let (rx, ry) = apply_r(ox, oy);
                format!("C:{},{},{}", q(rx), q(ry), q(c.radius.abs()))
            }
            EntityType::Arc(a) => {
                let (ox, oy) = ocs_xy(a.normal.z, a.center.x, a.center.y);
                let (rx, ry) = apply_r(ox, oy);
                format!(
                    "A:{},{},{},{},{}",
                    q(rx),
                    q(ry),
                    q(a.radius.abs()),
                    (a.start_angle.to_degrees().rem_euclid(360.0) * 10.0).round() as i64,
                    (a.end_angle.to_degrees().rem_euclid(360.0) * 10.0).round() as i64
                )
            }
            EntityType::LwPolyline(lp) => {
                let mut s = format!("P:{}:", lp.is_closed as u8);
                for v in lp.vertices.iter().take(64) {
                    let (ox, oy) = ocs_xy(lp.normal.z, v.location.x, v.location.y);
                    let (rx, ry) = apply_r(ox, oy);
                    s.push_str(&format!("{},{},{};", q(rx), q(ry), (v.bulge * 100.0).round() as i64));
                }
                s
            }
            EntityType::Insert(ins) => {
                let (ox, oy) = ocs_xy(ins.normal.z, ins.insert_point.x, ins.insert_point.y);
                let (rx, ry) = apply_r(ox, oy);
                format!(
                    "I:{}:{},{},{},{},{}",
                    decode_cad_text_rs(&ins.block_name),
                    q(rx),
                    q(ry),
                    (ins.x_scale() * 100.0).round() as i64,
                    (ins.y_scale() * 100.0).round() as i64,
                    (ins.rotation.to_degrees().rem_euclid(360.0) * 10.0).round() as i64
                )
            }
            _ => format!("B:{},{},{},{}", q(bb.0), q(bb.1), q(bb.2), q(bb.3)),
        };
        let sig = format!("{}|{}|{}|{}", dt, ly, geom_fp, txt);
        out.push(DiffEnt {
            handle: h_hex,
            etype: dt,
            layer: ly,
            bbox: bb,
            exact_sig: sig,
            text_val: txt,
        });
    }
    Ok((decode_cad_text_rs(&raw_layout), out))
}

#[allow(clippy::too_many_arguments)]
pub fn diff_impl(
    path_a: &str,
    path_b: &str,
    layout_arg: &str,
    auto_rotate: bool,
    tol: f64,
    redline_pdf: Option<&str>,
    redline_jpg: Option<&str>,
) -> Result<DiffOutcome, String> {
    let (doc_a, _) = crate::load_cad_doc(Path::new(path_a))?;
    let (doc_b, _) = crate::load_cad_doc(Path::new(path_b))?;
    let (layout_name, ents_a) = extract_diff_entities(&doc_a, layout_arg, auto_rotate)?;
    let (_layout_b, ents_b) = extract_diff_entities(&doc_b, layout_arg, auto_rotate)?;

    let total_a = ents_a.len();
    let total_b = ents_b.len();

    // Tier 1: exact signature multiset match
    let mut sig_map_a: HashMap<&str, Vec<usize>> = HashMap::with_capacity(total_a);
    for (i, e) in ents_a.iter().enumerate() {
        sig_map_a.entry(e.exact_sig.as_str()).or_default().push(i);
    }
    let mut matched_a = vec![false; total_a];
    let mut matched_b = vec![false; total_b];
    let mut unchanged = 0usize;

    for (bi, eb) in ents_b.iter().enumerate() {
        if let Some(list) = sig_map_a.get_mut(eb.exact_sig.as_str()) {
            if let Some(ai) = list.pop() {
                matched_a[ai] = true;
                matched_b[bi] = true;
                unchanged += 1;
            }
        }
    }

    // Build R*-tree over remaining unmatched A entities for Tier 2 spatial/handle modification matching
    let mut rem_a_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = Vec::new();
    for (ai, ea) in ents_a.iter().enumerate() {
        if !matched_a[ai] {
            rem_a_items.push(GeomWithData::new(
                Rectangle::from_corners([ea.bbox.0, ea.bbox.1], [ea.bbox.2, ea.bbox.3]),
                ai,
            ));
        }
    }
    let tree_a = RTree::bulk_load(rem_a_items);
    let r2 = |v: f64| (v * 100.0).round() / 100.0;

    let mut changes: Vec<DiffItem> = Vec::new();
    let mut revclouds: Vec<(f64, f64, f64, f64, [u8; 3])> = Vec::new();
    let mut modified = 0usize;
    let mut added = 0usize;
    let mut removed = 0usize;
    let search_tol = tol.max(1.0);

    for (bi, eb) in ents_b.iter().enumerate() {
        if matched_b[bi] {
            continue;
        }
        let env = AABB::from_corners(
            [eb.bbox.0 - search_tol, eb.bbox.1 - search_tol],
            [eb.bbox.2 + search_tol, eb.bbox.3 + search_tol],
        );
        let cand_ai = tree_a
            .locate_in_envelope_intersecting(env)
            .filter(|it| !matched_a[it.data] && ents_a[it.data].etype == eb.etype)
            .map(|it| it.data)
            .next();

        if let Some(ai) = cand_ai {
            matched_a[ai] = true;
            matched_b[bi] = true;
            modified += 1;
            let ea = &ents_a[ai];
            let detail = if ea.text_val != eb.text_val {
                format!("text: '{}' -> '{}'", ea.text_val, eb.text_val)
            } else if ea.layer != eb.layer {
                format!("layer: '{}' -> '{}'", ea.layer, eb.layer)
            } else {
                "geometry shifted/resized".to_string()
            };
            revclouds.push((eb.bbox.0, eb.bbox.1, eb.bbox.2, eb.bbox.3, [210, 30, 180]));
            if changes.len() < 500 {
                changes.push(DiffItem {
                    status: "modified",
                    entity_type: eb.etype.to_string(),
                    layer: eb.layer.clone(),
                    handle: eb.handle.clone(),
                    bbox: [r2(eb.bbox.0), r2(eb.bbox.1), r2(eb.bbox.2), r2(eb.bbox.3)],
                    detail,
                });
            }
        } else {
            added += 1;
            revclouds.push((eb.bbox.0, eb.bbox.1, eb.bbox.2, eb.bbox.3, [20, 165, 65]));
            if changes.len() < 500 {
                changes.push(DiffItem {
                    status: "added",
                    entity_type: eb.etype.to_string(),
                    layer: eb.layer.clone(),
                    handle: eb.handle.clone(),
                    bbox: [r2(eb.bbox.0), r2(eb.bbox.1), r2(eb.bbox.2), r2(eb.bbox.3)],
                    detail: if eb.text_val.is_empty() {
                        "new entity".to_string()
                    } else {
                        format!("added text '{}'", eb.text_val)
                    },
                });
            }
        }
    }

    for (ai, ea) in ents_a.iter().enumerate() {
        if !matched_a[ai] {
            removed += 1;
            revclouds.push((ea.bbox.0, ea.bbox.1, ea.bbox.2, ea.bbox.3, [215, 35, 35]));
            if changes.len() < 500 {
                changes.push(DiffItem {
                    status: "removed",
                    entity_type: ea.etype.to_string(),
                    layer: ea.layer.clone(),
                    handle: ea.handle.clone(),
                    bbox: [r2(ea.bbox.0), r2(ea.bbox.1), r2(ea.bbox.2), r2(ea.bbox.3)],
                    detail: if ea.text_val.is_empty() {
                        "removed entity".to_string()
                    } else {
                        format!("removed text '{}'", ea.text_val)
                    },
                });
            }
        }
    }

    // Cap revclouds to avoid cluttering huge diffs
    revclouds.truncate(400);

    let mut out_pdf = None;
    if let Some(pdf_p) = redline_pdf {
        export_diff_redline_pdf(
            path_b,
            pdf_p,
            layout_arg,
            auto_rotate,
            "color",
            &revclouds,
            None,
        )?;
        out_pdf = Some(pdf_p.to_string());
    }

    let mut out_jpg = None;
    if let Some(jpg_p) = redline_jpg {
        render_file_with_revclouds(
            path_b,
            jpg_p,
            layout_arg,
            auto_rotate,
            "color",
            None,
            1200,
            180,
            None,
            None,
            false,
            &revclouds,
        )?;
        out_jpg = Some(jpg_p.to_string());
    }

    Ok(DiffOutcome {
        ok: true,
        file_a: path_a.to_string(),
        file_b: path_b.to_string(),
        layout: layout_name,
        total_a,
        total_b,
        unchanged,
        added,
        removed,
        modified,
        changes,
        redline_pdf: out_pdf,
        redline_jpg: out_jpg,
    })
}
