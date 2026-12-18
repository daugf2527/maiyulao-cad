//! Universal Arrow & Leader Attribution Graph (D3).
//!
//! Binds BOTH native `LEADER` / `MULTILEADER` entities AND hand-drawn 2-line / `SOLID`-head
//! arrow callouts (a text shelf line connected to an angled leader leg whose tip touches a
//! target geometry entity) to the nearest target entity using an `RTree`-accelerated exact
//! distance query.

use crate::{
    build_layer_states, compute_block_bboxes, detect_ucs_deg, dxftype_name, entity_is_visible,
    resolve_active_layout, rot_xy, DrawingScaleContext,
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

#[inline]
fn r2(v: f64) -> f64 {
    cad_kernel::ScaleContext::round_sig12(v)
}

#[inline]
fn r3(v: f64) -> f64 {
    cad_kernel::ScaleContext::round_sig12(v)
}

use crate::dist_pt_seg;

fn is_structural_or_border_layer(layer: &str) -> bool {
    let up = layer.trim().to_ascii_uppercase();
    up.starts_with("WALL")
        || up.contains("-WALL")
        || up.contains("_WALL")
        || up.starts_with("AXIS")
        || up.contains("-AXIS")
        || up.contains("_AXIS")
        || up.starts_with("GRID")
        || up.contains("-GRID")
        || up.starts_with("BORDER")
        || up.contains("-BORDER")
        || up.contains("_BORDER")
        || up.starts_with("FRAME")
        || up.starts_with("TITLE")
        || layer.contains('墙')
        || layer.contains('轴')
        || layer.contains("图框")
}

#[inline]
fn pt_inside_bbox(p: [f64; 2], bb: [f64; 4], pad: f64) -> bool {
    p[0] >= bb[0] - pad && p[0] <= bb[2] + pad && p[1] >= bb[1] - pad && p[1] <= bb[3] + pad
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
        }
    }

    fn bbox_corners(&self) -> [f64; 4] {
        match *self {
            TargetShape::Segment(a, b) => [
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[0].max(b[0]),
                a[1].max(b[1]),
            ],
            TargetShape::Circle(c, r) | TargetShape::Arc(c, r, _, _) => {
                [c[0] - r, c[1] - r, c[0] + r, c[1] + r]
            }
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
fn detect_solid_arrowhead(
    pts_raw: [[f64; 2]; 4],
    geom_eps: f64,
    coinc_tol: f64,
) -> Option<([f64; 2], [f64; 2], f64)> {
    // Deduplicate near-identical corners (3-point SOLID repeats the 3rd/4th corner).
    let mut uniq: Vec<[f64; 2]> = Vec::with_capacity(4);
    for p in pts_raw {
        if !p[0].is_finite() || !p[1].is_finite() {
            return None;
        }
        if !uniq
            .iter()
            .any(|q| (p[0] - q[0]).hypot(p[1] - q[1]) <= coinc_tol)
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
        if l1 <= geom_eps || l2 <= geom_eps || base <= geom_eps {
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
    crate::estimate_cad_text_width(txt, h, 1.0).max(h.abs())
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
    let geom_eps = scale_ctx.geom_eps();
    let coinc_tol = scale_ctx.coincident_tol();
    let col_tol = scale_ctx.collinear_tol();
    let min_text_h = (scale_ctx.median_text_h * 0.5).max(geom_eps);
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, Some(Path::new(file_str)));

    let mut targets: Vec<TargetPrimitive> = Vec::new();
    let mut target_nodes: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = Vec::new();
    let mut insert_outer_bboxes: HashMap<String, [f64; 4]> = HashMap::new();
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

    #[allow(clippy::too_many_arguments)]
    fn index_insert_block_curves(
        doc: &CadDocument,
        ins: &acadrust::entities::Insert,
        parent_mat: [f64; 6],
        parent_layer: &str,
        depth: usize,
        stack: &mut Vec<String>,
        layer_states: &HashMap<String, crate::LayerState>,
        do_rot: bool,
        cos_a: f64,
        sin_a: f64,
        rad: f64,
        geom_eps: f64,
        top_handle: &str,
        top_layer: &str,
        targets: &mut Vec<TargetPrimitive>,
        nodes: &mut Vec<GeomWithData<Rectangle<[f64; 2]>, usize>>,
        acc_bb: &mut Option<[f64; 4]>,
    ) {
        if cad_kernel::check_block_expand(depth, &ins.block_name, stack)
            != cad_kernel::BlockExpandGuard::Allow
        {
            return;
        }
        let Some(br) = cad_kernel::resolve_insert_block(doc, ins) else {
            return;
        };
        let (cells, _) = cad_kernel::expand_insert_cells_se3(
            ins,
            cad_kernel::block_base_point(doc, &ins.block_name),
            None,
            cad_kernel::MAX_MINSERT_DIM,
        );

        fn emit_shape(
            top_handle: &str,
            top_layer: &str,
            targets: &mut Vec<TargetPrimitive>,
            nodes: &mut Vec<GeomWithData<Rectangle<[f64; 2]>, usize>>,
            acc_bb: &mut Option<[f64; 4]>,
            shape: TargetShape,
        ) {
            let sbb = shape.bbox_corners();
            *acc_bb = Some(match *acc_bb {
                None => sbb,
                Some(b) => [
                    b[0].min(sbb[0]),
                    b[1].min(sbb[1]),
                    b[2].max(sbb[2]),
                    b[3].max(sbb[3]),
                ],
            });
            let idx = targets.len();
            let env = shape.envelope();
            targets.push(TargetPrimitive {
                handle: top_handle.to_string(),
                etype: "INSERT".to_string(),
                layer: top_layer.to_string(),
                shape,
            });
            nodes.push(GeomWithData::new(env, idx));
        }

        stack.push(ins.block_name.clone());
        for cell in cells.into_iter().take(256) {
            let cur = cad_kernel::compose_mat2d(parent_mat, cell.mat2d());
            let xf_pt = |x: f64, y: f64| -> [f64; 2] {
                let wx = cur[0] * x + cur[1] * y + cur[4];
                let wy = cur[2] * x + cur[3] * y + cur[5];
                if do_rot {
                    let (rx, ry) = rot_xy(wx, wy, cos_a, sin_a);
                    [rx, ry]
                } else {
                    [wx, wy]
                }
            };
            let col_x = cur[0].hypot(cur[2]);
            let col_y = cur[1].hypot(cur[3]);
            let det = cur[0] * cur[3] - cur[1] * cur[2];
            let uniform_pos = col_x > 1e-9
                && col_y > 1e-9
                && (col_x - col_y).abs() <= 1e-3 * col_x.max(col_y)
                && det > 0.0;
            let mat_rot = cur[2].atan2(cur[0]);

            for &eh in &br.entity_handles {
                let Some(be) = doc.get_entity(eh) else {
                    continue;
                };
                let child_eff_ly = cad_kernel::effective_child_layer(
                    be.common().layer.as_str(),
                    parent_layer,
                    depth + 1,
                );
                let visible = !be.common().invisible
                    && layer_states
                        .get(&child_eff_ly.to_ascii_lowercase())
                        .map(|ls| ls.visible)
                        .unwrap_or(true);
                if !visible {
                    continue;
                }
                match be {
                    EntityType::Line(ln) => {
                        let a = xf_pt(ln.start.x, ln.start.y);
                        let b = xf_pt(ln.end.x, ln.end.y);
                        if (b[0] - a[0]).hypot(b[1] - a[1]) > geom_eps {
                            emit_shape(
                                top_handle,
                                top_layer,
                                targets,
                                nodes,
                                acc_bb,
                                TargetShape::Segment(a, b),
                            );
                        }
                    }
                    EntityType::LwPolyline(lp) => {
                        let pts: Vec<[f64; 2]> = crate::wcs_view::lwpolyline_vertices_wcs(lp)
                            .into_iter()
                            .map(|[wx, wy]| xf_pt(wx, wy))
                            .collect();
                        if pts.len() >= 2 {
                            for win in pts.windows(2) {
                                if (win[1][0] - win[0][0]).hypot(win[1][1] - win[0][1]) > geom_eps {
                                    emit_shape(
                                        top_handle,
                                        top_layer,
                                        targets,
                                        nodes,
                                        acc_bb,
                                        TargetShape::Segment(win[0], win[1]),
                                    );
                                }
                            }
                            if lp.is_closed && pts.len() >= 3 {
                                let first = pts[0];
                                let last = *pts.last().unwrap();
                                if (first[0] - last[0]).hypot(first[1] - last[1]) > geom_eps {
                                    emit_shape(
                                        top_handle,
                                        top_layer,
                                        targets,
                                        nodes,
                                        acc_bb,
                                        TargetShape::Segment(last, first),
                                    );
                                }
                            }
                        }
                    }
                    EntityType::Polyline2D(p2) => {
                        let pts: Vec<[f64; 2]> = crate::wcs_view::polyline2d_vertices_wcs(p2)
                            .into_iter()
                            .map(|[wx, wy]| xf_pt(wx, wy))
                            .collect();
                        let closed = p2.flags.is_closed();
                        if pts.len() >= 2 {
                            for win in pts.windows(2) {
                                if (win[1][0] - win[0][0]).hypot(win[1][1] - win[0][1]) > geom_eps {
                                    emit_shape(
                                        top_handle,
                                        top_layer,
                                        targets,
                                        nodes,
                                        acc_bb,
                                        TargetShape::Segment(win[0], win[1]),
                                    );
                                }
                            }
                            if closed && pts.len() >= 3 {
                                let first = pts[0];
                                let last = *pts.last().unwrap();
                                if (first[0] - last[0]).hypot(first[1] - last[1]) > geom_eps {
                                    emit_shape(
                                        top_handle,
                                        top_layer,
                                        targets,
                                        nodes,
                                        acc_bb,
                                        TargetShape::Segment(last, first),
                                    );
                                }
                            }
                        }
                    }
                    EntityType::Circle(c) => {
                        let ([cx, cy], r) = crate::wcs_view::circle_wcs(c);
                        let r_w = r * 0.5 * (col_x + col_y);
                        if r_w > geom_eps {
                            if uniform_pos {
                                let center = xf_pt(cx, cy);
                                emit_shape(
                                    top_handle,
                                    top_layer,
                                    targets,
                                    nodes,
                                    acc_bb,
                                    TargetShape::Circle(center, r_w),
                                );
                            } else {
                                let n = 24usize;
                                let mut prev = xf_pt(cx + r, cy);
                                for k in 1..=n {
                                    let ang = (k as f64) * std::f64::consts::TAU / (n as f64);
                                    let cur_p = xf_pt(cx + r * ang.cos(), cy + r * ang.sin());
                                    if (cur_p[0] - prev[0]).hypot(cur_p[1] - prev[1]) > geom_eps {
                                        emit_shape(
                                            top_handle,
                                            top_layer,
                                            targets,
                                            nodes,
                                            acc_bb,
                                            TargetShape::Segment(prev, cur_p),
                                        );
                                    }
                                    prev = cur_p;
                                }
                            }
                        }
                    }
                    EntityType::Arc(a) => {
                        let w_arc = crate::wcs_view::arc_wcs(a);
                        let r_w = w_arc.radius * 0.5 * (col_x + col_y);
                        if r_w > geom_eps {
                            if uniform_pos && w_arc.wcs_angles.is_some() {
                                let (w_sa, w_ea) = w_arc.wcs_angles.unwrap();
                                let center = xf_pt(w_arc.center[0], w_arc.center[1]);
                                let extra_rot = mat_rot + if do_rot { rad } else { 0.0 };
                                emit_shape(
                                    top_handle,
                                    top_layer,
                                    targets,
                                    nodes,
                                    acc_bb,
                                    TargetShape::Arc(
                                        center,
                                        r_w,
                                        w_sa + extra_rot,
                                        w_ea + extra_rot,
                                    ),
                                );
                            } else {
                                let pts: Vec<[f64; 2]> = crate::wcs_view::sample_arc_wcs(a, 4, 24)
                                    .into_iter()
                                    .map(|[px, py]| xf_pt(px, py))
                                    .collect();
                                for win in pts.windows(2) {
                                    if (win[1][0] - win[0][0]).hypot(win[1][1] - win[0][1]) > geom_eps {
                                        emit_shape(
                                            top_handle,
                                            top_layer,
                                            targets,
                                            nodes,
                                            acc_bb,
                                            TargetShape::Segment(win[0], win[1]),
                                        );
                                    }
                                }
                            }
                        }
                    }
                    other if cad_kernel::is_insert(other) => {
                        let sub_ins = cad_kernel::as_insert(other).unwrap();
                        index_insert_block_curves(
                            doc,
                            sub_ins,
                            cur,
                            child_eff_ly,
                            depth + 1,
                            stack,
                            layer_states,
                            do_rot,
                            cos_a,
                            sin_a,
                            rad,
                            geom_eps,
                            top_handle,
                            top_layer,
                            targets,
                            nodes,
                            acc_bb,
                        );
                    }
                    _ => {}
                }
            }
        }
        stack.pop();
    }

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
                if (b[0] - a[0]).hypot(b[1] - a[1]) > geom_eps {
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
                let pts: Vec<[f64; 2]> = crate::wcs_view::lwpolyline_vertices_wcs(lp)
                    .into_iter()
                    .map(|[wx, wy]| xf(wx, wy))
                    .collect();
                if pts.len() >= 2 {
                    let is_open_short_leader = !lp.is_closed && pts.len() <= 3;
                    for win in pts.windows(2) {
                        if (win[1][0] - win[0][0]).hypot(win[1][1] - win[0][1]) > geom_eps {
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
                        if (first[0] - last[0]).hypot(first[1] - last[1]) > geom_eps {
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
                let pts: Vec<[f64; 2]> = crate::wcs_view::polyline2d_vertices_wcs(p2)
                    .into_iter()
                    .map(|[wx, wy]| xf(wx, wy))
                    .collect();
                let closed = p2.flags.is_closed();
                if pts.len() >= 2 {
                    let is_open_short_leader = !closed && pts.len() <= 3;
                    for win in pts.windows(2) {
                        if (win[1][0] - win[0][0]).hypot(win[1][1] - win[0][1]) > geom_eps {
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
                        if (first[0] - last[0]).hypot(first[1] - last[1]) > geom_eps {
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
                let ([wx, wy], r) = crate::wcs_view::circle_wcs(c);
                let center = xf(wx, wy);
                if r > geom_eps {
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
                let w_arc = crate::wcs_view::arc_wcs(a);
                let center = xf(w_arc.center[0], w_arc.center[1]);
                let r = w_arc.radius;
                if r > geom_eps {
                    if let Some((w_sa, w_ea)) = w_arc.wcs_angles {
                        let sa = if do_rot { w_sa + rad } else { w_sa };
                        let ea = if do_rot { w_ea + rad } else { w_ea };
                        push_target(
                            &mut targets,
                            &mut target_nodes,
                            &handle,
                            etype,
                            &layer,
                            TargetShape::Arc(center, r, sa, ea),
                        );
                    } else {
                        let pts: Vec<[f64; 2]> = crate::wcs_view::sample_arc_wcs(a, 4, 24)
                            .into_iter()
                            .map(|[px, py]| xf(px, py))
                            .collect();
                        for win in pts.windows(2) {
                            if (win[1][0] - win[0][0]).hypot(win[1][1] - win[0][1]) > geom_eps {
                                push_target(
                                    &mut targets,
                                    &mut target_nodes,
                                    &handle,
                                    etype,
                                    &layer,
                                    TargetShape::Segment(win[0], win[1]),
                                );
                            }
                        }
                    }
                }
            }
            other if cad_kernel::is_insert(other) => {
                let ins = cad_kernel::as_insert(other).unwrap();
                // Recurse into INSERT block entities with canonical guard/base_point/layer-0
                // rules and index their actual transformed boundary curves (never a filled BBox!).
                let mut ins_acc_bb: Option<[f64; 4]> = None;
                let mut stack: Vec<String> = Vec::new();
                index_insert_block_curves(
                    doc,
                    ins,
                    [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                    &layer,
                    0,
                    &mut stack,
                    &layer_states,
                    do_rot,
                    cos_a,
                    sin_a,
                    rad,
                    geom_eps,
                    &handle,
                    &layer,
                    &mut targets,
                    &mut target_nodes,
                    &mut ins_acc_bb,
                );
                if let Some(bb) = ins_acc_bb {
                    insert_outer_bboxes.insert(handle.clone(), bb);
                } else if let Some((x0, y0, x1, y1)) = crate::entity_bbox_rotated_indexed(
                    doc,
                    e,
                    &blk_bboxes,
                    None,
                    if do_rot { cos_a } else { 1.0 },
                    if do_rot { sin_a } else { 0.0 },
                    do_rot,
                ) {
                    insert_outer_bboxes.insert(handle.clone(), [x0, y0, x1, y1]);
                }
                for att in &ins.attributes {
                    let att_ly =
                        cad_kernel::effective_child_layer(&att.common.layer, &ins.common.layer, 1);
                    let att_vis = !att.flags.invisible
                        && !att.common.invisible
                        && layer_states
                            .get(&att_ly.to_ascii_lowercase())
                            .map(|ls| ls.visible)
                            .unwrap_or(true);
                    if att_vis {
                        let txt = decode_ctx.extract_attrib_text(doc, att, "").trim().to_string();
                        if !txt.is_empty() {
                            let h = att.height.abs().max(min_text_h);
                            let [ax, ay] = crate::wcs_view::attrib_anchor_wcs_2d(att);
                            texts.push(TextEntry {
                                handle: format!("{:X}", att.common.handle.value()),
                                approx_width: text_approx_width(&txt, h),
                                text: txt,
                                xy: xf(ax, ay),
                                height: h,
                            });
                        }
                    }
                }
            }
            EntityType::Solid(so) => {
                let raw_pts = crate::wcs_view::solid_corners_wcs(so);
                let pts = [
                    xf(raw_pts[0][0], raw_pts[0][1]),
                    xf(raw_pts[1][0], raw_pts[1][1]),
                    xf(raw_pts[2][0], raw_pts[2][1]),
                    xf(raw_pts[3][0], raw_pts[3][1]),
                ];
                if let Some((tip, base_mid, length)) =
                    detect_solid_arrowhead(pts, geom_eps, coinc_tol)
                {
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
                    let h = t.height.abs().max(min_text_h);
                    let [tx, ty] = crate::wcs_view::text_insertion_wcs(t);
                    texts.push(TextEntry {
                        handle,
                        approx_width: text_approx_width(&txt, h),
                        text: txt,
                        xy: xf(tx, ty),
                        height: h,
                    });
                }
            }
            EntityType::MText(m) => {
                let txt = decode_ctx.strip_mtext(&m.value, "").trim().to_string();
                if !txt.is_empty() {
                    let h = m.height.abs().max(min_text_h);
                    let [mx, my] = crate::wcs_view::mtext_anchor_wcs(m);
                    texts.push(TextEntry {
                        handle,
                        approx_width: text_approx_width(&txt, h),
                        text: txt,
                        xy: xf(mx, my),
                        height: h,
                    });
                }
            }
            EntityType::Leader(ld) => {
                let pts: Vec<[f64; 2]> = crate::wcs_view::leader_vertices_wcs(ld)
                    .into_iter()
                    .map(|[vx, vy]| xf(vx, vy))
                    .collect();
                if pts.len() >= 2 {
                    native_leaders.push((handle, pts));
                }
            }
            EntityType::MultiLeader(ml) => {
                if let Some(ex) = crate::entity_geom::leader::extract_multileader(
                    ml,
                    &decode_ctx,
                    1.0,
                    |x, y| {
                        let p = xf(x, y);
                        (p[0], p[1])
                    },
                ) {
                    let txt = ex.text.trim().to_string();
                    let txy = ex.geom.content_at.unwrap_or_else(|| {
                        ex.points.last().copied().unwrap_or([0.0, 0.0])
                    });
                    let mut tips: Vec<[f64; 2]> =
                        ex.geom.arrowheads.iter().map(|a| a.tip).collect();
                    if tips.is_empty() {
                        tips.push(ex.points.first().copied().unwrap_or(txy));
                    }
                    native_mleaders.push((handle, txt, txy, tips));
                }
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

    let find_nearest_target = |tip: [f64; 2],
                               text_xy: Option<[f64; 2]>,
                               max_r: f64,
                               exclude: &HashSet<&str>| {
        let env = AABB::from_corners([tip[0] - max_r, tip[1] - max_r], [tip[0] + max_r, tip[1] + max_r]);
        let mut best: Option<(bool, f64, &TargetPrimitive)> = None;
        for node in target_tree.locate_in_envelope_intersecting(env) {
            let tp = &targets[node.data];
            if exclude.contains(tp.handle.as_str()) {
                continue;
            }
            let d = tp.shape.dist_to(tip);
            if d <= max_r {
                // Deprioritize any INSERT whose outer bbox encloses BOTH text_xy and arrow_tip_xy
                let enclosing_insert = if let (Some(txy), Some(&ibb)) =
                    (text_xy, insert_outer_bboxes.get(&tp.handle))
                {
                    pt_inside_bbox(tip, ibb, col_tol) && pt_inside_bbox(txy, ibb, col_tol)
                } else {
                    false
                };
                let replace = match best {
                    None => true,
                    Some((b_enc, bd, btp)) => {
                        if enclosing_insert != b_enc {
                            !enclosing_insert
                        } else {
                            d + coinc_tol < bd
                                || ((d - bd).abs() <= coinc_tol && tp.handle < btp.handle)
                        }
                    }
                };
                if replace {
                    best = Some((enclosing_insert, d, tp));
                }
            }
        }
        best.map(|(_, d, tp)| (d, tp))
    };

    let mut out: Vec<AnnotationAttribution> = Vec::new();
    let mut attributed_texts: HashSet<String> = HashSet::new();

    // 1. Native MULTILEADER attributions
    for (handle, txt, txy, tips) in &native_mleaders {
        let mut ex: HashSet<&str> = HashSet::new();
        ex.insert(handle.as_str());
        for &tip in tips {
            let best = find_nearest_target(tip, Some(*txy), geom_search_r, &ex);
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
        let best = find_nearest_target(tip, chosen_text.map(|t| t.xy), geom_search_r, &ex);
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
        let endpoint_snap_base = scale_ctx.median_text_h * 0.2;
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
                        // must be non-collinear (12..168 deg), compared via exact cosine bounds (0 `acos`).
                        const COS_12: f64 = 0.978_147_600_733_805_7; // cos(12°)
                        const COS_89: f64 = 0.017_452_406_437_283_51; // cos(89°)
                        const COS_10: f64 = 0.984_807_753_012_208; // cos(10°)
                        const COS_65: f64 = 0.422_618_261_740_699_44; // cos(65°)
                        const COS_15: f64 = 0.965_925_826_289_068_3; // cos(15°)
                        const COS_100: f64 = -0.173_648_177_666_930_33; // cos(100°)
                        let svx = (other_shelf_end[0] - elbow[0]) / slen;
                        let svy = (other_shelf_end[1] - elbow[1]) / slen;
                        let lvx = ldx / llen;
                        let lvy = ldy / llen;
                        let cos_ang = svx * lvx + svy * lvy;
                        if cos_ang.abs() > COS_12 {
                            continue;
                        }
                        let ang_deg = cos_ang.clamp(-1.0, 1.0).acos().to_degrees();

                        // Optional SOLID arrowhead refinement near `tip`.
                        let mut matched_solid: Option<&str> = None;
                        for sh in &solid_heads {
                            let max_r = (sh.length * 1.2).max(h * 1.5);
                            let max_r2 = max_r * max_r;
                            let dt2 = (sh.tip[0] - tip[0]).powi(2) + (sh.tip[1] - tip[1]).powi(2);
                            let dbm2 =
                                (sh.base_mid[0] - tip[0]).powi(2) + (sh.base_mid[1] - tip[1]).powi(2);
                            if dt2.min(dbm2) <= max_r2 {
                                tip = sh.tip;
                                matched_solid = Some(sh.handle.as_str());
                                break;
                            }
                        }

                        // Detect open 2-line '>' arrowhead barbs meeting at `tip` within `snap_tol`.
                        let mut barb_cands: Vec<(usize, f64, [f64; 2], [f64; 2], f64)> = Vec::new();
                        let tip_env = AABB::from_corners(
                            [tip[0] - snap_tol, tip[1] - snap_tol],
                            [tip[0] + snap_tol, tip[1] + snap_tol],
                        );
                        let back_dir = [-lvx, -lvy];
                        let max_barb_len = (0.55 * llen).min(5.0 * h);
                        for bnode in seg_tree.locate_in_envelope_intersecting(tip_env) {
                            let bi = bnode.data;
                            if bi == si || bi == li {
                                continue;
                            }
                            let bs = &stroke_segs[bi];
                            if bs.from_closed_poly || is_structural_or_border_layer(&bs.layer) {
                                continue;
                            }
                            let dba = (bs.a[0] - tip[0]).hypot(bs.a[1] - tip[1]);
                            let dbb = (bs.b[0] - tip[0]).hypot(bs.b[1] - tip[1]);
                            let (d_tip, far_pt) = if dba <= dbb {
                                (dba, bs.b)
                            } else {
                                (dbb, bs.a)
                            };
                            if d_tip > snap_tol {
                                continue;
                            }
                            let blen = (far_pt[0] - tip[0]).hypot(far_pt[1] - tip[1]);
                            if blen < geom_eps || blen > max_barb_len {
                                continue;
                            }
                            let bdir = [(far_pt[0] - tip[0]) / blen, (far_pt[1] - tip[1]) / blen];
                            let dot_back = bdir[0] * back_dir[0] + bdir[1] * back_dir[1];
                            if dot_back > COS_89 {
                                barb_cands.push((bi, blen, bdir, far_pt, dot_back));
                            }
                        }

                        // Collect confirmed barb indices:
                        // 1) individual barbs pointing backward within 10..65 deg of -leg_dir
                        // 2) symmetric 2-line '>' chevron pairs whose bisector points within 65 deg of -leg_dir
                        let mut barb_indices: HashSet<usize> = HashSet::new();
                        let mut has_symmetric_barbs = false;
                        for &(bi, _, _, _, dot_back) in &barb_cands {
                            if dot_back >= COS_65 && dot_back <= COS_10 {
                                barb_indices.insert(bi);
                            }
                        }
                        for a_idx in 0..barb_cands.len() {
                            let (bi1, len1, dir1, far1, _) = barb_cands[a_idx];
                            for &(bi2, len2, dir2, far2, _) in barb_cands.iter().skip(a_idx + 1) {
                                let len_ratio = len1.min(len2) / len1.max(len2).max(1e-9);
                                if len_ratio < 0.6 {
                                    continue;
                                }
                                let pair_dot = dir1[0] * dir2[0] + dir1[1] * dir2[1];
                                if !(COS_100..=COS_15).contains(&pair_dot) {
                                    continue;
                                }
                                let bx = dir1[0] + dir2[0];
                                let by = dir1[1] + dir2[1];
                                let bl = bx.hypot(by);
                                if bl <= 1e-6 {
                                    continue;
                                }
                                let bis_dot = (bx / bl) * back_dir[0] + (by / bl) * back_dir[1];
                                if bis_dot >= COS_65 {
                                    // Verify far ends aren't connected to unrelated long structural geometry
                                    let far_is_free_or_closed_tri = |far_p: [f64; 2], other_far: [f64; 2], self_i: usize| -> bool {
                                        let fenv = AABB::from_corners(
                                            [far_p[0] - snap_tol, far_p[1] - snap_tol],
                                            [far_p[0] + snap_tol, far_p[1] + snap_tol],
                                        );
                                        for fnode in seg_tree.locate_in_envelope_intersecting(fenv) {
                                            let fi = fnode.data;
                                            if fi == self_i || fi == si || fi == li {
                                                continue;
                                            }
                                            let fs = &stroke_segs[fi];
                                            let dfa = (fs.a[0] - far_p[0]).hypot(fs.a[1] - far_p[1]);
                                            let dfb = (fs.b[0] - far_p[0]).hypot(fs.b[1] - far_p[1]);
                                            if dfa.min(dfb) <= snap_tol {
                                                let other_end = if dfa <= dfb { fs.b } else { fs.a };
                                                // Allow a closing triangle bar connecting far1 <-> far2
                                                if (other_end[0] - other_far[0]).hypot(other_end[1] - other_far[1]) > snap_tol * 1.5 {
                                                    return false;
                                                }
                                            }
                                        }
                                        true
                                    };
                                    if far_is_free_or_closed_tri(far1, far2, bi1)
                                        && far_is_free_or_closed_tri(far2, far1, bi2)
                                    {
                                        barb_indices.insert(bi1);
                                        barb_indices.insert(bi2);
                                        has_symmetric_barbs = true;
                                    }
                                }
                            }
                        }

                        // Eliminate 90-deg wall/table corner false hand_drawn_arrows:
                        // require EITHER an explicit arrowhead at tip (SOLID or >=2 symmetric open barbs)
                        // OR strict annotation-leader criteria:
                        //   - shelf near-horizontal <= 12 deg
                        //   - bend angle distinctly oblique 105..168 deg (rejecting 82..98 deg orthogonal corners)
                        //   - neither shelf nor leg on WALL*/AXIS*/BORDER* layers
                        //   - neither continuing past the elbow as a closed room/table box corner
                        let has_explicit_arrowhead = matched_solid.is_some() || has_symmetric_barbs;
                        if !has_explicit_arrowhead {
                            let shelf_near_horiz = sdy.abs() <= slen * 12.0_f64.to_radians().sin();
                            let oblique_bend = (105.0..=168.0).contains(&ang_deg);
                            let structural_layer = is_structural_or_border_layer(&shelf.layer)
                                || is_structural_or_border_layer(&leg.layer);
                            if !shelf_near_horiz || !oblique_bend || structural_layer {
                                continue;
                            }
                            // Shelf free tail must not connect to box/table walls
                            if other_end_neighbors > 0 {
                                continue;
                            }
                            // Elbow must not have other segments continuing past it (T/X/table junction)
                            let elbow_extra_neighbors = seg_tree
                                .locate_in_envelope_intersecting(elbow_env)
                                .filter(|n| {
                                    let ni = n.data;
                                    if ni == si || ni == li || barb_indices.contains(&ni) {
                                        return false;
                                    }
                                    let nb = &stroke_segs[ni];
                                    dist_pt_seg(elbow, nb.a, nb.b) <= snap_tol
                                })
                                .count();
                            if elbow_extra_neighbors > 0 {
                                continue;
                            }
                        }

                        // Exclude the shelf, leg, matched solid head, and open '>' barbs from target search.
                        let mut ex: HashSet<&str> = HashSet::new();
                        ex.insert(shelf.handle.as_str());
                        ex.insert(leg.handle.as_str());
                        ex.insert(te.handle.as_str());
                        if let Some(sh_h) = matched_solid {
                            ex.insert(sh_h);
                        }
                        for &bi in &barb_indices {
                            ex.insert(stroke_segs[bi].handle.as_str());
                        }

                        // Hand-drawn arrow tip should touch or nearly touch the target entity.
                        let tip_tol = if has_explicit_arrowhead {
                            (h * 3.0).max(geom_search_r * 0.25)
                        } else {
                            (h * 1.8).max(scale_ctx.default_gap_tol() * 5.0)
                        };
                        let Some((target_dist, target_prim)) =
                            find_nearest_target(tip, Some(te.xy), tip_tol, &ex)
                        else {
                            continue;
                        };

                        // Avoid mistaking a closed box's two adjacent edges pointing at another box edge
                        // when the shelf's free end is also connected AND target_dist > 0.5*h.
                        if other_end_neighbors > 0 && !has_explicit_arrowhead && target_dist > h * 0.5 {
                            continue;
                        }

                        let bonus = if has_explicit_arrowhead { -h * 0.5 } else { 0.0 };
                        // Prefer acute/obtuse angled leaders (not 90-deg box corners unless explicit head)
                        let ortho_pen = if (ang_deg - 90.0).abs() < 8.0 && !has_explicit_arrowhead {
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
            (item.arrow_tip_xy[0] / (scale_ctx.median_text_h * 0.04)).round() as i64,
            (item.arrow_tip_xy[1] / (scale_ctx.median_text_h * 0.04)).round() as i64,
        );
        if seen.insert(key) {
            deduped.push(item);
        }
    }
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

    #[test]
    fn test_enclosing_insert_boundary_open_barbs_and_wall_corner_rejection() {
        let mut doc = CadDocument::new();

        // Enclosing A1_BORDER block [0..841] x [0..594]
        let mut br = acadrust::tables::BlockRecord::new("A1_BORDER");
        let mut bpoly = LwPolyline::new();
        bpoly.is_closed = true;
        for (x, y) in [(0.0, 0.0), (841.0, 0.0), (841.0, 594.0), (0.0, 594.0)] {
            bpoly.vertices.push(LwVertex::new(Vector2::new(x, y)));
        }
        let bpoly_h = doc.add_entity(EntityType::LwPolyline(bpoly)).unwrap();
        // Move bpoly out of ModelSpace into the A1_BORDER block record
        if let Some(ms) = doc.block_records.get_mut("*Model_Space") {
            ms.entity_handles.retain(|&h| h != bpoly_h);
        }
        br.entity_handles.push(bpoly_h);
        doc.block_records.add(br).unwrap();
        let ins = acadrust::entities::Insert::new("A1_BORDER", Vector3::new(0.0, 0.0, 0.0));
        let ins_h = doc.add_entity(EntityType::Insert(ins)).unwrap();
        let ins_hex = format!("{:X}", ins_h.value());

        // PART polyline [100..180] x [100..150]
        let mut part = LwPolyline::new();
        part.common.layer = "PART".to_string();
        part.is_closed = true;
        for (x, y) in [(100.0, 100.0), (180.0, 100.0), (180.0, 150.0), (100.0, 150.0)] {
            part.vertices.push(LwVertex::new(Vector2::new(x, y)));
        }
        let part_h = doc.add_entity(EntityType::LwPolyline(part)).unwrap();
        let part_hex = format!("{:X}", part_h.value());

        // Hand-drawn arrow with open 2-line '>' barbs meeting at (180, 125)
        doc.add_entity(EntityType::Line(Line::from_coords(205.0, 140.0, 0.0, 192.0, 140.0, 0.0))).unwrap();
        doc.add_entity(EntityType::Line(Line::from_coords(192.0, 140.0, 0.0, 180.0, 125.0, 0.0))).unwrap();
        let b1_h = doc.add_entity(EntityType::Line(Line::from_coords(180.0, 125.0, 0.0, 183.0, 127.0, 0.0))).unwrap();
        let b2_h = doc.add_entity(EntityType::Line(Line::from_coords(180.0, 125.0, 0.0, 183.0, 123.0, 0.0))).unwrap();
        let b1_hex = format!("{:X}", b1_h.value());
        let b2_hex = format!("{:X}", b2_h.value());
        doc.add_entity(EntityType::Text(
            Text::with_value("淬火HRC45".to_string(), Vector3::new(193.0, 141.5, 0.0))
                .with_height(3.0),
        ))
        .unwrap();

        // 90-deg wall corner on layer "Walls" near text "101" — must NOT trigger false hand_drawn_arrow
        let mut w1 = Line::from_coords(400.0, 300.0, 0.0, 420.0, 300.0, 0.0);
        w1.common.layer = "Walls".to_string();
        let mut w2 = Line::from_coords(400.0, 300.0, 0.0, 400.0, 280.0, 0.0);
        w2.common.layer = "Walls".to_string();
        let mut w3 = Line::from_coords(400.0, 280.0, 0.0, 420.0, 280.0, 0.0);
        w3.common.layer = "Walls".to_string();
        doc.add_entity(EntityType::Line(w1)).unwrap();
        doc.add_entity(EntityType::Line(w2)).unwrap();
        doc.add_entity(EntityType::Line(w3)).unwrap();
        doc.add_entity(EntityType::Text(
            Text::with_value("101".to_string(), Vector3::new(404.0, 301.5, 0.0))
                .with_height(3.0),
        ))
        .unwrap();

        let attrs = extract_arrow_attributions_from_doc(&doc, "bomb_d3.dxf", "Model", false).unwrap();
        let hand = attrs
            .iter()
            .find(|a| a.source == "hand_drawn_arrow" && a.text == "淬火HRC45")
            .expect("expected hand_drawn_arrow for 淬火HRC45");
        assert_eq!(hand.points_to_handle.as_deref(), Some(part_hex.as_str()));
        assert_ne!(hand.points_to_handle.as_deref(), Some(ins_hex.as_str()));
        assert_ne!(hand.points_to_handle.as_deref(), Some(b1_hex.as_str()));
        assert_ne!(hand.points_to_handle.as_deref(), Some(b2_hex.as_str()));
        assert!(
            !attrs.iter().any(|a| a.source == "hand_drawn_arrow" && a.text == "101"),
            "90-deg Walls corner must not produce false hand_drawn_arrow: {:?}",
            attrs
        );
    }
}
