//! Universal Arrow & Leader Attribution Graph (D3).
//!
//! Binds BOTH native `LEADER` / `MULTILEADER` entities AND hand-drawn 2-line / `SOLID`-head
//! arrow callouts (a text shelf line connected to an angled leader leg whose tip touches a
//! target geometry entity) to the nearest target entity using an `RTree`-accelerated exact
//! distance query.

use crate::{
    build_layer_states, compute_block_bboxes, detect_ucs_deg, dxftype_name, entity_is_visible,
    ocs_to_wcs_xy, resolve_active_layout, rot_xy, DrawingScaleContext,
};
use acadrust::{CadDocument, EntityType};
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::Path;

#[derive(Debug, Clone, Serialize)]
pub struct AnnotationAttribution {
    pub text: String,
    /// `"mleader"` | `"leader"` | `"hand_drawn_arrow"`
    pub source: &'static str,
    pub arrow_tip_xy: [f64; 2],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_xy: Option<[f64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leader_handle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub points_to_handle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_etype: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_layer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub distance: Option<f64>,
}

fn r2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn r3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

#[inline]
fn dist_pt_seg(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len2 = dx * dx + dy * dy;
    if len2 <= 1e-18 {
        return (p[0] - a[0]).hypot(p[1] - a[1]);
    }
    let t = (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len2).clamp(0.0, 1.0);
    let px = a[0] + t * dx;
    let py = a[1] + t * dy;
    (p[0] - px).hypot(p[1] - py)
}

#[inline]
fn dist_pt_bbox(p: [f64; 2], bb: [f64; 4]) -> f64 {
    let dx = if p[0] < bb[0] {
        bb[0] - p[0]
    } else if p[0] > bb[2] {
        p[0] - bb[2]
    } else {
        0.0
    };
    let dy = if p[1] < bb[1] {
        bb[1] - p[1]
    } else if p[1] > bb[3] {
        p[1] - bb[3]
    } else {
        0.0
    };
    dx.hypot(dy)
}

#[inline]
fn angle_in_arc(ang: f64, start: f64, end: f64) -> bool {
    let tau = std::f64::consts::TAU;
    let s = start.rem_euclid(tau);
    let e = end.rem_euclid(tau);
    let a = ang.rem_euclid(tau);
    let sweep = (e - s).rem_euclid(tau);
    let rel = (a - s).rem_euclid(tau);
    if sweep <= 1e-9 {
        true
    } else {
        rel <= sweep + 1e-6
    }
}

#[derive(Clone)]
enum TargetShape {
    Segment([f64; 2], [f64; 2]),
    Circle([f64; 2], f64),
    Arc([f64; 2], f64, f64, f64),
    BBox([f64; 4]),
}

impl TargetShape {
    fn dist_to(&self, p: [f64; 2]) -> f64 {
        match *self {
            TargetShape::Segment(a, b) => dist_pt_seg(p, a, b),
            TargetShape::Circle(c, r) => ((p[0] - c[0]).hypot(p[1] - c[1]) - r).abs(),
            TargetShape::Arc(c, r, sa, ea) => {
                let ang = (p[1] - c[1]).atan2(p[0] - c[0]);
                if angle_in_arc(ang, sa, ea) {
                    ((p[0] - c[0]).hypot(p[1] - c[1]) - r).abs()
                } else {
                    let p0 = [c[0] + r * sa.cos(), c[1] + r * sa.sin()];
                    let p1 = [c[0] + r * ea.cos(), c[1] + r * ea.sin()];
                    (p[0] - p0[0])
                        .hypot(p[1] - p0[1])
                        .min((p[0] - p1[0]).hypot(p[1] - p1[1]))
                }
            }
            TargetShape::BBox(bb) => dist_pt_bbox(p, bb),
        }
    }

    fn envelope(&self) -> Rectangle<[f64; 2]> {
        match *self {
            TargetShape::Segment(a, b) => Rectangle::from_corners(
                [a[0].min(b[0]), a[1].min(b[1])],
                [a[0].max(b[0]), a[1].max(b[1])],
            ),
            TargetShape::Circle(c, r) | TargetShape::Arc(c, r, _, _) => {
                Rectangle::from_corners([c[0] - r, c[1] - r], [c[0] + r, c[1] + r])
            }
            TargetShape::BBox(bb) => Rectangle::from_corners([bb[0], bb[1]], [bb[2], bb[3]]),
        }
    }
}

struct TargetPrimitive {
    handle: String,
    etype: String,
    layer: String,
    shape: TargetShape,
}

#[derive(Clone)]
struct StrokeSeg {
    handle: String,
    layer: String,
    a: [f64; 2],
    b: [f64; 2],
    from_closed_poly: bool,
}

#[derive(Clone)]
struct TextEntry {
    handle: String,
    text: String,
    xy: [f64; 2],
    height: f64,
    approx_width: f64,
}

#[derive(Clone)]
struct SolidArrowHead {
    handle: String,
    tip: [f64; 2],
    base_mid: [f64; 2],
    length: f64,
}

/// Detect whether a 3- or 4-vertex `SOLID` forms a sharp arrowhead triangle.
/// Returns `(tip_xy, base_mid_xy, length)`.
fn detect_solid_arrowhead(pts_raw: [[f64; 2]; 4]) -> Option<([f64; 2], [f64; 2], f64)> {
    // Deduplicate near-identical corners (3-point SOLID repeats the 3rd/4th corner).
    let mut uniq: Vec<[f64; 2]> = Vec::with_capacity(4);
    for p in pts_raw {
        if !p[0].is_finite() || !p[1].is_finite() {
            return None;
        }
        if !uniq
            .iter()
            .any(|q| (p[0] - q[0]).hypot(p[1] - q[1]) <= 1e-6)
        {
            uniq.push(p);
        }
    }
    if uniq.len() != 3 {
        return None;
    }
    // Check isosceles/slender arrowhead triangle: one shortest base edge and two longer legs.
    let mut best: Option<(usize, f64, f64)> = None;
    for i in 0..3 {
        let p = uniq[i];
        let q = uniq[(i + 1) % 3];
        let r = uniq[(i + 2) % 3];
        let l1 = (q[0] - p[0]).hypot(q[1] - p[1]);
        let l2 = (r[0] - p[0]).hypot(r[1] - p[1]);
        let base = (r[0] - q[0]).hypot(r[1] - q[1]);
        if l1 <= 1e-6 || l2 <= 1e-6 || base <= 1e-6 {
            continue;
        }
        let leg_avg = 0.5 * (l1 + l2);
        let sym = (l1 - l2).abs() / leg_avg;
        let aspect = leg_avg / base;
        // Typical CAD arrowheads have aspect ~ 2.0..6.0 (or 1.3..8.0) and symmetric legs.
        if sym <= 0.35 && (1.25..=10.0).contains(&aspect) {
            if best.map(|b| aspect > b.1).unwrap_or(true) {
                best = Some((i, aspect, leg_avg));
            }
        }
    }
    let (tip_idx, _, leg_avg) = best?;
    let tip = uniq[tip_idx];
    let q = uniq[(tip_idx + 1) % 3];
    let r = uniq[(tip_idx + 2) % 3];
    let base_mid = [0.5 * (q[0] + r[0]), 0.5 * (q[1] + r[1])];
    Some((tip, base_mid, leg_avg))
}

fn text_approx_width(txt: &str, h: f64) -> f64 {
    let mut units = 0.0_f64;
    for ch in txt.chars() {
        if ch.is_ascii() {
            units += 0.65;
        } else {
            units += 1.05;
        }
    }
    (units * h).max(h)
}

/// Extract universal leader & hand-drawn arrow attributions from an already-loaded `CadDocument`.
pub fn extract_arrow_attributions_from_doc(
    doc: &CadDocument,
    file_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
) -> Result<Vec<AnnotationAttribution>, String> {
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

    let xf = |x: f64, y: f64| -> [f64; 2] {
        if do_rot {
            let (rx, ry) = rot_xy(x, y, cos_a, sin_a);
            [rx, ry]
        } else {
            [x, y]
        }
    };

    let blk_bboxes = compute_block_bboxes(doc, &layer_states);
    let scale_ctx = DrawingScaleContext::from_doc_and_ents(doc, &ents, &layer_states, &blk_bboxes);
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, Some(Path::new(file_str)));

    let mut targets: Vec<TargetPrimitive> = Vec::new();
    let mut target_nodes: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = Vec::new();
    let mut stroke_segs: Vec<StrokeSeg> = Vec::new();
    let mut texts: Vec<TextEntry> = Vec::new();
    let mut native_leaders: Vec<(String, Vec<[f64; 2]>)> = Vec::new();
    let mut native_mleaders: Vec<(String, String, [f64; 2], Vec<[f64; 2]>)> = Vec::new();
    let mut solid_heads: Vec<SolidArrowHead> = Vec::new();
    let mut dim_handles: HashSet<String> = HashSet::new();

    let push_target = |targets: &mut Vec<TargetPrimitive>,
                       nodes: &mut Vec<GeomWithData<Rectangle<[f64; 2]>, usize>>,
                       handle: &str,
                       etype: &str,
                       layer: &str,
                       shape: TargetShape| {
        let idx = targets.len();
        let env = shape.envelope();
        targets.push(TargetPrimitive {
            handle: handle.to_string(),
            etype: etype.to_string(),
            layer: layer.to_string(),
            shape,
        });
        nodes.push(GeomWithData::new(env, idx));
    };

    for &e in &ents {
        if !entity_is_visible(e, &layer_states) {
            continue;
        }
        let handle = format!("{:X}", e.common().handle.value());
        let layer = e.common().layer.clone();
        let etype = dxftype_name(e);

        match e {
            EntityType::Line(ln) => {
                let a = xf(ln.start.x, ln.start.y);
                let b = xf(ln.end.x, ln.end.y);
                if (b[0] - a[0]).hypot(b[1] - a[1]) > 1e-6 {
                    push_target(
                        &mut targets,
                        &mut target_nodes,
                        &handle,
                        etype,
                        &layer,
                        TargetShape::Segment(a, b),
                    );
                    stroke_segs.push(StrokeSeg {
                        handle,
                        layer,
                        a,
                        b,
                        from_closed_poly: false,
                    });
                }
            }
            EntityType::LwPolyline(lp) => {
                let pts: Vec<[f64; 2]> = lp
                    .vertices
                    .iter()
                    .map(|v| {
                        let (wx, wy) =
                            ocs_to_wcs_xy(lp.normal, v.location.x, v.location.y, lp.elevation);
                        xf(wx, wy)
                    })
                    .collect();
                if pts.len() >= 2 {
                    let is_open_short_leader = !lp.is_closed && pts.len() <= 3;
                    for win in pts.windows(2) {
                        if (win[1][0] - win[0][0]).hypot(win[1][1] - win[0][1]) > 1e-6 {
                            push_target(
                                &mut targets,
                                &mut target_nodes,
                                &handle,
                                etype,
                                &layer,
                                TargetShape::Segment(win[0], win[1]),
                            );
                            if is_open_short_leader {
                                stroke_segs.push(StrokeSeg {
                                    handle: handle.clone(),
                                    layer: layer.clone(),
                                    a: win[0],
                                    b: win[1],
                                    from_closed_poly: false,
                                });
                            }
                        }
                    }
                    if lp.is_closed && pts.len() >= 3 {
                        let first = pts[0];
                        let last = *pts.last().unwrap();
                        if (first[0] - last[0]).hypot(first[1] - last[1]) > 1e-6 {
                            push_target(
                                &mut targets,
                                &mut target_nodes,
                                &handle,
                                etype,
                                &layer,
                                TargetShape::Segment(last, first),
                            );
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
                        xf(wx, wy)
                    })
                    .collect();
                let closed = p2.flags.is_closed();
                if pts.len() >= 2 {
                    let is_open_short_leader = !closed && pts.len() <= 3;
                    for win in pts.windows(2) {
                        if (win[1][0] - win[0][0]).hypot(win[1][1] - win[0][1]) > 1e-6 {
                            push_target(
                                &mut targets,
                                &mut target_nodes,
                                &handle,
                                etype,
                                &layer,
                                TargetShape::Segment(win[0], win[1]),
                            );
                            if is_open_short_leader {
                                stroke_segs.push(StrokeSeg {
                                    handle: handle.clone(),
                                    layer: layer.clone(),
                                    a: win[0],
                                    b: win[1],
                                    from_closed_poly: false,
                                });
                            }
                        }
                    }
                    if closed && pts.len() >= 3 {
                        let first = pts[0];
                        let last = *pts.last().unwrap();
                        if (first[0] - last[0]).hypot(first[1] - last[1]) > 1e-6 {
                            push_target(
                                &mut targets,
                                &mut target_nodes,
                                &handle,
                                etype,
                                &layer,
                                TargetShape::Segment(last, first),
                            );
                        }
                    }
                }
            }
            EntityType::Circle(c) => {
                let (wx, wy) = ocs_to_wcs_xy(c.normal, c.center.x, c.center.y, c.center.z);
                let center = xf(wx, wy);
                let r = c.radius.abs();
                if r > 1e-6 {
                    push_target(
                        &mut targets,
                        &mut target_nodes,
                        &handle,
                        etype,
                        &layer,
                        TargetShape::Circle(center, r),
                    );
                }
            }
            EntityType::Arc(a) => {
                let (wx, wy) = ocs_to_wcs_xy(a.normal, a.center.x, a.center.y, a.center.z);
                let center = xf(wx, wy);
                let r = a.radius.abs();
                if r > 1e-6 {
                    let sa = if do_rot { a.start_angle + rad } else { a.start_angle };
                    let ea = if do_rot { a.end_angle + rad } else { a.end_angle };
                    push_target(
                        &mut targets,
                        &mut target_nodes,
                        &handle,
                        etype,
                        &layer,
                        TargetShape::Arc(center, r, sa, ea),
                    );
                }
            }
            EntityType::Insert(ins) => {
                if let Some((x0, y0, x1, y1)) = crate::entity_bbox_rotated_indexed(
                    doc,
                    e,
                    &blk_bboxes,
                    None,
                    if do_rot { cos_a } else { 1.0 },
                    if do_rot { sin_a } else { 0.0 },
                    do_rot,
                ) {
                    push_target(
                        &mut targets,
                        &mut target_nodes,
                        &handle,
                        etype,
                        &layer,
                        TargetShape::BBox([x0, y0, x1, y1]),
                    );
                }
                for att in &ins.attributes {
                    if !att.flags.invisible {
                        let txt = decode_ctx.extract_attrib_text(doc, att, "").trim().to_string();
                        if !txt.is_empty() {
                            let h = att.height.abs().max(scale_ctx.median_text_h * 0.5).max(1e-3);
                            texts.push(TextEntry {
                                handle: format!("{:X}", att.common.handle.value()),
                                approx_width: text_approx_width(&txt, h),
                                text: txt,
                                xy: xf(att.insertion_point.x, att.insertion_point.y),
                                height: h,
                            });
                        }
                    }
                }
            }
            EntityType::Solid(so) => {
                let pts = [
                    xf(so.first_corner.x, so.first_corner.y),
                    xf(so.second_corner.x, so.second_corner.y),
                    xf(so.third_corner.x, so.third_corner.y),
                    xf(so.fourth_corner.x, so.fourth_corner.y),
                ];
                if let Some((tip, base_mid, length)) = detect_solid_arrowhead(pts) {
                    solid_heads.push(SolidArrowHead {
                        handle,
                        tip,
                        base_mid,
                        length,
                    });
                }
            }
            EntityType::Text(t) => {
                let txt = decode_ctx.decode_text(&t.value, "").trim().to_string();
                if !txt.is_empty() {
                    let h = t.height.abs().max(scale_ctx.median_text_h * 0.5).max(1e-3);
                    texts.push(TextEntry {
                        handle,
                        approx_width: text_approx_width(&txt, h),
                        text: txt,
                        xy: xf(t.insertion_point.x, t.insertion_point.y),
                        height: h,
                    });
                }
            }
            EntityType::MText(m) => {
                let txt = decode_ctx.strip_mtext(&m.value, "").trim().to_string();
                if !txt.is_empty() {
                    let h = m.height.abs().max(scale_ctx.median_text_h * 0.5).max(1e-3);
                    texts.push(TextEntry {
                        handle,
                        approx_width: text_approx_width(&txt, h),
                        text: txt,
                        xy: xf(m.insertion_point.x, m.insertion_point.y),
                        height: h,
                    });
                }
            }
            EntityType::Leader(ld) => {
                let pts: Vec<[f64; 2]> = ld.vertices.iter().map(|v| xf(v.x, v.y)).collect();
                if pts.len() >= 2 {
                    native_leaders.push((handle, pts));
                }
            }
            EntityType::MultiLeader(ml) => {
                let txt = decode_ctx.strip_mtext(&ml.context.text_string, "").trim().to_string();
                let txy = xf(ml.context.text_location.x, ml.context.text_location.y);
                let mut tips = Vec::new();
                for root in &ml.context.leader_roots {
                    for line in &root.lines {
                        if let Some(first) = line.points.first() {
                            tips.push(xf(first.x, first.y));
                        }
                    }
                }
                if tips.is_empty() {
                    tips.push(txy);
                }
                native_mleaders.push((handle, txt, txy, tips));
            }
            EntityType::Dimension(_) => {
                dim_handles.insert(handle);
            }
            _ => {}
        }
    }

    let target_tree = RTree::bulk_load(target_nodes);
    let geom_search_r = scale_ctx.leader_geom_max_dist();
    let text_search_r = scale_ctx.leader_text_max_dist();

    let find_nearest_target = |tip: [f64; 2], max_r: f64, exclude: &HashSet<&str>| {
        let env = AABB::from_corners([tip[0] - max_r, tip[1] - max_r], [tip[0] + max_r, tip[1] + max_r]);
        let mut best: Option<(f64, &TargetPrimitive)> = None;
        for node in target_tree.locate_in_envelope_intersecting(env) {
            let tp = &targets[node.data];
            if exclude.contains(tp.handle.as_str()) {
                continue;
            }
            let d = tp.shape.dist_to(tip);
            if d <= max_r {
                let replace = match best {
                    None => true,
                    Some((bd, btp)) => {
                        d + 1e-6 < bd || ((d - bd).abs() <= 1e-6 && tp.handle < btp.handle)
                    }
                };
                if replace {
                    best = Some((d, tp));
                }
            }
        }
        best
    };

    let mut out: Vec<AnnotationAttribution> = Vec::new();
    let mut attributed_texts: HashSet<String> = HashSet::new();

    // 1. Native MULTILEADER attributions
    for (handle, txt, txy, tips) in &native_mleaders {
        let mut ex: HashSet<&str> = HashSet::new();
        ex.insert(handle.as_str());
        for &tip in tips {
            let best = find_nearest_target(tip, geom_search_r, &ex);
            out.push(AnnotationAttribution {
                text: txt.clone(),
                source: "mleader",
                arrow_tip_xy: [r2(tip[0]), r2(tip[1])],
                text_xy: Some([r2(txy[0]), r2(txy[1])]),
                leader_handle: Some(handle.clone()),
                points_to_handle: best.map(|(_, tp)| tp.handle.clone()),
                target_etype: best.map(|(_, tp)| tp.etype.clone()),
                target_layer: best.map(|(_, tp)| tp.layer.clone()),
                distance: best.map(|(d, _)| r3(d)),
            });
        }
    }

    // 2. Native LEADER attributions
    for (handle, pts) in &native_leaders {
        let first = pts[0];
        let last = *pts.last().unwrap();
        // Usually vertices[0] is arrowhead tip, vertices[last] is text tail.
        let near_last = texts
            .iter()
            .map(|t| ((t.xy[0] - last[0]).hypot(t.xy[1] - last[1]), t))
            .min_by(|a, b| a.0.total_cmp(&b.0));
        let near_first = texts
            .iter()
            .map(|t| ((t.xy[0] - first[0]).hypot(t.xy[1] - first[1]), t))
            .min_by(|a, b| a.0.total_cmp(&b.0));

        let (tip, chosen_text) = match (near_last, near_first) {
            (Some((dl, tl)), Some((df, tf))) => {
                if dl <= text_search_r && dl <= df * 1.15 {
                    (first, Some(tl))
                } else if df <= text_search_r && df < dl {
                    (last, Some(tf))
                } else {
                    (first, None)
                }
            }
            (Some((dl, tl)), None) if dl <= text_search_r => (first, Some(tl)),
            (None, Some((df, tf))) if df <= text_search_r => (last, Some(tf)),
            _ => (first, None),
        };

        let mut ex: HashSet<&str> = HashSet::new();
        ex.insert(handle.as_str());
        if let Some(t) = chosen_text {
            ex.insert(t.handle.as_str());
            attributed_texts.insert(t.handle.clone());
        }
        let best = find_nearest_target(tip, geom_search_r, &ex);
        out.push(AnnotationAttribution {
            text: chosen_text.map(|t| t.text.clone()).unwrap_or_default(),
            source: "leader",
            arrow_tip_xy: [r2(tip[0]), r2(tip[1])],
            text_xy: chosen_text.map(|t| [r2(t.xy[0]), r2(t.xy[1])]),
            leader_handle: Some(handle.clone()),
            points_to_handle: best.map(|(_, tp)| tp.handle.clone()),
            target_etype: best.map(|(_, tp)| tp.etype.clone()),
            target_layer: best.map(|(_, tp)| tp.layer.clone()),
            distance: best.map(|(d, _)| r3(d)),
        });
    }

    // 3. Hand-drawn 2-line / SOLID-head arrow callout detector
    // Index stroke segments by bounding box for fast endpoint-connectivity lookup.
    if !stroke_segs.is_empty() && !texts.is_empty() {
        let seg_nodes: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = stroke_segs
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
        let seg_tree = RTree::bulk_load(seg_nodes);

        // Precompute endpoint degree to distinguish open hand-drawn leaders from closed box corners.
        let endpoint_snap_base = (scale_ctx.median_text_h * 0.2).clamp(1e-3, 5.0);
        let mut solid_handles: HashSet<&str> = HashSet::new();
        for sh in &solid_heads {
            solid_handles.insert(sh.handle.as_str());
        }

        // For each text not already bound to a native LEADER, search for a nearby shelf line
        // connected to an angled leader leg pointing at a target entity.
        let mut used_leg_pairs: HashSet<(usize, usize)> = HashSet::new();
        // Sort texts deterministically by (y desc, x asc, handle asc)
        let mut text_order: Vec<usize> = (0..texts.len()).collect();
        text_order.sort_by(|&i, &j| {
            texts[j].xy[1]
                .total_cmp(&texts[i].xy[1])
                .then_with(|| texts[i].xy[0].total_cmp(&texts[j].xy[0]))
                .then_with(|| texts[i].handle.cmp(&texts[j].handle))
        });

        for ti in text_order {
            let te = &texts[ti];
            if attributed_texts.contains(&te.handle) {
                continue;
            }
            let h = te.height;
            let shelf_search_r = (h * 4.0).max(te.approx_width * 0.75);
            let env = AABB::from_corners(
                [te.xy[0] - shelf_search_r, te.xy[1] - h * 4.0],
                [te.xy[0] + te.approx_width + shelf_search_r, te.xy[1] + h * 4.0],
            );

            // Candidate shelf lines near the text.
            let mut best_match: Option<(f64, usize, usize, [f64; 2], Option<String>, &TargetPrimitive, f64)> = None;

            for node in seg_tree.locate_in_envelope_intersecting(env) {
                let si = node.data;
                let shelf = &stroke_segs[si];
                if shelf.from_closed_poly {
                    continue;
                }
                let sdx = shelf.b[0] - shelf.a[0];
                let sdy = shelf.b[1] - shelf.a[1];
                let slen = sdx.hypot(sdy);
                if slen < h * 0.6 || slen > (h * 45.0).max(te.approx_width * 3.0) {
                    continue;
                }
                // Shelf line is typically near-horizontal (or near-vertical for rotated callouts).
                let is_horiz = sdy.abs() <= slen * 0.22;
                let is_vert = sdx.abs() <= slen * 0.22;
                if !is_horiz && !is_vert {
                    continue;
                }

                // Check proximity between text insertion/midpoint and the shelf segment.
                let text_mid = if is_horiz {
                    [te.xy[0] + te.approx_width * 0.35, te.xy[1] + h * 0.35]
                } else {
                    [te.xy[0], te.xy[1]]
                };
                let d_ins = dist_pt_seg(te.xy, shelf.a, shelf.b);
                let d_mid = dist_pt_seg(text_mid, shelf.a, shelf.b);
                let d_txt = d_ins.min(d_mid);
                if d_txt > h * 2.5 {
                    continue;
                }
                // Verify text projects along or very close to shelf span.
                let ux = sdx / slen;
                let uy = sdy / slen;
                let proj_ins = (te.xy[0] - shelf.a[0]) * ux + (te.xy[1] - shelf.a[1]) * uy;
                let proj_mid = (text_mid[0] - shelf.a[0]) * ux + (text_mid[1] - shelf.a[1]) * uy;
                let pad = h * 2.0;
                let on_span = (proj_ins >= -pad && proj_ins <= slen + pad)
                    || (proj_mid >= -pad && proj_mid <= slen + pad);
                if !on_span {
                    continue;
                }

                let snap_tol = (h * 0.35).max(slen * 0.05).max(endpoint_snap_base);

                // Inspect both ends of the shelf for a connected angled leader leg.
                for (elbow, other_shelf_end) in [(shelf.a, shelf.b), (shelf.b, shelf.a)] {
                    // Check how many segments touch the free end of the shelf;
                    // a true text shelf normally has a free tail end (degree 0 other than itself).
                    let free_env = AABB::from_corners(
                        [other_shelf_end[0] - snap_tol, other_shelf_end[1] - snap_tol],
                        [other_shelf_end[0] + snap_tol, other_shelf_end[1] + snap_tol],
                    );
                    let other_end_neighbors = seg_tree
                        .locate_in_envelope_intersecting(free_env)
                        .filter(|n| {
                            if n.data == si {
                                return false;
                            }
                            let nb = &stroke_segs[n.data];
                            let da = (nb.a[0] - other_shelf_end[0]).hypot(nb.a[1] - other_shelf_end[1]);
                            let db = (nb.b[0] - other_shelf_end[0]).hypot(nb.b[1] - other_shelf_end[1]);
                            da.min(db) <= snap_tol
                        })
                        .count();
                    if other_end_neighbors >= 2 {
                        continue;
                    }

                    let elbow_env = AABB::from_corners(
                        [elbow[0] - snap_tol, elbow[1] - snap_tol],
                        [elbow[0] + snap_tol, elbow[1] + snap_tol],
                    );
                    for lnode in seg_tree.locate_in_envelope_intersecting(elbow_env) {
                        let li = lnode.data;
                        if li == si {
                            continue;
                        }
                        let leg = &stroke_segs[li];
                        if leg.from_closed_poly {
                            continue;
                        }
                        // Same layer or 0-layer compatibility for hand-drawn callouts
                        if !shelf.layer.eq_ignore_ascii_case(&leg.layer)
                            && shelf.layer != "0"
                            && leg.layer != "0"
                        {
                            continue;
                        }
                        let da = (leg.a[0] - elbow[0]).hypot(leg.a[1] - elbow[1]);
                        let db = (leg.b[0] - elbow[0]).hypot(leg.b[1] - elbow[1]);
                        let (elbow_dist, mut tip) = if da <= db {
                            (da, leg.b)
                        } else {
                            (db, leg.a)
                        };
                        if elbow_dist > snap_tol {
                            continue;
                        }
                        let ldx = tip[0] - elbow[0];
                        let ldy = tip[1] - elbow[1];
                        let llen = ldx.hypot(ldy);
                        if llen < h * 0.8 || llen > (scale_ctx.sheet_diag * 0.45).max(h * 80.0) {
                            continue;
                        }

                        // Angle between shelf (pointing away from elbow) and leg (pointing to tip):
                        // must be non-collinear (12..168 deg), typical leaders are 100..165 deg or 20..85 deg.
                        let svx = (other_shelf_end[0] - elbow[0]) / slen;
                        let svy = (other_shelf_end[1] - elbow[1]) / slen;
                        let lvx = ldx / llen;
                        let lvy = ldy / llen;
                        let cos_ang = (svx * lvx + svy * lvy).clamp(-1.0, 1.0);
                        let ang_deg = cos_ang.acos().to_degrees();
                        if !(12.0..=168.0).contains(&ang_deg) {
                            continue;
                        }

                        // Optional SOLID arrowhead refinement near `tip`.
                        let mut matched_solid: Option<&str> = None;
                        for sh in &solid_heads {
                            let dt = (sh.tip[0] - tip[0]).hypot(sh.tip[1] - tip[1]);
                            let dbm = (sh.base_mid[0] - tip[0]).hypot(sh.base_mid[1] - tip[1]);
                            if dt.min(dbm) <= (sh.length * 1.2).max(h * 1.5) {
                                tip = sh.tip;
                                matched_solid = Some(sh.handle.as_str());
                                break;
                            }
                        }

                        // Exclude the shelf & leg themselves (and matched solid head) from target search.
                        let mut ex: HashSet<&str> = HashSet::new();
                        ex.insert(shelf.handle.as_str());
                        ex.insert(leg.handle.as_str());
                        ex.insert(te.handle.as_str());
                        if let Some(sh_h) = matched_solid {
                            ex.insert(sh_h);
                        }

                        // Hand-drawn arrow tip should touch or nearly touch the target entity.
                        let tip_tol = if matched_solid.is_some() {
                            (h * 3.0).max(geom_search_r * 0.25)
                        } else {
                            (h * 1.8).max(scale_ctx.default_gap_tol() * 5.0).max(1.5)
                        };
                        let Some((target_dist, target_prim)) = find_nearest_target(tip, tip_tol, &ex) else {
                            continue;
                        };

                        // Avoid mistaking a closed box's two adjacent edges pointing at another box edge
                        // when the shelf's free end is also connected AND target_dist > 0.5*h.
                        if other_end_neighbors > 0 && matched_solid.is_none() && target_dist > h * 0.5 {
                            continue;
                        }

                        let bonus = if matched_solid.is_some() { -h * 0.5 } else { 0.0 };
                        // Prefer acute/obtuse angled leaders (not 90-deg box corners unless solid head or touching target)
                        let ortho_pen = if (ang_deg - 90.0).abs() < 3.0 && matched_solid.is_none() {
                            h * 0.6
                        } else {
                            0.0
                        };
                        let score = target_dist * 2.0 + d_txt + ortho_pen + bonus;
                        let better = match best_match {
                            None => true,
                            Some((bs, _, _, _, _, _, _)) => score < bs,
                        };
                        if better {
                            best_match = Some((
                                score,
                                si,
                                li,
                                tip,
                                Some(leg.handle.clone()),
                                target_prim,
                                target_dist,
                            ));
                        }
                    }
                }
            }

            if let Some((_, si, li, tip, leg_handle, target_prim, target_dist)) = best_match {
                let pair_key = (si.min(li), si.max(li));
                if used_leg_pairs.insert(pair_key) {
                    attributed_texts.insert(te.handle.clone());
                    out.push(AnnotationAttribution {
                        text: te.text.clone(),
                        source: "hand_drawn_arrow",
                        arrow_tip_xy: [r2(tip[0]), r2(tip[1])],
                        text_xy: Some([r2(te.xy[0]), r2(te.xy[1])]),
                        leader_handle: leg_handle,
                        points_to_handle: Some(target_prim.handle.clone()),
                        target_etype: Some(target_prim.etype.clone()),
                        target_layer: Some(target_prim.layer.clone()),
                        distance: Some(r3(target_dist)),
                    });
                }
            }
        }
    }

    // Deterministic ordering & deduplication
    out.sort_by(|a, b| {
        b.arrow_tip_xy[1]
            .total_cmp(&a.arrow_tip_xy[1])
            .then_with(|| a.arrow_tip_xy[0].total_cmp(&b.arrow_tip_xy[0]))
            .then_with(|| a.text.cmp(&b.text))
            .then_with(|| a.points_to_handle.cmp(&b.points_to_handle))
    });

    // Dedup identical (text, points_to_handle, quantized tip)
    let mut seen: HashSet<(String, Option<String>, i64, i64)> = HashSet::new();
    let mut deduped = Vec::with_capacity(out.len());
    for item in out {
        let key = (
            item.text.clone(),
            item.points_to_handle.clone(),
            (item.arrow_tip_xy[0] * 10.0).round() as i64,
            (item.arrow_tip_xy[1] * 10.0).round() as i64,
        );
        if seen.insert(key) {
            deduped.push(item);
        }
    }
    let _ = HashMap::<String, usize>::new(); // keep imports clean if needed
    Ok(deduped)
}

pub fn extract_arrow_attributions_rs(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
) -> Result<Vec<AnnotationAttribution>, String> {
    let (doc, _, _) = crate::render::load_cached_doc(Path::new(path_str))?;
    extract_arrow_attributions_from_doc(&doc, path_str, layout_arg, auto_rotate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{Leader, Line, LwPolyline, LwVertex, Solid, Text};
    use acadrust::{CadDocument, EntityType, Vector2, Vector3};

    #[test]
    fn test_hand_drawn_two_line_arrow_and_native_leader_attribution() {
        let mut doc = CadDocument::new();

        // Target part rectangle [0..80] x [0..50] on layer PART
        let mut poly = LwPolyline::new();
        poly.common.layer = "PART".to_string();
        poly.is_closed = true;
        for (x, y) in [(0.0, 0.0), (80.0, 0.0), (80.0, 50.0), (0.0, 50.0)] {
            poly.vertices.push(LwVertex::new(Vector2::new(x, y)));
        }
        let part_h = doc.add_entity(EntityType::LwPolyline(poly)).unwrap();
        let part_h_hex = format!("{:X}", part_h.value());

        // Hand-drawn 2-line arrow pointing to right edge (80, 25)
        doc.add_entity(EntityType::Line(Line::from_coords(
            105.0, 40.0, 0.0, 92.0, 40.0, 0.0,
        )))
        .unwrap();
        doc.add_entity(EntityType::Line(Line::from_coords(
            92.0, 40.0, 0.0, 80.0, 25.0, 0.0,
        )))
        .unwrap();
        doc.add_entity(EntityType::Text(
            Text::with_value("淬火HRC45".to_string(), Vector3::new(93.0, 41.5, 0.0))
                .with_height(3.0),
        ))
        .unwrap();

        // Native LEADER pointing to top edge (40, 50)
        let mut ld = Leader::new();
        ld.vertices = vec![
            Vector3::new(40.0, 50.0, 0.0),
            Vector3::new(50.0, 65.0, 0.0),
            Vector3::new(65.0, 65.0, 0.0),
        ];
        doc.add_entity(EntityType::Leader(ld)).unwrap();
        doc.add_entity(EntityType::Text(
            Text::with_value("表面发黑".to_string(), Vector3::new(52.0, 66.0, 0.0))
                .with_height(3.0),
        ))
        .unwrap();

        // SOLID arrowhead helper sanity check
        let so = Solid::new(
            Vector3::new(0.0, 25.0, 0.0),
            Vector3::new(-4.0, 26.0, 0.0),
            Vector3::new(-4.0, 24.0, 0.0),
            Vector3::new(-4.0, 24.0, 0.0),
        );
        doc.add_entity(EntityType::Solid(so)).unwrap();

        let attrs = extract_arrow_attributions_from_doc(&doc, "part.dxf", "Model", false).unwrap();
        let hand = attrs
            .iter()
            .find(|a| a.source == "hand_drawn_arrow" && a.text == "淬火HRC45")
            .expect("expected hand_drawn_arrow attribution");
        assert_eq!(hand.points_to_handle.as_deref(), Some(part_h_hex.as_str()));
        assert_eq!(hand.target_layer.as_deref(), Some("PART"));
        assert!(hand.distance.unwrap_or(99.0) < 0.01);

        let native = attrs
            .iter()
            .find(|a| a.source == "leader" && a.text == "表面发黑")
            .expect("expected native leader attribution");
        assert_eq!(native.points_to_handle.as_deref(), Some(part_h_hex.as_str()));
        assert!(native.distance.unwrap_or(99.0) < 0.01);
    }
}
