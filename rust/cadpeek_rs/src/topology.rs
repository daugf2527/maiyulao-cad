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
use std::f64::consts::{PI, TAU};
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
    #[serde(default)]
    pub frames_truncated: bool,
    #[serde(default)]
    pub total_frames_detected: usize,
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

    let blk_bboxes = compute_block_bboxes(&doc, &layer_states);

    let mut raw_cands: Vec<((f64, f64, f64, f64), String, String)> = Vec::new();
    let mut raw_h_lines: Vec<(f64, f64, f64, f64, String)> = Vec::new(); // (len, y, x0, x1, layer)
    let mut raw_v_lines: Vec<(f64, f64, f64, f64, String)> = Vec::new(); // (len, x, y0, y1, layer)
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
                    .map(|v| {
                        let (ox, oy) = ocs_xy(p2.normal.z, v.location.x, v.location.y);
                        apply_r(ox, oy)
                    })
                    .collect();
                for &(x, y) in &pts {
                    overall.0 = overall.0.min(x);
                    overall.1 = overall.1.min(y);
                    overall.2 = overall.2.max(x);
                    overall.3 = overall.3.max(y);
                }
                if p2.flags.is_closed() || pts.len() >= 4 {
                    if let Some(bb) = is_rect_vertices(&pts) {
                        raw_cands.push((bb, "polyline2d".to_string(), ly));
                    }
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
                if dx > 1e-6 && dy < dx * 0.005 {
                    raw_h_lines.push((dx, 0.5 * (p0.1 + p1.1), p0.0.min(p1.0), p0.0.max(p1.0), ly));
                } else if dy > 1e-6 && dx < dy * 0.005 {
                    raw_v_lines.push((dy, 0.5 * (p0.0 + p1.0), p0.1.min(p1.1), p0.1.max(p1.1), ly));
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
                    if let Some(&(bx0, by0, bx1, by1)) = blk_bboxes.get(&ins.block_name) {
                        let mir = if ins.normal.z < -0.999 { -1.0 } else { 1.0 };
                        let sx = mir * ins.x_scale();
                        let sy = ins.y_scale();
                        let eff_rot = mir * ins.rotation;
                        let cr = eff_rot.cos();
                        let sr = eff_rot.sin();
                        let (ix, iy) = (mir * ins.insert_point.x, ins.insert_point.y);
                        let bp = br.base_point;
                        let corners = [(bx0, by0), (bx1, by0), (bx1, by1), (bx0, by1)];
                        let mut cmin = (f64::INFINITY, f64::INFINITY);
                        let mut cmax = (f64::NEG_INFINITY, f64::NEG_INFINITY);
                        for (cx, cy) in corners {
                            let lx = (cx - bp.x) * sx;
                            let ly_p = (cy - bp.y) * sy;
                            let wx = ix + lx * cr - ly_p * sr;
                            let wy = iy + lx * sr + ly_p * cr;
                            let (rx, ry) = apply_r(wx, wy);
                            cmin.0 = cmin.0.min(rx);
                            cmin.1 = cmin.1.min(ry);
                            cmax.0 = cmax.0.max(rx);
                            cmax.1 = cmax.1.max(ry);
                        }
                        if cmax.0 > cmin.0 && cmax.1 > cmin.1 {
                            overall.0 = overall.0.min(cmin.0);
                            overall.1 = overall.1.min(cmin.1);
                            overall.2 = overall.2.max(cmax.0);
                            overall.3 = overall.3.max(cmax.1);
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
                }
            }
            _ => {}
        }
    }

    let doc_span = if overall.0.is_finite()
        && overall.1.is_finite()
        && overall.2.is_finite()
        && overall.3.is_finite()
    {
        (overall.2 - overall.0).max(overall.3 - overall.1)
    } else {
        0.0
    };
    let line_min_len = (doc_span * 0.02).max(1e-4);

    let mut h_lines: Vec<(f64, f64, f64, String)> = raw_h_lines
        .into_iter()
        .filter(|(len, _, _, _, _)| *len >= line_min_len)
        .map(|(_, y, x0, x1, ly)| (y, x0, x1, ly))
        .collect();
    let mut v_lines: Vec<(f64, f64, f64, String)> = raw_v_lines
        .into_iter()
        .filter(|(len, _, _, _, _)| *len >= line_min_len)
        .map(|(_, x, y0, y1, ly)| (x, y0, y1, ly))
        .collect();

    // Stitch rectangles from horizontal/vertical lines >= line_min_len (no arbitrary top-N truncation)
    if h_lines.len() >= 2 && v_lines.len() >= 2 {
        h_lines.sort_by(|a, b| (b.2 - b.1).total_cmp(&(a.2 - a.1)));
        v_lines.sort_by(|a, b| (b.2 - b.1).total_cmp(&(a.2 - a.1)));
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
                    if h >= line_min_len && w / h >= 0.4 && w / h <= 3.5 {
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
    // Proportional to drawing span (unit-agnostic: works for mm, cm, m, in, ft) while guarding
    // against distant spatial outliers inflating doc_span.
    let max_cand_side = raw_cands
        .iter()
        .map(|(bb, _, _)| (bb.2 - bb.0).max(bb.3 - bb.1))
        .fold(0.0_f64, f64::max);
    let eff_span = if doc_span > 0.0 { doc_span } else { max_cand_side };
    let span_floor = (eff_span * 0.02).max(1e-4);
    let min_side = if max_cand_side > 1e-4 {
        if eff_span > max_cand_side * 50.0 {
            (max_cand_side * 0.25).max(1e-4)
        } else {
            (max_cand_side * 0.25).max(span_floor)
        }
    } else {
        span_floor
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
    let nest_tol = (min_side * 0.005).max(1e-4);
    for (bb, src, ly, _area) in filtered {
        if kept.iter().any(|(kb, _, _)| box_iou(*kb, bb) > 0.72) {
            continue;
        }
        // Skip small inner titleblock rectangles nested completely inside a much larger frame
        if kept.iter().any(|(kb, _, _)| {
            bb.0 >= kb.0 - nest_tol
                && bb.1 >= kb.1 - nest_tol
                && bb.2 <= kb.2 + nest_tol
                && bb.3 <= kb.3 + nest_tol
                && (bb.2 - bb.0) * (bb.3 - bb.1) < (kb.2 - kb.0) * (kb.3 - kb.1) * 0.55
        }) {
            continue;
        }
        kept.push((bb, src, ly));
    }

    const MAX_FRAMES: usize = 256;
    let total_frames_detected = kept.len();
    let frames_truncated = total_frames_detected > MAX_FRAMES;
    kept.truncate(MAX_FRAMES);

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
        // Pick title text inside frame (preferring bottom-right titleblock, script-neutral)
        let mut best_title = String::new();
        let mut best_score = -1.0_f64;
        for (tx, ty, th, txt) in &texts {
            if *tx >= bb.0 && *tx <= bb.2 && *ty >= bb.1 && *ty <= bb.3 {
                if txt.len() < 2 || txt.chars().all(|c| c.is_ascii_digit() || c == '.' || c == '-') {
                    continue;
                }
                let in_br = *tx >= bb.0 + w * 0.55 && *ty <= bb.1 + h * 0.30;
                let score = *th
                    + if in_br { 50.0 } else { 0.0 }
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
        frames_truncated,
        total_frames_detected,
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
    #[serde(default)]
    pub area_m2: Option<f64>,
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
    #[serde(default)]
    pub leaders_total: usize,
    #[serde(default)]
    pub leaders_truncated: bool,
    #[serde(default)]
    pub loops_total: usize,
    #[serde(default)]
    pub loops_truncated: bool,
    #[serde(default)]
    pub area_checks_truncated: bool,
    #[serde(default)]
    pub noding_skipped: bool,
    #[serde(default)]
    pub insunits: i16,
    #[serde(default)]
    pub insunits_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_mismatch_warning: Option<crate::UnitMismatchWarning>,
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
fn node_open_segments_ex(
    segments: &[((f64, f64), (f64, f64))],
    snap_tol: f64,
) -> (Vec<((f64, f64), (f64, f64))>, bool) {
    let n = segments.len();
    if n < 2 {
        return (segments.to_vec(), false);
    }
    if n > 30_000 {
        return (segments.to_vec(), true);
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
    (out, false)
}

fn closest_point_on_segment(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let len2 = dx * dx + dy * dy;
    if len2 <= 1e-12 {
        return a;
    }
    let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0);
    (a.0 + t * dx, a.1 + t * dy)
}

/// Snap open/dangling segment endpoints within `gap_tol` without distorting already-closed
/// junctions or short double-line wall spacings.
pub(crate) fn snap_open_segment_endpoints(
    segments: &[((f64, f64), (f64, f64))],
    gap_tol: f64,
) -> Vec<((f64, f64), (f64, f64))> {
    if !gap_tol.is_finite() || gap_tol <= 1e-3 || segments.len() < 2 || segments.len() > 30_000 {
        return segments.to_vec();
    }
    let n = segments.len();
    let mut eps: Vec<(f64, f64)> = Vec::with_capacity(n * 2);
    for &(a, b) in segments {
        eps.push(a);
        eps.push(b);
    }

    let ep_items: Vec<GeomWithData<[f64; 2], usize>> = eps
        .iter()
        .enumerate()
        .map(|(idx, &p)| GeomWithData::new([p.0, p.1], idx))
        .collect();
    let ep_tree = RTree::bulk_load(ep_items);

    let seg_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = segments
        .iter()
        .enumerate()
        .map(|(i, &(a, b))| {
            GeomWithData::new(
                Rectangle::from_corners([a.0.min(b.0), a.1.min(b.1)], [a.0.max(b.0), a.1.max(b.1)]),
                i,
            )
        })
        .collect();
    let seg_tree = RTree::bulk_load(seg_items);

    let conn_tol = (gap_tol * 0.1).min(1e-3).max(1e-6);
    let mut connected = vec![false; n * 2];
    for (ei, &p) in eps.iter().enumerate() {
        let si = ei / 2;
        let env = AABB::from_corners([p.0 - conn_tol, p.1 - conn_tol], [p.0 + conn_tol, p.1 + conn_tol]);
        let mut is_conn = false;
        for cand in ep_tree.locate_in_envelope_intersecting(env) {
            let oj = cand.data;
            if oj / 2 == si {
                continue;
            }
            let q = eps[oj];
            if (p.0 - q.0).hypot(p.1 - q.1) <= conn_tol {
                is_conn = true;
                break;
            }
        }
        if !is_conn {
            for cand in seg_tree.locate_in_envelope_intersecting(env) {
                let sj = cand.data;
                if sj == si {
                    continue;
                }
                let proj = closest_point_on_segment(p, segments[sj].0, segments[sj].1);
                if (p.0 - proj.0).hypot(p.1 - proj.1) <= conn_tol {
                    is_conn = true;
                    break;
                }
            }
        }
        connected[ei] = is_conn;
    }

    let mut new_eps = eps.clone();
    let mut snapped_to_conn = vec![false; n * 2];
    for (ei, &p) in eps.iter().enumerate() {
        if connected[ei] {
            continue;
        }
        let si = ei / 2;
        let env = AABB::from_corners([p.0 - gap_tol, p.1 - gap_tol], [p.0 + gap_tol, p.1 + gap_tol]);
        let mut best_d = gap_tol;
        let mut best_pt: Option<(f64, f64)> = None;
        for cand in ep_tree.locate_in_envelope_intersecting(env) {
            let oj = cand.data;
            if oj / 2 == si || !connected[oj] {
                continue;
            }
            let q = eps[oj];
            let d = (p.0 - q.0).hypot(p.1 - q.1);
            if d <= best_d {
                best_d = d;
                best_pt = Some(q);
            }
        }
        if let Some(q) = best_pt {
            new_eps[ei] = q;
            snapped_to_conn[ei] = true;
        }
    }

    // Cluster remaining open endpoints mutually within `gap_tol`
    let mut uf: Vec<usize> = (0..(n * 2)).collect();
    fn uf_find(uf: &mut [usize], mut x: usize) -> usize {
        while uf[x] != x {
            uf[x] = uf[uf[x]];
            x = uf[x];
        }
        x
    }
    for (ei, &p) in eps.iter().enumerate() {
        if connected[ei] || snapped_to_conn[ei] {
            continue;
        }
        let si = ei / 2;
        let env = AABB::from_corners([p.0 - gap_tol, p.1 - gap_tol], [p.0 + gap_tol, p.1 + gap_tol]);
        for cand in ep_tree.locate_in_envelope_intersecting(env) {
            let oj = cand.data;
            if oj <= ei || oj / 2 == si || connected[oj] || snapped_to_conn[oj] {
                continue;
            }
            let q = eps[oj];
            if (p.0 - q.0).hypot(p.1 - q.1) <= gap_tol {
                let ri = uf_find(&mut uf, ei);
                let rj = uf_find(&mut uf, oj);
                if ri != rj {
                    uf[ri] = rj;
                }
            }
        }
    }
    let mut clusters: HashMap<usize, Vec<usize>> = HashMap::new();
    for ei in 0..(n * 2) {
        if connected[ei] || snapped_to_conn[ei] {
            continue;
        }
        let r = uf_find(&mut uf, ei);
        clusters.entry(r).or_default().push(ei);
    }
    let mut matched_open = vec![false; n * 2];
    for (_root, members) in clusters {
        if members.len() < 2 {
            continue;
        }
        let (mut sx, mut sy) = (0.0, 0.0);
        for &ei in &members {
            sx += eps[ei].0;
            sy += eps[ei].1;
        }
        let cnt = members.len() as f64;
        let centroid = (sx / cnt, sy / cnt);
        for &ei in &members {
            new_eps[ei] = centroid;
            matched_open[ei] = true;
        }
    }

    // Finally, snap any still-dangling open endpoint to the nearest segment T-junction within `gap_tol`
    for (ei, &p) in eps.iter().enumerate() {
        if connected[ei] || snapped_to_conn[ei] || matched_open[ei] {
            continue;
        }
        let si = ei / 2;
        let env = AABB::from_corners([p.0 - gap_tol, p.1 - gap_tol], [p.0 + gap_tol, p.1 + gap_tol]);
        let mut best_d = gap_tol;
        let mut best_pt: Option<(f64, f64)> = None;
        for cand in seg_tree.locate_in_envelope_intersecting(env) {
            let sj = cand.data;
            if sj == si {
                continue;
            }
            let proj = closest_point_on_segment(p, new_eps[2 * sj], new_eps[2 * sj + 1]);
            let d = (p.0 - proj.0).hypot(p.1 - proj.1);
            if d <= best_d {
                best_d = d;
                best_pt = Some(proj);
            }
        }
        if let Some(proj) = best_pt {
            new_eps[ei] = proj;
        }
    }

    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let a = new_eps[2 * i];
        let b = new_eps[2 * i + 1];
        if (b.0 - a.0).hypot(b.1 - a.1) > 1e-6 {
            out.push((a, b));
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
    extract_cycles_from_open_segments_ex(segments, snap_tol).0
}

fn extract_cycles_from_open_segments_ex(
    segments: &[((f64, f64), (f64, f64))],
    snap_tol: f64,
) -> (Vec<Vec<[f64; 2]>>, bool) {
    if segments.len() < 3 {
        return (Vec::new(), false);
    }
    let (noded, noding_skipped) = node_open_segments_ex(segments, snap_tol);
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
    (cycles, noding_skipped)
}

fn parse_first_number(s: &str) -> Option<f64> {
    static NUM_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let re = NUM_RE
        .get_or_init(|| Regex::new(r"[-+]?\d+(?:\.\d+)?").ok())
        .as_ref()?;
    re.find(s)?.as_str().parse::<f64>().ok()
}

fn parse_claimed_area_m2(s: &str) -> Option<f64> {
    static AREA_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let re = AREA_RE
        .get_or_init(|| {
            Regex::new(
                r"(?i)(?:面积|S|A)\s*[=：:]?\s*(\d+(?:[.,]\d+)*)\s*(?:m2|m²|㎡)|(\d+(?:[.,]\d+)*)\s*(?:m2|m²|㎡)",
            )
            .ok()
        })
        .as_ref()?;
    let caps = re.captures(s)?;
    let raw = caps.get(1).or_else(|| caps.get(2))?.as_str();
    let normalized = match (raw.rfind(','), raw.rfind('.')) {
        (Some(c_pos), Some(d_pos)) => {
            if c_pos > d_pos {
                raw.replace('.', "").replace(',', ".")
            } else {
                raw.replace(',', "")
            }
        }
        (Some(_), None) => {
            let parts: Vec<&str> = raw.split(',').collect();
            let is_thousands = parts.len() >= 2
                && (1..=3).contains(&parts[0].len())
                && !parts[0].starts_with('0')
                && parts[0].bytes().all(|b| b.is_ascii_digit())
                && parts[1..]
                    .iter()
                    .all(|g| g.len() == 3 && g.bytes().all(|b| b.is_ascii_digit()));
            if is_thousands {
                raw.replace(',', "")
            } else {
                raw.replace(',', ".")
            }
        }
        _ => raw.to_string(),
    };
    normalized.parse::<f64>().ok()
}

fn resolve_insunits_info(code: i16) -> (i16, String, Option<f64>) {
    match code {
        1 => (1, "inches".to_string(), Some(0.00064516)),
        2 => (2, "feet".to_string(), Some(0.092903)),
        3 => (3, "miles".to_string(), Some(1609.344 * 1609.344)),
        4 => (4, "millimeters".to_string(), Some(1e-6)),
        5 => (5, "centimeters".to_string(), Some(1e-4)),
        6 => (6, "meters".to_string(), Some(1.0)),
        7 => (7, "kilometers".to_string(), Some(1e6)),
        8 => (8, "microinches".to_string(), Some(25.4e-6 * 25.4e-6)),
        9 => (9, "mils".to_string(), Some(25.4e-3 * 25.4e-3)),
        10 => (10, "yards".to_string(), Some(0.9144 * 0.9144)),
        14 => (14, "decimeters".to_string(), Some(1e-2)),
        _ => (code, "unitless".to_string(), None),
    }
}

fn is_standard_dim_annotation(s: &str) -> bool {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return true;
    }
    let norm = trimmed
        .to_ascii_uppercase()
        .replace('(', " ")
        .replace(')', " ")
        .replace('/', " ")
        .replace(',', " ");
    let tokens: Vec<&str> = norm
        .split_whitespace()
        .map(|t| t.trim_matches('.'))
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        return true;
    }
    tokens.iter().all(|&tok| {
        matches!(
            tok,
            "EQ"
                | "EQUAL"
                | "TYP"
                | "TYPICAL"
                | "REF"
                | "MIN"
                | "MAX"
                | "NTS"
                | "N.T.S"
                | "VARIES"
                | "VAR"
                | "SIM"
                | "MATCH"
                | "VIF"
                | "VERIFY"
                | "HOLD"
                | "TBD"
                | "UNO"
                | "CLR"
                | "CL"
                | "均分"
                | "等分"
                | "对称"
                | "参考"
                | "见详图"
                | "待定"
        )
    })
}

fn tessellate_bulge_arc_ocs(
    pts: &mut Vec<(f64, f64)>,
    p0: (f64, f64),
    p1: (f64, f64),
    bulge: f64,
) {
    if bulge.abs() < 1e-6 {
        pts.push(p1);
        return;
    }
    let dx = p1.0 - p0.0;
    let dy = p1.1 - p0.1;
    let chord = dx.hypot(dy);
    if chord < 1e-9 {
        pts.push(p1);
        return;
    }
    let theta = 4.0 * bulge.atan();
    let half = 0.5 * theta;
    let sin_h = half.sin();
    if sin_h.abs() < 1e-9 {
        pts.push(p1);
        return;
    }
    let r = (chord / (2.0 * sin_h)).abs();
    let d_perp = r * half.cos() * if bulge >= 0.0 { 1.0 } else { -1.0 };
    let mx = 0.5 * (p0.0 + p1.0);
    let my = 0.5 * (p0.1 + p1.1);
    let nx = -dy / chord;
    let ny = dx / chord;
    let cx = mx + nx * d_perp;
    let cy = my + ny * d_perp;
    let a0 = (p0.1 - cy).atan2(p0.0 - cx);
    let steps = ((theta.abs() * 8.0).ceil() as usize).clamp(4, 32);
    for s in 1..=steps {
        let a = a0 + theta * (s as f64) / (steps as f64);
        pts.push((cx + r * a.cos(), cy + r * a.sin()));
    }
}

fn point_in_polygon(px: f64, py: f64, poly: &[[f64; 2]]) -> bool {
    if poly.len() < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let xi = poly[i][0];
        let yi = poly[i][1];
        let xj = poly[j][0];
        let yj = poly[j][1];
        let intersect = ((yi > py) != (yj > py))
            && (px < (xj - xi) * (py - yi) / (yj - yi + 1e-30) + xi);
        if intersect {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn point_to_bbox_dist(px: f64, py: f64, bb: [f64; 4]) -> f64 {
    let dx = if px < bb[0] {
        bb[0] - px
    } else if px > bb[2] {
        px - bb[2]
    } else {
        0.0
    };
    let dy = if py < bb[1] {
        bb[1] - py
    } else if py > bb[3] {
        py - bb[3]
    } else {
        0.0
    };
    dx.hypot(dy)
}

pub fn audit_impl(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
) -> Result<AuditOutcome, String> {
    audit_impl_opts(path_str, layout_arg, auto_rotate, None, &[])
}

pub fn audit_impl_opts(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    bbox_filter: Option<[f64; 4]>,
    layers: &[String],
) -> Result<AuditOutcome, String> {
    let (doc, _probe, _) = load_cached_doc(Path::new(path_str))?;
    audit_doc_filtered(&doc, layout_arg, auto_rotate, None, bbox_filter, layers)
}

pub fn audit_impl_ex(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    gap_tol: f64,
) -> Result<AuditOutcome, String> {
    let (doc, _probe, _) = load_cached_doc(Path::new(path_str))?;
    audit_doc_ex(&doc, layout_arg, auto_rotate, gap_tol)
}

pub(crate) fn audit_doc(
    doc: &CadDocument,
    layout_arg: &str,
    auto_rotate: bool,
) -> Result<AuditOutcome, String> {
    audit_doc_filtered(doc, layout_arg, auto_rotate, None, None, &[])
}

pub(crate) fn audit_doc_ex(
    doc: &CadDocument,
    layout_arg: &str,
    auto_rotate: bool,
    gap_tol: f64,
) -> Result<AuditOutcome, String> {
    audit_doc_filtered(doc, layout_arg, auto_rotate, Some(gap_tol), None, &[])
}

pub(crate) fn audit_doc_filtered(
    doc: &CadDocument,
    layout_arg: &str,
    auto_rotate: bool,
    gap_tol_opt: Option<f64>,
    bbox_filter: Option<[f64; 4]>,
    layers: &[String],
) -> Result<AuditOutcome, String> {
    let layer_states = build_layer_states(doc);
    let blk_bboxes = compute_block_bboxes(doc, &layer_states);
    let (raw_layout, _br_h, ents, _) = resolve_active_layout(doc, layout_arg, &layer_states)?;
    let scale_ctx = crate::DrawingScaleContext::from_doc_and_ents(doc, &ents, &layer_states, &blk_bboxes);
    let gap_tol = gap_tol_opt.unwrap_or_else(|| scale_ctx.default_gap_tol());
    let area_eps = scale_ctx.min_area_eps();
    let geom_snap_tol = scale_ctx.default_gap_tol().min(1e-2);
    let layer_set: std::collections::HashSet<String> = layers
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let ucs_deg = if auto_rotate {
        detect_ucs_deg(doc, &raw_layout, &ents, &layer_states)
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
    let (insunits, insunits_name, unit_to_m2) = resolve_insunits_info(doc.header.insertion_units);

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
    let mut raw_leaders: Vec<(&'static str, [f64; 2], [f64; 2], String)> = Vec::new();

    // Closed contours & open line segments for i_overlay topology
    let mut closed_contours: Vec<(Vec<[f64; 2]>, &'static str, String)> = Vec::new();
    let mut open_segments: Vec<((f64, f64), (f64, f64))> = Vec::new();

    // Expand top-level single-INSERT wrapper (e.g. 10-15) so audit inspects real inner geometry & dims
    let id_mat = [1.0_f64, 0.0, 0.0, 1.0, 0.0, 0.0];
    let top_vis = ents.iter().filter(|&&e| entity_is_visible(e, &layer_states)).count();
    let mut work_ents: Vec<(&EntityType, [f64; 6], f64, bool)> = Vec::with_capacity(ents.len());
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
                        let mir = if ins.normal.z < -0.999 { -1.0 } else { 1.0 };
                        let sx = mir * ins.x_scale();
                        let sy = ins.y_scale();
                        let eff_rot = mir * ins.rotation;
                        let cr = eff_rot.cos();
                        let sr = eff_rot.sin();
                        let (ix, iy) = (mir * ins.insert_point.x, ins.insert_point.y);
                        let bp = br.base_point;
                        let a = cr * sx;
                        let b = -sr * sy;
                        let c = sr * sx;
                        let d = cr * sy;
                        let tx = ix - (a * bp.x + b * bp.y);
                        let ty = iy - (c * bp.x + d * bp.y);
                        let mat = [a, b, c, d, tx, ty];
                        let sc_avg = 0.5 * (sx.abs() + sy.abs());
                        for &bh in &br.entity_handles {
                            if let Some(be) = doc.get_entity(bh) {
                                work_ents.push((be, mat, sc_avg, false));
                            }
                        }
                        continue;
                    }
                }
            }
            work_ents.push((e, id_mat, 1.0, true));
        }
    } else {
        for &e in &ents {
            work_ents.push((e, id_mat, 1.0, true));
        }
    }

    for (e, mat, sc_avg, is_identity) in work_ents {
        if !entity_is_visible(e, &layer_states) {
            continue;
        }
        let xf = |lx: f64, ly_p: f64| -> (f64, f64) {
            let wx = mat[0] * lx + mat[1] * ly_p + mat[4];
            let wy = mat[2] * lx + mat[3] * ly_p + mat[5];
            apply_r(wx, wy)
        };
        let ly = e.common().layer.clone();
        if !layer_set.is_empty() && !layer_set.contains(&ly.to_ascii_lowercase()) {
            continue;
        }
        let h_hex = format!("{:X}", e.common().handle.value());
        let dt = dxftype_name(e);
        let world_bb = if is_identity {
            entity_bbox_rotated(doc, e, &blk_bboxes, cos_a, sin_a, do_rot)
        } else if let Some((lx0, ly0, lx1, ly1)) =
            entity_bbox_rotated(doc, e, &blk_bboxes, 1.0, 0.0, false)
        {
            let mut xmin = f64::INFINITY;
            let mut ymin = f64::INFINITY;
            let mut xmax = f64::NEG_INFINITY;
            let mut ymax = f64::NEG_INFINITY;
            for (cx, cy) in [(lx0, ly0), (lx1, ly0), (lx1, ly1), (lx0, ly1)] {
                let (wx, wy) = xf(cx, cy);
                xmin = xmin.min(wx);
                ymin = ymin.min(wy);
                xmax = xmax.max(wx);
                ymax = ymax.max(wy);
            }
            if xmin.is_finite() && ymin.is_finite() && xmax.is_finite() && ymax.is_finite() {
                Some((xmin, ymin, xmax, ymax))
            } else {
                None
            }
        } else {
            None
        };
        if let Some([bx0, by0, bx1, by1]) = bbox_filter {
            let Some((wx0, wy0, wx1, wy1)) = world_bb else {
                continue;
            };
            if wx1 < bx0 || wx0 > bx1 || wy1 < by0 || wy0 > by1 {
                continue;
            }
        }

        // Index non-text, non-leader geometry into R*-tree for leader semantic binding
        if !matches!(
            e,
            EntityType::Text(_)
                | EntityType::MText(_)
                | EntityType::Leader(_)
                | EntityType::MultiLeader(_)
                | EntityType::Viewport(_)
        ) {
            if let Some((x0, y0, x1, y1)) = world_bb {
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
                let ov_clean = strip_mtext_formatting(&base.text).trim().to_string();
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
                let has_assoc = ov.contains("<>") || ov_clean.contains("<>");
                let is_explicit = !ov_clean.is_empty() && !has_assoc;
                let shown = if is_explicit {
                    ov_clean.clone()
                } else if !blk_shown.is_empty() {
                    blk_shown
                } else if has_assoc {
                    let meas_str = format!("{:.2}", meas.abs());
                    ov_clean.replace("<>", &meas_str)
                } else {
                    String::new()
                };
                if meas.is_finite() && meas.abs() > 1e-6 && !shown.is_empty() {
                    let parsed = parse_first_number(&shown);
                    let ratio = parsed.filter(|&v| v > 0.0).map(|v| v / meas.abs());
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
                    let tail = ld.vertices.last().unwrap_or(tip);
                    let (rx, ry) = xf(tip.x, tip.y);
                    let (tx, ty) = xf(tail.x, tail.y);
                    raw_leaders.push(("LEADER", [rx, ry], [tx, ty], String::new()));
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
                    let (tx, ty) = xf(ml.context.text_location.x, ml.context.text_location.y);
                    raw_leaders.push(("MULTILEADER", [rx, ry], [tx, ty], txt));
                }
            }
            EntityType::Line(ln) => {
                let p0 = xf(ln.start.x, ln.start.y);
                let p1 = xf(ln.end.x, ln.end.y);
                if (p1.0 - p0.0).hypot(p1.1 - p0.1) > 1e-5 {
                    open_segments.push((p0, p1));
                }
            }
            EntityType::Arc(a) => {
                let r = a.radius.abs();
                if r > (scale_ctx.sheet_diag * 1e-6).max(1e-6) {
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
                let n = lp.vertices.len();
                if n >= 2 {
                    let close_dist = (lp.vertices[0].location.x - lp.vertices[n - 1].location.x)
                        .hypot(lp.vertices[0].location.y - lp.vertices[n - 1].location.y);
                    let treat_closed = lp.is_closed || (n >= 3 && close_dist < 1e-3);
                    let segs = if lp.is_closed { n } else { n - 1 };
                    let mut ocs_pts = Vec::with_capacity(n + 8);
                    ocs_pts.push((lp.vertices[0].location.x, lp.vertices[0].location.y));
                    for i in 0..segs {
                        let v0 = &lp.vertices[i];
                        let v1 = &lp.vertices[(i + 1) % n];
                        tessellate_bulge_arc_ocs(
                            &mut ocs_pts,
                            (v0.location.x, v0.location.y),
                            (v1.location.x, v1.location.y),
                            v0.bulge,
                        );
                    }
                    let mut pts: Vec<[f64; 2]> = ocs_pts
                        .into_iter()
                        .map(|(vx, vy)| {
                            let (ox, oy) = ocs_xy(lp.normal.z, vx, vy);
                            let (rx, ry) = xf(ox, oy);
                            [rx, ry]
                        })
                        .collect();
                    if treat_closed {
                        if pts.len() >= 4
                            && (pts[0][0] - pts[pts.len() - 1][0])
                                .hypot(pts[0][1] - pts[pts.len() - 1][1])
                                < 1e-4
                        {
                            pts.pop();
                        }
                        if pts.len() >= 3 && contour_signed_area(&pts).abs() > 1e-2 {
                            closed_contours.push((pts, "lwpolyline", ly));
                        }
                    } else {
                        for w in pts.windows(2) {
                            if (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]) > 1e-4 {
                                open_segments.push(((w[0][0], w[0][1]), (w[1][0], w[1][1])));
                            }
                        }
                    }
                }
            }
            EntityType::Polyline2D(p2) => {
                let n = p2.vertices.len();
                if n >= 2 {
                    let close_dist = (p2.vertices[0].location.x - p2.vertices[n - 1].location.x)
                        .hypot(p2.vertices[0].location.y - p2.vertices[n - 1].location.y);
                    let is_closed = p2.flags.is_closed();
                    let treat_closed = is_closed || (n >= 3 && close_dist < 1e-3);
                    let segs = if is_closed { n } else { n - 1 };
                    let mut ocs_pts = Vec::with_capacity(n + 8);
                    ocs_pts.push((p2.vertices[0].location.x, p2.vertices[0].location.y));
                    for i in 0..segs {
                        let v0 = &p2.vertices[i];
                        let v1 = &p2.vertices[(i + 1) % n];
                        tessellate_bulge_arc_ocs(
                            &mut ocs_pts,
                            (v0.location.x, v0.location.y),
                            (v1.location.x, v1.location.y),
                            v0.bulge,
                        );
                    }
                    let mut pts: Vec<[f64; 2]> = ocs_pts
                        .into_iter()
                        .map(|(vx, vy)| {
                            let (ox, oy) = ocs_xy(p2.normal.z, vx, vy);
                            let (rx, ry) = xf(ox, oy);
                            [rx, ry]
                        })
                        .collect();
                    if treat_closed {
                        if pts.len() >= 4
                            && (pts[0][0] - pts[pts.len() - 1][0])
                                .hypot(pts[0][1] - pts[pts.len() - 1][1])
                                < 1e-4
                        {
                            pts.pop();
                        }
                        if pts.len() >= 3 && contour_signed_area(&pts).abs() > 1e-2 {
                            closed_contours.push((pts, "polyline2d", ly));
                        }
                    } else {
                        for w in pts.windows(2) {
                            if (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]) > 1e-4 {
                                open_segments.push(((w[0][0], w[0][1]), (w[1][0], w[1][1])));
                            }
                        }
                    }
                }
            }
            EntityType::Spline(sp) => {
                let eval_pts = crate::eval_spline_2d(sp);
                if eval_pts.len() >= 2 {
                    let mut pts: Vec<[f64; 2]> = eval_pts
                        .into_iter()
                        .map(|(x, y)| {
                            let (rx, ry) = xf(x, y);
                            [rx, ry]
                        })
                        .collect();
                    let close_dist = (pts[0][0] - pts[pts.len() - 1][0])
                        .hypot(pts[0][1] - pts[pts.len() - 1][1]);
                    if sp.flags.closed || (pts.len() >= 3 && close_dist < 1e-3) {
                        if pts.len() >= 4 && close_dist < 1e-4 {
                            pts.pop();
                        }
                        if pts.len() >= 3 && contour_signed_area(&pts).abs() > 1e-2 {
                            closed_contours.push((pts, "spline", ly));
                        }
                    } else {
                        for w in pts.windows(2) {
                            if (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]) > 1e-4 {
                                open_segments.push(((w[0][0], w[0][1]), (w[1][0], w[1][1])));
                            }
                        }
                    }
                }
            }
            EntityType::Ellipse(el) => {
                let a_len = el.major_axis.x.hypot(el.major_axis.y);
                if a_len > 1e-4 {
                    let norm = if el.normal.x.hypot(el.normal.y).hypot(el.normal.z) > 1e-9 {
                        el.normal.normalize()
                    } else {
                        acadrust::Vector3::new(0.0, 0.0, 1.0)
                    };
                    let minor_vec = norm.cross(&el.major_axis);
                    let mut sweep = el.end_parameter - el.start_parameter;
                    if sweep <= 1e-9 {
                        sweep += TAU;
                    }
                    let is_full = (sweep - TAU).abs() < 1e-3;
                    let steps = if is_full {
                        48
                    } else {
                        ((sweep * 8.0).ceil() as usize).clamp(8, 48)
                    };
                    let mut pts = Vec::with_capacity(steps + 1);
                    let limit = if is_full { steps } else { steps + 1 };
                    for i in 0..limit {
                        let t = el.start_parameter + sweep * (i as f64 / steps as f64);
                        let wx = el.center.x
                            + el.major_axis.x * t.cos()
                            + minor_vec.x * el.minor_axis_ratio * t.sin();
                        let wy = el.center.y
                            + el.major_axis.y * t.cos()
                            + minor_vec.y * el.minor_axis_ratio * t.sin();
                        let (rx, ry) = xf(wx, wy);
                        pts.push([rx, ry]);
                    }
                    if is_full {
                        if pts.len() >= 3 && contour_signed_area(&pts).abs() > area_eps {
                            closed_contours.push((pts, "ellipse", ly));
                        }
                    } else {
                        for w in pts.windows(2) {
                            if (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]) > 1e-5 {
                                open_segments.push(((w[0][0], w[0][1]), (w[1][0], w[1][1])));
                            }
                        }
                    }
                }
            }
            EntityType::Circle(c) => {
                let r = c.radius.abs();
                if r > (scale_ctx.sheet_diag * 1e-6).max(1e-6) {
                    let (cx, cy) = ocs_xy(c.normal.z, c.center.x, c.center.y);
                    let mut pts = Vec::with_capacity(48);
                    for i in 0..48 {
                        let a = TAU * (i as f64 / 48.0);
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
        } else if is_standard_dim_annotation(&pd.shown) {
            continue;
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
    const MAX_LEADERS: usize = 1000;
    let leaders_total = raw_leaders.len();
    let leaders_truncated = leaders_total > MAX_LEADERS;
    let max_leader_text_d = scale_ctx.leader_text_max_dist();
    let max_leader_geom_d2 = scale_ctx.leader_geom_max_dist().powi(2);
    let rtree = RTree::bulk_load(rtree_items);
    let mut leader_bindings: Vec<LeaderBinding> = Vec::with_capacity(leaders_total.min(MAX_LEADERS));
    for (ltype, tip, tail, mut txt) in raw_leaders.into_iter().take(MAX_LEADERS) {
        if txt.is_empty() && !text_items.is_empty() {
            if let Some((tx, ty, best_t)) = text_items.iter().min_by(|a, b| {
                let da = (a.0 - tail[0]).hypot(a.1 - tail[1]);
                let db = (b.0 - tail[0]).hypot(b.1 - tail[1]);
                da.total_cmp(&db)
            }) {
                if (tx - tail[0]).hypot(ty - tail[1]) <= max_leader_text_d {
                    txt = best_t.clone();
                }
            }
        }
        let nearest = rtree.nearest_neighbor(tip);
        let (th, tt, tl, td) = if let Some(item) = nearest {
            let d2 = rstar::PointDistance::distance_2(item, &tip);
            if d2 <= max_leader_geom_d2 {
                let meta = &geom_metas[item.data];
                (
                    Some(meta.handle.clone()),
                    Some(meta.etype.to_string()),
                    Some(meta.layer.clone()),
                    Some(r2(d2.sqrt())),
                )
            } else {
                (None, None, None, None)
            }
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

    // Stitch open segments into minimal planar cycles (scale-adaptive gap & area floor)
    let open_segments_processed = open_segments.len();
    let stitched_input = if gap_tol.is_finite() && gap_tol > geom_snap_tol {
        snap_open_segment_endpoints(&open_segments, gap_tol)
    } else {
        open_segments.clone()
    };
    let (stitched_cycles, noding_skipped) =
        extract_cycles_from_open_segments_ex(&stitched_input, geom_snap_tol);
    let stitched_open_cycles = stitched_cycles.len();

    // Unmerged minimal closed faces (1-to-1 with Old Shapely `polygonize` per-room faces)
    struct MinimalFace {
        area: f64,
        bb: [f64; 4],
        src: &'static str,
        ly: String,
        pts: Vec<[f64; 2]>,
    }
    let mut minimal_faces: Vec<MinimalFace> =
        Vec::with_capacity(closed_contours.len() + stitched_cycles.len());
    let mut add_face = |pts: Vec<[f64; 2]>, src: &'static str, ly: String| {
        let area = contour_signed_area(&pts).abs();
        if area < area_eps {
            return;
        }
        let mut bb = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        for p in &pts {
            bb[0] = bb[0].min(p[0]);
            bb[1] = bb[1].min(p[1]);
            bb[2] = bb[2].max(p[0]);
            bb[3] = bb[3].max(p[1]);
        }
        minimal_faces.push(MinimalFace {
            area,
            bb,
            src,
            ly,
            pts,
        });
    };
    for (c, src, ly) in &closed_contours {
        add_face(c.clone(), src, ly.clone());
    }
    for c in &stitched_cycles {
        add_face(c.clone(), "stitched_segments", "MIXED".to_string());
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
            if net > area_eps {
                total_net_area_cad += net;
            }
        }
    }

    minimal_faces.sort_by(|a, b| b.area.total_cmp(&a.area));
    const MAX_TOP_LOOPS: usize = 500;
    let loops_total = minimal_faces.len();
    let loops_truncated = loops_total > MAX_TOP_LOOPS;

    let mut top_loops: Vec<TopologyLoop> = Vec::with_capacity(loops_total.min(MAX_TOP_LOOPS));
    for (i, face) in minimal_faces.iter().take(MAX_TOP_LOOPS).enumerate() {
        let lbl = text_items
            .iter()
            .find(|(tx, ty, _)| point_in_polygon(*tx, *ty, &face.pts))
            .or_else(|| {
                text_items.iter().find(|(tx, ty, _)| {
                    *tx >= face.bb[0]
                        && *tx <= face.bb[2]
                        && *ty >= face.bb[1]
                        && *ty <= face.bb[3]
                })
            })
            .map(|(_, _, t)| t.clone());
        let area_m2 = unit_to_m2.map(|f| (face.area * f * 1000.0).round() / 1000.0);
        top_loops.push(TopologyLoop {
            index: i + 1,
            source: face.src,
            layer: face.ly.clone(),
            area_cad: r2(face.area),
            area_m2_mm_unit: (face.area * 1e-6 * 1000.0).round() / 1000.0,
            area_m2,
            bbox: [
                r2(face.bb[0]),
                r2(face.bb[1]),
                r2(face.bb[2]),
                r2(face.bb[3]),
            ],
            label: lbl,
        });
    }

    // Cross-check claimed m² areas in drawing texts using spatial point-in-polygon / bbox proximity
    const MAX_AREA_CHECKS: usize = 100;
    let mut area_checks: Vec<AreaCheckItem> = Vec::new();
    let mut area_checks_truncated = false;
    for (tx, ty, txt) in &text_items {
        if let Some(claimed) = parse_claimed_area_m2(txt) {
            if claimed <= 0.0 {
                continue;
            }
            if area_checks.len() >= MAX_AREA_CHECKS {
                area_checks_truncated = true;
                break;
            }
            // Prefer loops that strictly contain (tx, ty); fallback to nearby bbox proximity
            let containing: Vec<&MinimalFace> = minimal_faces
                .iter()
                .filter(|f| point_in_polygon(*tx, *ty, &f.pts))
                .collect();
            let candidate_faces: Vec<&MinimalFace> = if !containing.is_empty() {
                containing
            } else {
                minimal_faces
                    .iter()
                    .filter(|f| {
                        let w = (f.bb[2] - f.bb[0]).abs();
                        let h = (f.bb[3] - f.bb[1]).abs();
                        let tol = (w.max(h) * 0.25).max(5.0);
                        point_to_bbox_dist(*tx, *ty, f.bb) <= tol
                    })
                    .collect()
            };

            let best = candidate_faces
                .into_iter()
                .flat_map(|f| {
                    let mut opts = Vec::with_capacity(2);
                    if let Some(factor) = unit_to_m2 {
                        let m2 = f.area * factor;
                        if m2 > 1e-4 {
                            opts.push(m2);
                        }
                    } else {
                        let mm_m2 = f.area * 1e-6;
                        if mm_m2 > 1e-4 {
                            opts.push(mm_m2);
                        }
                        if f.area > 1e-4 {
                            opts.push(f.area);
                        }
                    }
                    opts
                })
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
        }
    }

    let unit_mismatch_warning = crate::detect_unit_mismatch_for_doc(doc, &ents);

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
        leaders_total,
        leaders_truncated,
        loops_total,
        loops_truncated,
        area_checks_truncated,
        noding_skipped,
        insunits,
        insunits_name,
        unit_mismatch_warning,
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

#[derive(Serialize, Clone, Debug)]
pub struct DiffAlignmentInfo {
    pub requested: bool,
    pub applied: bool,
    pub method: String,
    pub scale: f64,
    pub rotation_deg: f64,
    pub translation: [f64; 2],
    pub inliers: usize,
    pub total_landmarks: usize,
    pub rms_error: f64,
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
    #[serde(default)]
    pub changes_truncated: bool,
    #[serde(default)]
    pub revclouds_truncated: bool,
    #[serde(default)]
    pub total_changes: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alignment: Option<DiffAlignmentInfo>,
}

struct DiffEnt {
    handle: String,
    etype: &'static str,
    layer: String,
    bbox: (f64, f64, f64, f64),
    anchor_xy: (f64, f64),
    exact_sig: String,
    text_val: String,
}

/// 2D orientation-preserving similarity transform:
/// `x' = a * x - b * y + tx`, `y' = b * x + a * y + ty`
/// where `scale = hypot(a, b)` and `rot_rad = atan2(b, a)`.
#[derive(Clone, Copy, Debug)]
struct Similarity2D {
    a: f64,
    b: f64,
    tx: f64,
    ty: f64,
    scale: f64,
    rot_rad: f64,
}

impl Similarity2D {
    fn from_ab_t(a: f64, b: f64, tx: f64, ty: f64) -> Option<Self> {
        let scale = a.hypot(b);
        if !scale.is_finite()
            || !(1e-4..=1e4).contains(&scale)
            || !tx.is_finite()
            || !ty.is_finite()
        {
            return None;
        }
        Some(Self {
            a,
            b,
            tx,
            ty,
            scale,
            rot_rad: b.atan2(a),
        })
    }

    #[inline]
    fn apply_pt(&self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x - self.b * y + self.tx,
            self.b * x + self.a * y + self.ty,
        )
    }

    #[inline]
    fn apply_bbox(&self, bb: (f64, f64, f64, f64)) -> (f64, f64, f64, f64) {
        let corners = [
            self.apply_pt(bb.0, bb.1),
            self.apply_pt(bb.2, bb.1),
            self.apply_pt(bb.2, bb.3),
            self.apply_pt(bb.0, bb.3),
        ];
        let mut x0 = f64::INFINITY;
        let mut y0 = f64::INFINITY;
        let mut x1 = f64::NEG_INFINITY;
        let mut y1 = f64::NEG_INFINITY;
        for (cx, cy) in corners {
            x0 = x0.min(cx);
            y0 = y0.min(cy);
            x1 = x1.max(cx);
            y1 = y1.max(cy);
        }
        (x0, y0, x1, y1)
    }

    fn is_near_identity(&self) -> bool {
        (self.scale - 1.0).abs() < 1e-4
            && self.rot_rad.to_degrees().abs() < 0.01
            && self.tx.hypot(self.ty) < 0.01
    }

    fn fit_two_pairs(
        p1: (f64, f64),
        q1: (f64, f64),
        p2: (f64, f64),
        q2: (f64, f64),
    ) -> Option<Self> {
        let dpx = p2.0 - p1.0;
        let dpy = p2.1 - p1.1;
        let den = dpx * dpx + dpy * dpy;
        if den <= 1e-12 {
            return None;
        }
        let dqx = q2.0 - q1.0;
        let dqy = q2.1 - q1.1;
        if dqx * dqx + dqy * dqy <= 1e-12 {
            return None;
        }
        let a = (dpx * dqx + dpy * dqy) / den;
        let b = (dpx * dqy - dpy * dqx) / den;
        let tx = q1.0 - (a * p1.0 - b * p1.1);
        let ty = q1.1 - (b * p1.0 + a * p1.1);
        Self::from_ab_t(a, b, tx, ty)
    }

    /// Closed-form 4-parameter linear least squares (exact Umeyama/Helmert 2D similarity).
    fn fit_least_squares(pairs: &[((f64, f64), (f64, f64))]) -> Option<(Self, f64)> {
        if pairs.len() < 2 {
            return None;
        }
        let n = pairs.len() as f64;
        let (mut pmx, mut pmy, mut qmx, mut qmy) = (0.0, 0.0, 0.0, 0.0);
        for &(p, q) in pairs {
            pmx += p.0;
            pmy += p.1;
            qmx += q.0;
            qmy += q.1;
        }
        pmx /= n;
        pmy /= n;
        qmx /= n;
        qmy /= n;

        let mut den = 0.0;
        let mut num_a = 0.0;
        let mut num_b = 0.0;
        for &(p, q) in pairs {
            let dpx = p.0 - pmx;
            let dpy = p.1 - pmy;
            let dqx = q.0 - qmx;
            let dqy = q.1 - qmy;
            den += dpx * dpx + dpy * dpy;
            num_a += dpx * dqx + dpy * dqy;
            num_b += dpx * dqy - dpy * dqx;
        }
        if den <= 1e-12 {
            return None;
        }
        let a = num_a / den;
        let b = num_b / den;
        let tx = qmx - (a * pmx - b * pmy);
        let ty = qmy - (b * pmx + a * pmy);
        let sim = Self::from_ab_t(a, b, tx, ty)?;
        let mut sq_err = 0.0;
        for &(p, q) in pairs {
            let tp = sim.apply_pt(p.0, p.1);
            let dx = tp.0 - q.0;
            let dy = tp.1 - q.1;
            sq_err += dx * dx + dy * dy;
        }
        let rms = (sq_err / n).sqrt();
        Some((sim, rms))
    }
}

fn collect_unique_landmarks(ents: &[DiffEnt]) -> HashMap<String, (f64, f64)> {
    // Primary: unique text strings (len >= 2) and unique block names
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut coords: HashMap<String, (f64, f64)> = HashMap::new();
    for e in ents {
        let key_opt = if !e.text_val.is_empty()
            && matches!(e.etype, "TEXT" | "MTEXT" | "MULTILEADER" | "INSERT")
            && e.text_val.chars().count() >= 2
        {
            Some(format!("{}:{}", e.etype, e.text_val))
        } else {
            None
        };
        if let Some(k) = key_opt {
            *counts.entry(k.clone()).or_insert(0) += 1;
            coords.insert(k, e.anchor_xy);
        }
    }
    let mut unique: HashMap<String, (f64, f64)> = HashMap::new();
    for (k, c) in counts {
        if c == 1 {
            if let Some(pt) = coords.remove(&k) {
                unique.insert(k, pt);
            }
        }
    }
    if unique.len() >= 2 {
        return unique;
    }

    // Secondary: unique (etype, layer) singleton entities (e.g. title frame / unique circle)
    let mut layer_counts: HashMap<String, usize> = HashMap::new();
    let mut layer_coords: HashMap<String, (f64, f64)> = HashMap::new();
    for e in ents {
        let k = format!("EL:{}|{}", e.etype, e.layer);
        *layer_counts.entry(k.clone()).or_insert(0) += 1;
        layer_coords.insert(k, e.anchor_xy);
    }
    for (k, c) in layer_counts {
        if c == 1 {
            if let Some(pt) = layer_coords.remove(&k) {
                unique.entry(k).or_insert(pt);
            }
        }
    }
    unique
}

fn entities_overall_bbox(ents: &[DiffEnt]) -> Option<(f64, f64, f64, f64)> {
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    for e in ents {
        x0 = x0.min(e.bbox.0);
        y0 = y0.min(e.bbox.1);
        x1 = x1.max(e.bbox.2);
        y1 = y1.max(e.bbox.3);
    }
    if x0.is_finite() && y0.is_finite() && x1 > x0 && y1 > y0 {
        Some((x0, y0, x1, y1))
    } else {
        None
    }
}

fn estimate_diff_alignment_ransac(
    ents_a: &[DiffEnt],
    ents_b: &[DiffEnt],
    tol: f64,
) -> (Option<Similarity2D>, DiffAlignmentInfo) {
    let lm_a = collect_unique_landmarks(ents_a);
    let lm_b = collect_unique_landmarks(ents_b);
    let mut pairs: Vec<((f64, f64), (f64, f64))> = Vec::new();
    let mut keys: Vec<&String> = lm_a.keys().filter(|k| lm_b.contains_key(*k)).collect();
    keys.sort_unstable();
    for k in keys {
        if let (Some(&pa), Some(&pb)) = (lm_a.get(k), lm_b.get(k)) {
            pairs.push((pa, pb));
        }
    }

    let span_b = entities_overall_bbox(ents_b)
        .map(|(x0, y0, x1, y1)| (x1 - x0).max(y1 - y0))
        .unwrap_or(100.0);
    let inlier_tol = (span_b * 0.002).clamp(0.5, 50.0).max(tol * 2.0);
    let inlier_tol_sq = inlier_tol * inlier_tol;

    let total_landmarks = pairs.len();
    if total_landmarks >= 2 {
        // Deterministic subset if huge landmark set
        let sample_idxs: Vec<usize> = if total_landmarks <= 48 {
            (0..total_landmarks).collect()
        } else {
            let step = (total_landmarks as f64) / 48.0;
            (0..48)
                .map(|i| ((i as f64 * step).floor() as usize).min(total_landmarks - 1))
                .collect()
        };

        let mut best_inliers: Vec<usize> = Vec::new();
        let mut best_err_sum = f64::INFINITY;

        for ii in 0..sample_idxs.len() {
            let i = sample_idxs[ii];
            for jj in (ii + 1)..sample_idxs.len() {
                let j = sample_idxs[jj];
                let Some(cand) =
                    Similarity2D::fit_two_pairs(pairs[i].0, pairs[i].1, pairs[j].0, pairs[j].1)
                else {
                    continue;
                };
                let mut inliers = Vec::new();
                let mut err_sum = 0.0;
                for (k, &(pa, pb)) in pairs.iter().enumerate() {
                    let tp = cand.apply_pt(pa.0, pa.1);
                    let dx = tp.0 - pb.0;
                    let dy = tp.1 - pb.1;
                    let d2 = dx * dx + dy * dy;
                    if d2 <= inlier_tol_sq {
                        inliers.push(k);
                        err_sum += d2.sqrt();
                    }
                }
                if inliers.len() > best_inliers.len()
                    || (inliers.len() == best_inliers.len() && err_sum < best_err_sum)
                {
                    best_inliers = inliers;
                    best_err_sum = err_sum;
                }
            }
        }

        let min_inliers = ((total_landmarks as f64) * 0.3).ceil().max(2.0) as usize;
        if best_inliers.len() >= min_inliers {
            let inlier_pairs: Vec<((f64, f64), (f64, f64))> =
                best_inliers.iter().map(|&idx| pairs[idx]).collect();
            if let Some((refined, rms)) = Similarity2D::fit_least_squares(&inlier_pairs) {
                let r4 = |v: f64| (v * 10000.0).round() / 10000.0;
                let r2 = |v: f64| (v * 100.0).round() / 100.0;
                let rot_deg = refined.rot_rad.to_degrees().rem_euclid(360.0);
                let rot_norm = if rot_deg > 180.0 {
                    rot_deg - 360.0
                } else {
                    rot_deg
                };
                if refined.is_near_identity() {
                    return (
                        None,
                        DiffAlignmentInfo {
                            requested: true,
                            applied: false,
                            method: "already_aligned".to_string(),
                            scale: 1.0,
                            rotation_deg: 0.0,
                            translation: [0.0, 0.0],
                            inliers: best_inliers.len(),
                            total_landmarks,
                            rms_error: r4(rms),
                        },
                    );
                }
                return (
                    Some(refined),
                    DiffAlignmentInfo {
                        requested: true,
                        applied: true,
                        method: "landmarks_ransac".to_string(),
                        scale: r4(refined.scale),
                        rotation_deg: r2(rot_norm),
                        translation: [r2(refined.tx), r2(refined.ty)],
                        inliers: best_inliers.len(),
                        total_landmarks,
                        rms_error: r4(rms),
                    },
                );
            }
        }
    }

    // BBox centroid + isotropic scale fallback (translation & pure scale when no text landmarks exist)
    if let (Some(ba), Some(bb)) = (entities_overall_bbox(ents_a), entities_overall_bbox(ents_b)) {
        let wa = ba.2 - ba.0;
        let ha = ba.3 - ba.1;
        let wb = bb.2 - bb.0;
        let hb = bb.3 - bb.1;
        let ratio_x = wb / wa.max(1e-9);
        let ratio_y = hb / ha.max(1e-9);
        if (ratio_x / ratio_y - 1.0).abs() < 0.05 {
            let s = 0.5 * (ratio_x + ratio_y);
            let ca = (0.5 * (ba.0 + ba.2), 0.5 * (ba.1 + ba.3));
            let cb = (0.5 * (bb.0 + bb.2), 0.5 * (bb.1 + bb.3));
            if let Some(sim) = Similarity2D::from_ab_t(s, 0.0, cb.0 - s * ca.0, cb.1 - s * ca.1) {
                let r4 = |v: f64| (v * 10000.0).round() / 10000.0;
                let r2 = |v: f64| (v * 100.0).round() / 100.0;
                if sim.is_near_identity() {
                    return (
                        None,
                        DiffAlignmentInfo {
                            requested: true,
                            applied: false,
                            method: "already_aligned".to_string(),
                            scale: 1.0,
                            rotation_deg: 0.0,
                            translation: [0.0, 0.0],
                            inliers: 0,
                            total_landmarks,
                            rms_error: 0.0,
                        },
                    );
                }
                return (
                    Some(sim),
                    DiffAlignmentInfo {
                        requested: true,
                        applied: true,
                        method: "bbox_fallback".to_string(),
                        scale: r4(sim.scale),
                        rotation_deg: 0.0,
                        translation: [r2(sim.tx), r2(sim.ty)],
                        inliers: 0,
                        total_landmarks,
                        rms_error: 0.0,
                    },
                );
            }
        }
    }

    (
        None,
        DiffAlignmentInfo {
            requested: true,
            applied: false,
            method: "insufficient_landmarks".to_string(),
            scale: 1.0,
            rotation_deg: 0.0,
            translation: [0.0, 0.0],
            inliers: 0,
            total_landmarks,
            rms_error: 0.0,
        },
    )
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

#[inline]
fn fnv_bytes(h: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *h ^= b as u64;
        *h = h.wrapping_mul(FNV_PRIME);
    }
}

#[inline]
fn fnv_i64(h: &mut u64, v: i64) {
    fnv_bytes(h, &v.to_le_bytes());
}

#[inline]
fn fnv_str(h: &mut u64, s: &str) {
    fnv_bytes(h, s.as_bytes());
    fnv_bytes(h, &[0xff]);
}

fn normalize_arc_angles_wcs(normal_z: f64, start_angle: f64, end_angle: f64) -> (i64, i64) {
    let (s, e) = if normal_z < -0.999 {
        (
            (PI - end_angle).rem_euclid(TAU),
            (PI - start_angle).rem_euclid(TAU),
        )
    } else {
        (start_angle.rem_euclid(TAU), end_angle.rem_euclid(TAU))
    };
    (
        (s.to_degrees().rem_euclid(360.0) * 10.0).round() as i64,
        (e.to_degrees().rem_euclid(360.0) * 10.0).round() as i64,
    )
}

fn format_diff_dim_text(d: &acadrust::entities::Dimension) -> String {
    let ov = strip_mtext_formatting(&d.base().text).trim().to_string();
    let meas_str = format!("{:.2}", d.measurement());
    if ov.is_empty() {
        meas_str
    } else if ov.contains("<>") {
        ov.replace("<>", &meas_str)
    } else {
        ov
    }
}

fn table_content_summary_and_hash(tb: &acadrust::entities::Table) -> (String, u64) {
    let mut h = FNV_OFFSET;
    let mut parts: Vec<String> = Vec::new();
    for row in &tb.rows {
        for cell in &row.cells {
            let txt = strip_mtext_formatting(cell.text_value());
            let trimmed = txt.trim();
            fnv_str(&mut h, trimmed);
            if !trimmed.is_empty() && parts.len() < 16 {
                parts.push(trimmed.to_string());
            }
        }
        fnv_str(&mut h, "\n");
    }
    (parts.join("|"), h)
}

fn hash_entity_local_content(
    doc: &CadDocument,
    e: &EntityType,
    layer_states: &HashMap<String, crate::LayerState>,
    cache: &mut HashMap<String, u64>,
    stack: &mut Vec<String>,
) -> u64 {
    let q = |v: f64| (v * 10.0).round() as i64;
    let mut h = FNV_OFFSET;
    fnv_str(&mut h, dxftype_name(e));
    fnv_str(&mut h, &e.common().layer);
    match e {
        EntityType::Line(ln) => {
            let a = (q(ln.start.x), q(ln.start.y));
            let b = (q(ln.end.x), q(ln.end.y));
            let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
            fnv_i64(&mut h, lo.0);
            fnv_i64(&mut h, lo.1);
            fnv_i64(&mut h, hi.0);
            fnv_i64(&mut h, hi.1);
        }
        EntityType::Circle(c) => {
            let (ox, oy) = ocs_xy(c.normal.z, c.center.x, c.center.y);
            fnv_i64(&mut h, q(ox));
            fnv_i64(&mut h, q(oy));
            fnv_i64(&mut h, q(c.radius.abs()));
        }
        EntityType::Arc(a) => {
            let (ox, oy) = ocs_xy(a.normal.z, a.center.x, a.center.y);
            let (sa, ea) = normalize_arc_angles_wcs(a.normal.z, a.start_angle, a.end_angle);
            fnv_i64(&mut h, q(ox));
            fnv_i64(&mut h, q(oy));
            fnv_i64(&mut h, q(a.radius.abs()));
            fnv_i64(&mut h, sa);
            fnv_i64(&mut h, ea);
        }
        EntityType::LwPolyline(lp) => {
            fnv_i64(&mut h, lp.is_closed as i64);
            fnv_i64(&mut h, lp.vertices.len() as i64);
            let mir_sign = if lp.normal.z < -0.999 { -1.0 } else { 1.0 };
            for v in &lp.vertices {
                let (ox, oy) = ocs_xy(lp.normal.z, v.location.x, v.location.y);
                fnv_i64(&mut h, q(ox));
                fnv_i64(&mut h, q(oy));
                fnv_i64(&mut h, (v.bulge * mir_sign * 100.0).round() as i64);
            }
        }
        EntityType::Polyline2D(p2) => {
            fnv_i64(&mut h, p2.flags.is_closed() as i64);
            fnv_i64(&mut h, p2.vertices.len() as i64);
            let mir_sign = if p2.normal.z < -0.999 { -1.0 } else { 1.0 };
            for v in &p2.vertices {
                let (ox, oy) = ocs_xy(p2.normal.z, v.location.x, v.location.y);
                fnv_i64(&mut h, q(ox));
                fnv_i64(&mut h, q(oy));
                fnv_i64(&mut h, (v.bulge * mir_sign * 100.0).round() as i64);
            }
        }
        EntityType::Text(t) => {
            let (ox, oy) = ocs_xy(t.normal.z, t.insertion_point.x, t.insertion_point.y);
            fnv_i64(&mut h, q(ox));
            fnv_i64(&mut h, q(oy));
            fnv_str(&mut h, decode_cad_text_rs(&t.value).trim());
        }
        EntityType::MText(m) => {
            fnv_i64(&mut h, q(m.insertion_point.x));
            fnv_i64(&mut h, q(m.insertion_point.y));
            fnv_str(&mut h, &strip_mtext_formatting(&m.value));
        }
        EntityType::Dimension(d) => {
            fnv_i64(&mut h, q(d.measurement()));
            fnv_str(&mut h, &format_diff_dim_text(d));
        }
        EntityType::Table(tb) => {
            fnv_i64(&mut h, q(tb.insertion_point.x));
            fnv_i64(&mut h, q(tb.insertion_point.y));
            let (_s, th) = table_content_summary_and_hash(tb);
            fnv_bytes(&mut h, &th.to_le_bytes());
        }
        EntityType::Insert(ins) => {
            let sub_h = compute_block_hash_rec(doc, &ins.block_name, layer_states, cache, stack);
            let mir = if ins.normal.z < -0.999 { -1.0 } else { 1.0 };
            fnv_str(&mut h, &decode_cad_text_rs(&ins.block_name));
            fnv_bytes(&mut h, &sub_h.to_le_bytes());
            fnv_i64(&mut h, q(mir * ins.insert_point.x));
            fnv_i64(&mut h, q(ins.insert_point.y));
            fnv_i64(&mut h, (mir * ins.x_scale() * 100.0).round() as i64);
            fnv_i64(&mut h, (ins.y_scale() * 100.0).round() as i64);
            fnv_i64(
                &mut h,
                ((mir * ins.rotation).to_degrees().rem_euclid(360.0) * 10.0).round() as i64,
            );
        }
        _ => {
            if let Some((x0, y0, x1, y1)) =
                entity_bbox_rotated(doc, e, &HashMap::new(), 1.0, 0.0, false)
            {
                fnv_i64(&mut h, q(x0));
                fnv_i64(&mut h, q(y0));
                fnv_i64(&mut h, q(x1));
                fnv_i64(&mut h, q(y1));
            }
        }
    }
    h
}

fn compute_block_hash_rec(
    doc: &CadDocument,
    block_name: &str,
    layer_states: &HashMap<String, crate::LayerState>,
    cache: &mut HashMap<String, u64>,
    stack: &mut Vec<String>,
) -> u64 {
    if let Some(&cached) = cache.get(block_name) {
        return cached;
    }
    if stack.iter().any(|s| s == block_name) {
        return FNV_OFFSET;
    }
    let Some(br) = doc.block_records.get(block_name) else {
        return 0;
    };
    stack.push(block_name.to_string());
    let mut item_hashes: Vec<u64> = Vec::with_capacity(br.entity_handles.len());
    for &bh in &br.entity_handles {
        if let Some(be) = doc.get_entity(bh) {
            if entity_is_visible(be, layer_states) {
                item_hashes.push(hash_entity_local_content(doc, be, layer_states, cache, stack));
            }
        }
    }
    stack.pop();
    item_hashes.sort_unstable();
    let mut h = FNV_OFFSET;
    fnv_i64(&mut h, (br.base_point.x * 10.0).round() as i64);
    fnv_i64(&mut h, (br.base_point.y * 10.0).round() as i64);
    fnv_i64(&mut h, item_hashes.len() as i64);
    for ih in item_hashes {
        fnv_bytes(&mut h, &ih.to_le_bytes());
    }
    cache.insert(block_name.to_string(), h);
    h
}

fn compute_block_content_hashes(
    doc: &CadDocument,
    layer_states: &HashMap<String, crate::LayerState>,
) -> HashMap<String, u64> {
    let mut cache = HashMap::new();
    let mut stack = Vec::new();
    for br in doc.block_records.iter() {
        if br.name.starts_with("*Model_Space") || br.name.starts_with("*Paper_Space") {
            continue;
        }
        compute_block_hash_rec(doc, &br.name, layer_states, &mut cache, &mut stack);
    }
    cache
}

fn extract_diff_entities_aligned(
    doc: &CadDocument,
    layout_arg: &str,
    auto_rotate: bool,
    align: Option<Similarity2D>,
    q_step: f64,
) -> Result<(String, Vec<DiffEnt>, crate::DrawingScaleContext), String> {
    let layer_states = build_layer_states(doc);
    let blk_bboxes = compute_block_bboxes(doc, &layer_states);
    let blk_hashes = compute_block_content_hashes(doc, &layer_states);
    let (raw_layout, _br_h, ents, _) = resolve_active_layout(doc, layout_arg, &layer_states)?;
    let scale_ctx = crate::DrawingScaleContext::from_doc_and_ents(doc, &ents, &layer_states, &blk_bboxes);
    let ucs_deg = if auto_rotate {
        detect_ucs_deg(doc, &raw_layout, &ents, &layer_states)
    } else {
        0.0
    };
    let do_rot = ucs_deg.abs() > 1.0;
    let rad = -ucs_deg.to_radians();
    let (cos_a, sin_a) = (rad.cos(), rad.sin());
    let mut out = Vec::with_capacity(ents.len());
    let align_scale = align.map(|s| s.scale).unwrap_or(1.0);
    let align_rot = align.map(|s| s.rot_rad).unwrap_or(0.0);

    let q = |v: f64| (v * q_step).round() as i64;
    for &e in &ents {
        if !entity_is_visible(e, &layer_states) {
            continue;
        }
        let Some(raw_bb) = entity_bbox_rotated(doc, e, &blk_bboxes, cos_a, sin_a, do_rot) else {
            continue;
        };
        let bb = match align {
            Some(sim) => sim.apply_bbox(raw_bb),
            None => raw_bb,
        };
        let dt = dxftype_name(e);
        let ly = e.common().layer.clone();
        let h_hex = format!("{:X}", e.common().handle.value());
        let mut table_hash_opt: Option<u64> = None;
        let txt = match e {
            EntityType::Text(t) => decode_cad_text_rs(&t.value).trim().to_string(),
            EntityType::MText(m) => strip_mtext_formatting(&m.value),
            EntityType::Dimension(d) => format_diff_dim_text(d),
            EntityType::Insert(ins) => decode_cad_text_rs(&ins.block_name),
            EntityType::MultiLeader(ml) => strip_mtext_formatting(&ml.context.text_string),
            EntityType::Table(tb) => {
                let (summary, th) = table_content_summary_and_hash(tb);
                table_hash_opt = Some(th);
                summary
            }
            _ => String::new(),
        };
        let apply_r = |x: f64, y: f64| -> (f64, f64) {
            let (rx, ry) = if do_rot {
                rot_xy(x, y, cos_a, sin_a)
            } else {
                (x, y)
            };
            match align {
                Some(sim) => sim.apply_pt(rx, ry),
                None => (rx, ry),
            }
        };
        let anchor_xy = match e {
            EntityType::Text(t) => {
                let (ox, oy) = ocs_xy(t.normal.z, t.insertion_point.x, t.insertion_point.y);
                apply_r(ox, oy)
            }
            EntityType::MText(m) => apply_r(m.insertion_point.x, m.insertion_point.y),
            EntityType::Circle(c) => {
                let (ox, oy) = ocs_xy(c.normal.z, c.center.x, c.center.y);
                apply_r(ox, oy)
            }
            EntityType::Arc(a) => {
                let (ox, oy) = ocs_xy(a.normal.z, a.center.x, a.center.y);
                apply_r(ox, oy)
            }
            EntityType::Insert(ins) => {
                let mir = if ins.normal.z < -0.999 { -1.0 } else { 1.0 };
                apply_r(mir * ins.insert_point.x, ins.insert_point.y)
            }
            _ => (0.5 * (bb.0 + bb.2), 0.5 * (bb.1 + bb.3)),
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
                format!("C:{},{},{}", q(rx), q(ry), q(c.radius.abs() * align_scale))
            }
            EntityType::Arc(a) => {
                let (ox, oy) = ocs_xy(a.normal.z, a.center.x, a.center.y);
                let (rx, ry) = apply_r(ox, oy);
                let (sa, ea) = if align.is_some() {
                    let (s_wcs, e_wcs) = if a.normal.z < -0.999 {
                        (
                            (PI - a.end_angle + align_rot).rem_euclid(TAU),
                            (PI - a.start_angle + align_rot).rem_euclid(TAU),
                        )
                    } else {
                        (
                            (a.start_angle + align_rot).rem_euclid(TAU),
                            (a.end_angle + align_rot).rem_euclid(TAU),
                        )
                    };
                    (
                        (s_wcs.to_degrees().rem_euclid(360.0) * 10.0).round() as i64,
                        (e_wcs.to_degrees().rem_euclid(360.0) * 10.0).round() as i64,
                    )
                } else {
                    normalize_arc_angles_wcs(a.normal.z, a.start_angle, a.end_angle)
                };
                format!(
                    "A:{},{},{},{},{}",
                    q(rx),
                    q(ry),
                    q(a.radius.abs() * align_scale),
                    sa,
                    ea
                )
            }
            EntityType::LwPolyline(lp) => {
                let mut h = FNV_OFFSET;
                let mir_sign = if lp.normal.z < -0.999 { -1.0 } else { 1.0 };
                for v in &lp.vertices {
                    let (ox, oy) = ocs_xy(lp.normal.z, v.location.x, v.location.y);
                    let (rx, ry) = apply_r(ox, oy);
                    fnv_i64(&mut h, q(rx));
                    fnv_i64(&mut h, q(ry));
                    fnv_i64(&mut h, (v.bulge * mir_sign * 100.0).round() as i64);
                }
                format!("P:{}:{}:{:016x}", lp.is_closed as u8, lp.vertices.len(), h)
            }
            EntityType::Polyline2D(p2) => {
                let mut h = FNV_OFFSET;
                let mir_sign = if p2.normal.z < -0.999 { -1.0 } else { 1.0 };
                for v in &p2.vertices {
                    let (ox, oy) = ocs_xy(p2.normal.z, v.location.x, v.location.y);
                    let (rx, ry) = apply_r(ox, oy);
                    fnv_i64(&mut h, q(rx));
                    fnv_i64(&mut h, q(ry));
                    fnv_i64(&mut h, (v.bulge * mir_sign * 100.0).round() as i64);
                }
                format!(
                    "P2:{}:{}:{:016x}",
                    p2.flags.is_closed() as u8,
                    p2.vertices.len(),
                    h
                )
            }
            EntityType::Text(_) => format!("TX:{},{}", q(anchor_xy.0), q(anchor_xy.1)),
            EntityType::MText(_) => format!("MT:{},{}", q(anchor_xy.0), q(anchor_xy.1)),
            EntityType::Dimension(d) => {
                format!(
                    "D:{},{},{},{}:{}",
                    q(bb.0),
                    q(bb.1),
                    q(bb.2),
                    q(bb.3),
                    q(d.measurement() * align_scale)
                )
            }
            EntityType::Table(_) => {
                let th = table_hash_opt.unwrap_or(0);
                format!("T:{},{},{},{}:{:016x}", q(bb.0), q(bb.1), q(bb.2), q(bb.3), th)
            }
            EntityType::Insert(ins) => {
                let mir = if ins.normal.z < -0.999 { -1.0 } else { 1.0 };
                let (ox, oy) = (mir * ins.insert_point.x, ins.insert_point.y);
                let (rx, ry) = apply_r(ox, oy);
                let blk_h = blk_hashes.get(&ins.block_name).copied().unwrap_or(0);
                format!(
                    "I:{}:{},{},{},{},{}:{:016x}",
                    decode_cad_text_rs(&ins.block_name),
                    q(rx),
                    q(ry),
                    (mir * ins.x_scale() * align_scale * 100.0).round() as i64,
                    (ins.y_scale() * align_scale * 100.0).round() as i64,
                    ((mir * ins.rotation + align_rot)
                        .to_degrees()
                        .rem_euclid(360.0)
                        * 10.0)
                        .round() as i64,
                    blk_h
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
            anchor_xy,
            exact_sig: sig,
            text_val: txt,
        });
    }
    Ok((decode_cad_text_rs(&raw_layout), out, scale_ctx))
}

fn diff_text_compat_score(a: &str, b: &str) -> f64 {
    if a == b {
        return 1.0;
    }
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    let aset: std::collections::HashSet<char> = ac.iter().copied().collect();
    let bset: std::collections::HashSet<char> = bc.iter().copied().collect();
    let inter = aset.intersection(&bset).count() as f64;
    let union = aset.union(&bset).count().max(1) as f64;
    let jaccard = inter / union;
    let same_prefix = ac.len().min(bc.len()) >= 2 && ac[..2] == bc[..2];
    if same_prefix {
        jaccard.max(0.35)
    } else {
        jaccard
    }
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
    diff_impl_opts(
        path_a,
        path_b,
        layout_arg,
        auto_rotate,
        Some(tol),
        redline_pdf,
        redline_jpg,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn diff_impl_with_opts(
    path_a: &str,
    path_b: &str,
    layout_arg: &str,
    auto_rotate: bool,
    tol: f64,
    redline_pdf: Option<&str>,
    redline_jpg: Option<&str>,
    auto_align: bool,
) -> Result<DiffOutcome, String> {
    diff_impl_opts(
        path_a,
        path_b,
        layout_arg,
        auto_rotate,
        Some(tol),
        redline_pdf,
        redline_jpg,
        auto_align,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn diff_impl_opts(
    path_a: &str,
    path_b: &str,
    layout_arg: &str,
    auto_rotate: bool,
    tol_opt: Option<f64>,
    redline_pdf: Option<&str>,
    redline_jpg: Option<&str>,
    auto_align: bool,
) -> Result<DiffOutcome, String> {
    let (doc_a, _) = crate::load_cad_doc(Path::new(path_a))?;
    let (doc_b, _) = crate::load_cad_doc(Path::new(path_b))?;
    // First probe doc_b scale to choose scale-adaptive quantization step (meters/inches vs mm)
    let (_la_probe, _eb_probe, scale_b) =
        extract_diff_entities_aligned(&doc_b, layout_arg, auto_rotate, None, 10.0)?;
    let q_step = if scale_b.sheet_diag < 250.0 { 1000.0 } else { 10.0 };
    let (layout_name, mut ents_a, _scale_a) =
        extract_diff_entities_aligned(&doc_a, layout_arg, auto_rotate, None, q_step)?;
    let (_layout_b, ents_b, scale_b) =
        extract_diff_entities_aligned(&doc_b, layout_arg, auto_rotate, None, q_step)?;
    let tol = tol_opt
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or_else(|| scale_b.default_diff_tol());

    let alignment = if auto_align {
        let (sim_opt, info) = estimate_diff_alignment_ransac(&ents_a, &ents_b, tol);
        if let Some(sim) = sim_opt {
            let (_la, aligned_a, _) =
                extract_diff_entities_aligned(&doc_a, layout_arg, auto_rotate, Some(sim), q_step)?;
            ents_a = aligned_a;
        }
        Some(info)
    } else {
        None
    };
    let align_match_eps = alignment
        .as_ref()
        .filter(|a| a.applied)
        .map(|a| (a.rms_error * 2.5).max(0.15).min(tol.max(0.5)));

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

    // Build R*-tree over remaining unmatched A entities for Tier 2 global min-cost pair matching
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
    let search_tol = tol.max(1e-4);
    let tight_text_dist = (scale_b.median_text_h * 2.5).max(1e-3);

    let bbox_center_dist = |a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)| -> f64 {
        let acx = 0.5 * (a.0 + a.2);
        let acy = 0.5 * (a.1 + a.3);
        let bcx = 0.5 * (b.0 + b.2);
        let bcy = 0.5 * (b.1 + b.3);
        (acx - bcx).hypot(acy - bcy)
    };
    let mut cand_pairs: Vec<(f64, bool, bool, usize, usize)> = Vec::new();
    for (bi, eb) in ents_b.iter().enumerate() {
        if matched_b[bi] {
            continue;
        }
        let env = AABB::from_corners(
            [eb.bbox.0 - search_tol, eb.bbox.1 - search_tol],
            [eb.bbox.2 + search_tol, eb.bbox.3 + search_tol],
        );
        for it in tree_a.locate_in_envelope_intersecting(env) {
            let ai = it.data;
            let ea = &ents_a[ai];
            if matched_a[ai] || ea.etype != eb.etype {
                continue;
            }
            let d = bbox_center_dist(ea.bbox, eb.bbox);
            let is_text_bearing = matches!(
                eb.etype,
                "TEXT" | "MTEXT" | "DIMENSION" | "MULTILEADER" | "INSERT"
            );
            if is_text_bearing && ea.text_val != eb.text_val {
                let compat = diff_text_compat_score(&ea.text_val, &eb.text_val);
                if d > tight_text_dist && compat < 0.25 {
                    continue;
                }
            }
            cand_pairs.push((d, ea.layer != eb.layer, ea.text_val != eb.text_val, bi, ai));
        }
    }
    cand_pairs.sort_by(|a, b| {
        a.0.total_cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.3.cmp(&b.3))
            .then_with(|| a.4.cmp(&b.4))
    });
    for (_d, _ld, _td, bi, ai) in cand_pairs {
        if matched_a[ai] || matched_b[bi] {
            continue;
        }
        matched_a[ai] = true;
        matched_b[bi] = true;
        let ea = &ents_a[ai];
        let eb = &ents_b[bi];
        if let Some(eps) = align_match_eps {
            let corner_diff = (ea.bbox.0 - eb.bbox.0)
                .abs()
                .max((ea.bbox.1 - eb.bbox.1).abs())
                .max((ea.bbox.2 - eb.bbox.2).abs())
                .max((ea.bbox.3 - eb.bbox.3).abs());
            if ea.layer == eb.layer && ea.text_val == eb.text_val && corner_diff <= eps {
                unchanged += 1;
                continue;
            }
        }
        modified += 1;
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
    }

    for (bi, eb) in ents_b.iter().enumerate() {
        if matched_b[bi] {
            continue;
        }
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
    let total_changes = added + removed + modified;
    let changes_truncated = total_changes > changes.len();
    let revclouds_truncated = revclouds.len() > 400;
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
        changes_truncated,
        revclouds_truncated,
        total_changes,
        alignment,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{
        Arc, Circle, Dimension, DimensionAligned, Ellipse, Insert, Leader, Line, LwPolyline,
        LwVertex, Polyline2D, Spline, Table, Text, Vertex2D,
    };
    use acadrust::tables::BlockRecord;
    use acadrust::{DxfWriter, Vector2, Vector3};
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TOPO_SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_dxf_path(tag: &str) -> PathBuf {
        let seq = TOPO_SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "cadpeek_topology_{}_{}_{}.dxf",
            std::process::id(),
            seq,
            tag
        ))
    }

    struct TempGuard(Vec<PathBuf>);
    impl Drop for TempGuard {
        fn drop(&mut self) {
            for p in &self.0 {
                let _ = fs::remove_file(p);
            }
        }
    }

    #[test]
    fn test_frames_meter_units_and_metadata() {
        let p = temp_dxf_path("meter_frames");
        let _guard = TempGuard(vec![p.clone()]);

        let mut doc = CadDocument::new();
        doc.header.insertion_units = 6; // meters
        let mut frame = LwPolyline::new();
        frame.close();
        for (x, y) in [(0.0, 0.0), (0.841, 0.0), (0.841, 0.594), (0.0, 0.594)] {
            frame.add_point(Vector2::new(x, y));
        }
        doc.add_entity(EntityType::LwPolyline(frame)).unwrap();
        let txt = Text::with_value("SITE PLAN".to_string(), Vector3::new(0.6, 0.08, 0.0))
            .with_height(0.02);
        doc.add_entity(EntityType::Text(txt)).unwrap();
        DxfWriter::new(&doc).write_to_file(&p).unwrap();

        let res = frames_impl(p.to_str().unwrap(), "auto", false, None, None, "color", 800, 100)
            .unwrap();
        assert_eq!(res.frame_count, 1);
        assert_eq!(res.total_frames_detected, 1);
        assert!(!res.frames_truncated);
        assert_eq!(res.frames[0].title, "SITE PLAN");
    }

    #[test]
    fn test_audit_insunits_bulge_standard_dim_and_spatial_area_checks() {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 6; // meters

        // Closed LwPolyline 10x10m square at [0..10] x [0..10] -> 100 m2
        let mut sq = LwPolyline::new();
        sq.close();
        for (x, y) in [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)] {
            sq.add_point(Vector2::new(x, y));
        }
        doc.add_entity(EntityType::LwPolyline(sq)).unwrap();

        // Semicircle bulge LwPolyline (diameter 4 along x=[20..24], bulge=1.0 & 1.0 -> r=2 circle)
        let mut bulged = LwPolyline::new();
        bulged.close();
        bulged.vertices.push(LwVertex::with_bulge(Vector2::new(20.0, 0.0), 1.0));
        bulged.vertices.push(LwVertex::with_bulge(Vector2::new(24.0, 0.0), 1.0));
        doc.add_entity(EntityType::LwPolyline(bulged)).unwrap();

        // Polyline2D 2x3 rectangle at [30..32] x [0..3] -> 6 m2
        let mut p2 = Polyline2D::new();
        p2.flags.set_closed(true);
        for (x, y) in [(30.0, 0.0), (32.0, 0.0), (32.0, 3.0), (30.0, 3.0)] {
            p2.vertices.push(Vertex2D::new(Vector3::new(x, y, 0.0)));
        }
        doc.add_entity(EntityType::Polyline2D(p2)).unwrap();

        // Full Ellipse at (40, 2) with major=(2,0), ratio=0.5 -> area = pi*2*1 ~ 6.28
        let el = Ellipse::from_center_axes(Vector3::new(40.0, 2.0, 0.0), Vector3::new(2.0, 0.0, 0.0), 0.5);
        doc.add_entity(EntityType::Ellipse(el)).unwrap();

        // Closed Spline
        let sp = Spline::from_control_points(
            2,
            vec![
                Vector3::new(50.0, 0.0, 0.0),
                Vector3::new(52.0, 0.0, 0.0),
                Vector3::new(52.0, 2.0, 0.0),
                Vector3::new(50.0, 2.0, 0.0),
            ],
        );
        doc.add_entity(EntityType::Spline(sp)).unwrap();

        // Area text inside square -> matches 100 m2
        doc.add_entity(EntityType::Text(
            Text::with_value("S=100.0 m2".to_string(), Vector3::new(5.0, 5.0, 0.0))
                .with_height(0.5),
        ))
        .unwrap();
        // Distant area text at (500, 500) -> must NOT blindly match the 100 m2 square!
        doc.add_entity(EntityType::Text(
            Text::with_value("S=100.0 m2".to_string(), Vector3::new(500.0, 500.0, 0.0))
                .with_height(0.5),
        ))
        .unwrap();

        // Standard annotations ("EQ.", "TYP.", "均分") & associative "L=<>mm" must NOT be flagged
        for txt in ["EQ.", "TYP.", "均分", "L=<>mm"] {
            let mut dim = DimensionAligned::new(
                Vector3::new(0.0, 0.0, 0.0),
                Vector3::new(10.0, 0.0, 0.0),
            );
            dim.base.text = txt.to_string();
            doc.add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(dim))))
                .unwrap();
        }

        let out = audit_doc(&doc, "auto", false).unwrap();
        assert_eq!(out.insunits, 6);
        assert_eq!(out.insunits_name, "meters");
        assert!(out.dim_anomalies.is_empty(), "got anomalies: {}", out.dim_anomalies.len());
        assert_eq!(out.top_loops[0].area_m2, Some(100.0));
        assert!(out.top_loops.iter().any(|l| l.source == "polyline2d"));
        assert!(out.top_loops.iter().any(|l| l.source == "ellipse"));
        assert_eq!(out.area_checks.len(), 2);
        assert_eq!(out.area_checks[0].status, "match");
        assert_eq!(out.area_checks[1].status, "no_loop");
    }

    #[test]
    fn test_audit_expanded_insert_rtree_leader_binding() {
        let mut doc = CadDocument::new();
        let mut blk = BlockRecord::new("BIG_BLK");
        let blk_h = doc.allocate_handle();
        blk.handle = blk_h;
        blk.block_entity_handle = doc.allocate_handle();
        blk.block_end_handle = doc.allocate_handle();
        blk.base_point = Vector3::new(10.0, 10.0, 0.0);
        doc.block_records.add(blk).unwrap();

        // Add >= 8 entities inside block so top-level INSERT expands
        // Local x=[10..20], y=[10..17]; with base_point=(10,10) and insert=(100,200), world is [100..110] x [200..207]
        for i in 0..8 {
            let mut ln = Line::from_coords(10.0, 10.0 + (i as f64), 0.0, 20.0, 10.0 + (i as f64), 0.0);
            ln.common.owner_handle = blk_h;
            doc.add_entity(EntityType::Line(ln)).unwrap();
        }
        let ins = Insert::new("BIG_BLK", Vector3::new(100.0, 200.0, 0.0));
        doc.add_entity(EntityType::Insert(ins)).unwrap();

        let mut ld = Leader::new();
        ld.vertices = vec![Vector3::new(105.0, 203.0, 0.0), Vector3::new(115.0, 215.0, 0.0)];
        doc.add_entity(EntityType::Leader(ld)).unwrap();

        let out = audit_doc(&doc, "auto", false).unwrap();
        assert_eq!(out.leader_bindings.len(), 1);
        let dist = out.leader_bindings[0].target_distance.unwrap();
        assert!(dist < 1.0, "leader bound to world-transformed block child must have dist < 1.0, got {dist}");
    }

    #[test]
    fn test_audit_gap_tol_open_cycle_stitching() {
        let mut doc = CadDocument::new();
        // 0.2-gap rectangle -> 20 x 10 = 200 loop when gap_tol >= 0.2, open when gap_tol = 0.1
        for (x0, y0, x1, y1) in [
            (60.0, 0.0, 80.0, 0.0),
            (80.0, 0.2, 80.0, 10.0),
            (80.0, 10.0, 60.0, 10.0),
            (60.0, 10.0, 60.0, 0.0),
            // 5.0-gap U-shape -> must stay open even with gap_tol = 0.5
            (100.0, 0.0, 120.0, 0.0),
            (120.0, 0.0, 120.0, 10.0),
            (120.0, 10.0, 105.0, 10.0),
        ] {
            doc.add_entity(EntityType::Line(Line::from_coords(x0, y0, 0.0, x1, y1, 0.0)))
                .unwrap();
        }
        let out_half = audit_doc_ex(&doc, "auto", false, 0.5).unwrap();
        assert_eq!(out_half.stitched_open_cycles, 1);
        assert!((out_half.top_loops[0].area_cad - 200.0).abs() < 5.0);

        let out_tight = audit_doc_ex(&doc, "auto", false, 0.1).unwrap();
        assert_eq!(out_tight.stitched_open_cycles, 0);
    }

    #[test]
    fn test_diff_detects_70th_vertex_block_edit_table_edit_and_mirrored_arc() {
        let pa = temp_dxf_path("diff_a");
        let pb = temp_dxf_path("diff_b");
        let _guard = TempGuard(vec![pa.clone(), pb.clone()]);

        let build_doc = |v70_y: f64, blk_line_x2: f64, cell_txt: &str, mirror_arc: bool| {
            let mut doc = CadDocument::new();
            // 1. 75-vertex LwPolyline (edit at vertex 70 > 64)
            let mut lp = LwPolyline::new();
            for i in 0..75 {
                let y = if i == 70 { v70_y } else { 0.0 };
                lp.add_point(Vector2::new(i as f64, y));
            }
            doc.add_entity(EntityType::LwPolyline(lp)).unwrap();

            // 2. INSERT referencing BLK_EDIT
            let mut blk = BlockRecord::new("BLK_EDIT");
            let blk_h = doc.allocate_handle();
            blk.handle = blk_h;
            blk.block_entity_handle = doc.allocate_handle();
            blk.block_end_handle = doc.allocate_handle();
            doc.block_records.add(blk).unwrap();
            let mut bln = Line::from_coords(0.0, 0.0, 0.0, blk_line_x2, 0.0, 0.0);
            bln.common.owner_handle = blk_h;
            doc.add_entity(EntityType::Line(bln)).unwrap();
            doc.add_entity(EntityType::Insert(Insert::new(
                "BLK_EDIT",
                Vector3::new(1000.0, 1000.0, 0.0),
            )))
            .unwrap();

            // 3. Table cell edit
            let mut tbl = Table::new(Vector3::new(2000.0, 2000.0, 0.0), 1, 1);
            tbl.rows[0].cells[0].set_text(cell_txt);
            doc.add_entity(EntityType::Table(Box::new(tbl))).unwrap();

            // 4. Equivalent Arc with +z vs mirrored -z normal
            let arc = if mirror_arc {
                let mut a = Arc::from_coords(0.0, 3000.0, 0.0, 10.0, std::f64::consts::FRAC_PI_2, PI);
                a.normal = Vector3::new(0.0, 0.0, -1.0);
                a
            } else {
                Arc::from_coords(0.0, 3000.0, 0.0, 10.0, 0.0, std::f64::consts::FRAC_PI_2)
            };
            doc.add_entity(EntityType::Arc(arc)).unwrap();
            doc
        };

        let doc_a = build_doc(0.0, 10.0, "OLD_CELL", false);
        let doc_b = build_doc(5.0, 25.0, "NEW_CELL", true);
        DxfWriter::new(&doc_a).write_to_file(&pa).unwrap();
        DxfWriter::new(&doc_b).write_to_file(&pb).unwrap();

        let res = diff_impl(
            pa.to_str().unwrap(),
            pb.to_str().unwrap(),
            "auto",
            false,
            5.0,
            None,
            None,
        )
        .unwrap();
        // Arc is unchanged (1), while LwPolyline (v70), Insert (block edit), and Table (cell edit) are modified (3)!
        assert_eq!(res.unchanged, 1, "mirrored equivalent arc must be unchanged; changes={:?}", res.changes.iter().map(|c| (&c.entity_type, &c.status, &c.detail)).collect::<Vec<_>>());
        assert_eq!(res.modified, 3);
        assert_eq!(res.total_changes, 3);
        assert!(!res.changes_truncated);
    }

    #[test]
    fn test_parse_claimed_area_m2_thousands_and_decimals() {
        assert_eq!(parse_claimed_area_m2("1,200 m²"), Some(1200.0));
        assert_eq!(parse_claimed_area_m2("1,200.50 m²"), Some(1200.5));
        assert_eq!(parse_claimed_area_m2("1.200,5 m²"), Some(1200.5));
        assert_eq!(parse_claimed_area_m2("12,5 m²"), Some(12.5));
        assert_eq!(parse_claimed_area_m2("面积=12,345,678 m2"), Some(12_345_678.0));
        assert_eq!(parse_claimed_area_m2("S: 0,500 ㎡"), Some(0.5));
    }

    #[test]
    fn test_diff_auto_align_translated_rotated_scaled_zero_false_positives() {
        let pa = temp_dxf_path("align_a");
        let pb = temp_dxf_path("align_b");
        let _guard = TempGuard(vec![pa.clone(), pb.clone()]);

        // Transform A (meters) -> B (mm): rotate +90 deg, scale 1000x, translate (+50000, -12000)
        let xform = |x: f64, y: f64| -> (f64, f64) { (-y * 1000.0 + 50_000.0, x * 1000.0 - 12_000.0) };

        let mut doc_a = CadDocument::new();
        let mut doc_b = CadDocument::new();

        // 4 structural walls + 2 interior partitions (in meters for A, transformed mm for B)
        let segs = [
            (0.0, 0.0, 10.0, 0.0),
            (10.0, 0.0, 10.0, 8.0),
            (10.0, 8.0, 0.0, 8.0),
            (0.0, 8.0, 0.0, 0.0),
            (5.0, 0.0, 5.0, 8.0),
            (0.0, 4.0, 5.0, 4.0),
        ];
        for (idx, &(x0, y0, x1, y1)) in segs.iter().enumerate() {
            doc_a
                .add_entity(EntityType::Line(Line::from_coords(x0, y0, 0.0, x1, y1, 0.0)))
                .unwrap();
            let (bx0, by0) = xform(x0, y0);
            // Modify ONLY segment #5 (interior partition moved by 0.25m = 250mm in B)
            let (bx1, by1) = if idx == 5 {
                xform(x1, y1 + 0.25)
            } else {
                xform(x1, y1)
            };
            doc_b
                .add_entity(EntityType::Line(Line::from_coords(bx0, by0, 0.0, bx1, by1, 0.0)))
                .unwrap();
        }

        // Circle + Arc
        doc_a
            .add_entity(EntityType::Circle(Circle::from_coords(2.5, 2.0, 0.0, 0.8)))
            .unwrap();
        let (cbx, cby) = xform(2.5, 2.0);
        doc_b
            .add_entity(EntityType::Circle(Circle::from_coords(cbx, cby, 0.0, 800.0)))
            .unwrap();

        doc_a
            .add_entity(EntityType::Arc(Arc::from_coords(
                7.5,
                2.0,
                0.0,
                1.0,
                0.0,
                std::f64::consts::FRAC_PI_2,
            )))
            .unwrap();
        let (abx, aby) = xform(7.5, 2.0);
        doc_b
            .add_entity(EntityType::Arc(Arc::from_coords(
                abx,
                aby,
                0.0,
                1000.0,
                std::f64::consts::FRAC_PI_2,
                std::f64::consts::PI,
            )))
            .unwrap();

        // 5 unique landmark texts (4 exact + 1 outlier edited/moved to verify RANSAC robustness)
        for (txt, x, y) in [
            ("AXIS-A1", 0.0, -1.0),
            ("AXIS-B1", 10.0, -1.0),
            ("AXIS-A2", 0.0, 9.0),
            ("AXIS-B2", 10.0, 9.0),
        ] {
            doc_a
                .add_entity(EntityType::Text(
                    Text::with_value(txt.to_string(), Vector3::new(x, y, 0.0)).with_height(0.3),
                ))
                .unwrap();
            let (tx, ty) = xform(x, y);
            doc_b
                .add_entity(EntityType::Text(
                    Text::with_value(txt.to_string(), Vector3::new(tx, ty, 0.0))
                        .with_height(300.0),
                ))
                .unwrap();
        }
        // 1 edited room label at the same landmark position
        doc_a
            .add_entity(EntityType::Text(
                Text::with_value("ROOM-101".to_string(), Vector3::new(2.5, 6.0, 0.0))
                    .with_height(0.3),
            ))
            .unwrap();
        let (rtx, rty) = xform(2.5, 6.0);
        doc_b
            .add_entity(EntityType::Text(
                Text::with_value("ROOM-102".to_string(), Vector3::new(rtx, rty, 0.0))
                    .with_height(300.0),
            ))
            .unwrap();

        DxfWriter::new(&doc_a).write_to_file(&pa).unwrap();
        DxfWriter::new(&doc_b).write_to_file(&pb).unwrap();

        // Without --auto-align: complete mismatch (0 unchanged)
        let raw = diff_impl_with_opts(
            pa.to_str().unwrap(),
            pb.to_str().unwrap(),
            "Model",
            false,
            500.0,
            None,
            None,
            false,
        )
        .unwrap();
        assert_eq!(raw.unchanged, 0);
        assert!(raw.alignment.is_none());

        // With --auto-align: recovers scale=1000, rot=90°, 0 false positives, detects ONLY the 2 real edits!
        let aligned = diff_impl_with_opts(
            pa.to_str().unwrap(),
            pb.to_str().unwrap(),
            "Model",
            false,
            500.0,
            None,
            None,
            true,
        )
        .unwrap();
        let info = aligned.alignment.as_ref().expect("alignment info present");
        assert!(info.applied, "info={:?}", info);
        assert_eq!(info.method, "landmarks_ransac");
        assert!((info.scale - 1000.0).abs() < 0.01, "scale={}", info.scale);
        assert!((info.rotation_deg - 90.0).abs() < 0.1, "rot={}", info.rotation_deg);
        assert!(info.rms_error < 1e-2, "rms={}", info.rms_error);
        assert_eq!(aligned.added, 0, "changes={:?}", aligned.changes.iter().map(|c| (&c.status, &c.entity_type, &c.detail)).collect::<Vec<_>>());
        assert_eq!(aligned.removed, 0, "changes={:?}", aligned.changes.iter().map(|c| (&c.status, &c.entity_type, &c.detail)).collect::<Vec<_>>());
        assert_eq!(aligned.modified, 2, "changes={:?}", aligned.changes.iter().map(|c| (&c.status, &c.entity_type, &c.detail)).collect::<Vec<_>>());
        assert_eq!(aligned.unchanged, aligned.total_a - 2);
    }

    #[test]
    fn test_diff_metric_18x12m_no_false_pair_with_default_tol() {
        let pa = temp_dxf_path("metric_a");
        let pb = temp_dxf_path("metric_b");
        let _guard = TempGuard(vec![pa.clone(), pb.clone()]);

        let build_metric = |room_x: f64| {
            let mut doc = CadDocument::new();
            doc.header.insertion_units = 6; // meters
            let mut border = LwPolyline::new();
            border.is_closed = true;
            for (x, y) in [(0.0, 0.0), (18.0, 0.0), (18.0, 12.0), (0.0, 12.0)] {
                border.add_point(Vector2::new(x, y));
            }
            doc.add_entity(EntityType::LwPolyline(border)).unwrap();
            for (txt, x, y) in [
                ("1", 2.0, -0.8),
                ("2", 8.0, -0.8),
                ("3", 14.0, -0.8),
                ("A", -0.8, 2.0),
                ("B", -0.8, 9.0),
                ("会议室 36.0㎡", room_x, 3.0),
            ] {
                doc.add_entity(EntityType::Text(
                    Text::with_value(txt.to_string(), Vector3::new(x, y, 0.0)).with_height(0.25),
                ))
                .unwrap();
            }
            doc
        };

        DxfWriter::new(&build_metric(3.5)).write_to_file(&pa).unwrap();
        DxfWriter::new(&build_metric(6.5)).write_to_file(&pb).unwrap();

        let res = diff_impl_opts(
            pa.to_str().unwrap(),
            pb.to_str().unwrap(),
            "Model",
            false,
            None,
            None,
            None,
            false,
        )
        .unwrap();
        assert_eq!(res.unchanged, 6, "all 6 unchanged entities must stay unchanged; changes={:?}", res.changes.iter().map(|c| &c.detail).collect::<Vec<_>>());
        assert_eq!(res.added, 1);
        assert_eq!(res.removed, 1);
        assert_eq!(res.modified, 0, "unrelated distant texts must never cross-pair as modified");
    }

    #[test]
    fn test_audit_bounded_leader_binding_and_filters() {
        let mut doc = CadDocument::new();
        // Sheet boundary 1000x800 (4 open border edges so centroid (500,400) is 400mm from borders)
        for (x0, y0, x1, y1) in [
            (0.0, 0.0, 1000.0, 0.0),
            (1000.0, 0.0, 1000.0, 800.0),
            (1000.0, 800.0, 0.0, 800.0),
            (0.0, 800.0, 0.0, 0.0),
        ] {
            let mut fl = Line::from_coords(x0, y0, 0.0, x1, y1, 0.0);
            fl.common.layer = "FRAME".to_string();
            doc.add_entity(EntityType::Line(fl)).unwrap();
        }

        // Small isolated room on WALL layer
        let mut room = LwPolyline::new();
        room.common.layer = "WALL".to_string();
        room.is_closed = true;
        for (x, y) in [(100.0, 100.0), (300.0, 100.0), (300.0, 200.0), (100.0, 200.0)] {
            room.add_point(Vector2::new(x, y));
        }
        doc.add_entity(EntityType::LwPolyline(room)).unwrap();

        // Floating leader near (500, 400) far from any text or distant geometry (>300 units)
        let mut ld = Leader::new();
        ld.common.layer = "ANNO".to_string();
        ld.vertices = vec![Vector3::new(500.0, 400.0, 0.0), Vector3::new(510.0, 410.0, 0.0)];
        doc.add_entity(EntityType::Leader(ld)).unwrap();
        doc.add_entity(EntityType::Text(
            Text::with_value("FAR_TITLE_TEXT".to_string(), Vector3::new(920.0, 40.0, 0.0))
                .with_height(4.0),
        ))
        .unwrap();

        let out = audit_doc_filtered(&doc, "Model", false, None, None, &[]).unwrap();
        assert_eq!(out.leader_bindings.len(), 1);
        assert!(out.leader_bindings[0].text.is_empty(), "must not force-bind far text 500mm away");
        assert!(out.leader_bindings[0].target_handle.is_none(), "must not force-bind distant geometry");

        let wall_only = audit_doc_filtered(
            &doc,
            "Model",
            false,
            None,
            Some([90.0, 90.0, 310.0, 210.0]),
            &["wall".to_string()],
        )
        .unwrap();
        assert_eq!(wall_only.closed_loops_count, 1);
        assert!((wall_only.total_net_area_cad - 20_000.0).abs() < 1.0);
    }
}
