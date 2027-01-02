use acadrust::entities::{TextHorizontalAlignment, TextVerticalAlignment};
use acadrust::{CadDocument, EntityType, Handle};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};

use crate::doc_loader::{rot_xy, ProbeInfo};
use crate::geometry_core::{round_bbox4_like_inspect, BBoxDict, LayoutSummary, TextItem};
use crate::text_decode::resolve_style_wf_h;
use crate::{
    advanced_tables, build_layer_states, fidelity_ext, tiles, LayerState, MAX_BLOCK_DEPTH,
};

#[derive(Serialize, Clone, Default)]
pub struct DimBoundTarget {
    pub anchor: &'static str,
    pub handle: String,
    pub etype: String,
    pub layer: String,
    pub match_kind: &'static str,
    pub dist: f64,
}

#[derive(Serialize, Clone, Default)]
pub struct DimItem {
    pub x: f64,
    pub y: f64,
    pub shown: String,
    #[serde(rename = "override")]
    pub override_txt: String,
    pub measured_cad: Option<f64>,
    pub layer: String,
    pub aci: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dim_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defpoint1: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defpoint2: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dim_line_point: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub angle_deg: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dimlfac: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dim_scale_linear: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bound_targets: Vec<DimBoundTarget>,
}

pub(crate) enum GeomAnchorShape {
    Point([f64; 2], &'static str),
    Segment([f64; 2], [f64; 2]),
}

pub(crate) struct GeomAnchorEntry {
    pub(crate) handle: String,
    pub(crate) etype: &'static str,
    pub(crate) layer: String,
    pub(crate) shape: GeomAnchorShape,
}

pub use cad_scene_ir::scale_metrics::*;

pub(crate) fn build_dim_item_rs(
    doc: &CadDocument,
    d: &acadrust::entities::Dimension,
    parent_mat: cad_kernel::KernelMat2D,
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
    ly: String,
    aci: u16,
    handle: Option<String>,
) -> Option<DimItem> {
    let eff = effective_dim(doc, d, dimension_insert_scale(d, &parent_mat));
    let ov = eff.override_raw.clone();
    let meas = eff.measured_cad;
    let meas_opt = if meas.is_finite() {
        Some(round_sig12(meas))
    } else {
        None
    };
    let shown = eff.shown_text;
    if shown.is_empty() {
        return None;
    }

    let xform_pt = |vx: f64, vy: f64| -> Option<[f64; 2]> {
        if !vx.is_finite() || !vy.is_finite() {
            return None;
        }
        let (wx, wy) = parent_mat.apply(vx, vy);
        let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
        if rx.is_finite() && ry.is_finite() {
            Some([round_sig12(rx), round_sig12(ry)])
        } else {
            None
        }
    };
    let xform_dir = |dx: f64, dy: f64| -> Option<[f64; 2]> {
        let (wx, wy) = parent_mat.apply_vec(dx, dy);
        let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
        let len = rx.hypot(ry);
        if len.is_finite() && len > 1e-12 {
            let ux = rx / len;
            let uy = ry / len;
            Some([
                (ux * 1_000_000.0).round() / 1_000_000.0,
                (uy * 1_000_000.0).round() / 1_000_000.0,
            ])
        } else {
            None
        }
    };

    let geom = crate::entity_geom::dimension::extract_dimension_geometry(
        doc,
        d,
        meas,
        Some(ov.clone()),
        false,
        xform_pt,
        xform_dir,
    );
    let mp = geom.text_middle_point?;
    Some(DimItem {
        x: round_sig12(mp[0]),
        y: round_sig12(mp[1]),
        shown,
        override_txt: ov,
        measured_cad: meas_opt,
        layer: ly,
        aci,
        handle,
        dim_type: Some(geom.dimension_type.to_string()),
        defpoint1: geom.defpoint1,
        defpoint2: geom.defpoint2,
        dim_line_point: geom.dim_line_point,
        direction: geom.direction,
        angle_deg: geom.angle_deg,
        dimlfac: geom.dimlfac,
        dim_scale_linear: geom.dimlfac,
        bound_targets: Vec::new(),
    })
}

pub(crate) fn push_geom_anchors_for_entity(
    e: &EntityType,
    handle: &str,
    layer: &str,
    mat: cad_kernel::KernelMat2D,
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
    out: &mut Vec<GeomAnchorEntry>,
) {
    const MAX_GEOM_ANCHORS: usize = 80_000;
    if out.len() >= MAX_GEOM_ANCHORS {
        return;
    }
    let xf = |x: f64, y: f64| -> Option<[f64; 2]> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let (wx, wy) = mat.apply(x, y);
        let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
        (rx.is_finite() && ry.is_finite()).then_some([rx, ry])
    };
    let mut push_poly_pts = |etype: &'static str, pts: &[[f64; 2]], closed: bool| {
        if pts.is_empty() || out.len() >= MAX_GEOM_ANCHORS {
            return;
        }
        for p in pts {
            if out.len() >= MAX_GEOM_ANCHORS {
                return;
            }
            out.push(GeomAnchorEntry {
                handle: handle.to_string(),
                etype,
                layer: layer.to_string(),
                shape: GeomAnchorShape::Point(*p, "vertex"),
            });
        }
        let seg_n = if closed && pts.len() > 2 {
            pts.len()
        } else {
            pts.len().saturating_sub(1)
        };
        for i in 0..seg_n {
            if out.len() >= MAX_GEOM_ANCHORS {
                return;
            }
            let a = pts[i];
            let b = pts[(i + 1) % pts.len()];
            out.push(GeomAnchorEntry {
                handle: handle.to_string(),
                etype,
                layer: layer.to_string(),
                shape: GeomAnchorShape::Segment(a, b),
            });
        }
    };
    match e {
        EntityType::Line(ln) => {
            if let (Some(a), Some(b)) = (xf(ln.start.x, ln.start.y), xf(ln.end.x, ln.end.y)) {
                push_poly_pts("LINE", &[a, b], false);
            }
        }
        EntityType::LwPolyline(lp) => {
            let pts: Vec<[f64; 2]> = lp
                .vertices
                .iter()
                .filter_map(|v| {
                    let (ox, oy) = cad_kernel::ocs_to_wcs_2d(
                        lp.normal,
                        v.location.x,
                        v.location.y,
                        lp.elevation,
                    );
                    xf(ox, oy)
                })
                .collect();
            push_poly_pts("LWPOLYLINE", &pts, lp.is_closed);
        }
        EntityType::Polyline2D(p2) => {
            let pts: Vec<[f64; 2]> = cad_kernel::entity_geom::polyline::polyline2d_curve(p2)
                .iter()
                .filter_map(|v| {
                    let (ox, oy) = cad_kernel::ocs_to_wcs_2d(
                        p2.normal,
                        v.location.x,
                        v.location.y,
                        p2.elevation,
                    );
                    xf(ox, oy)
                })
                .collect();
            push_poly_pts("POLYLINE", &pts, p2.flags.is_closed());
        }
        EntityType::Circle(c) => {
            let (ox, oy) = cad_kernel::ocs_to_wcs_2d(c.normal, c.center.x, c.center.y, c.center.z);
            if let Some(cp) = xf(ox, oy) {
                out.push(GeomAnchorEntry {
                    handle: handle.to_string(),
                    etype: "CIRCLE",
                    layer: layer.to_string(),
                    shape: GeomAnchorShape::Point(cp, "center"),
                });
            }
        }
        EntityType::Arc(a) => {
            let (ox, oy) = cad_kernel::ocs_to_wcs_2d(a.normal, a.center.x, a.center.y, a.center.z);
            if let Some(cp) = xf(ox, oy) {
                out.push(GeomAnchorEntry {
                    handle: handle.to_string(),
                    etype: "ARC",
                    layer: layer.to_string(),
                    shape: GeomAnchorShape::Point(cp, "center"),
                });
            }
            for ang in [a.start_angle, a.end_angle] {
                if out.len() >= MAX_GEOM_ANCHORS {
                    break;
                }
                let (epx, epy) = cad_kernel::ocs_to_wcs_2d(
                    a.normal,
                    a.center.x + a.radius * ang.cos(),
                    a.center.y + a.radius * ang.sin(),
                    a.center.z,
                );
                if let Some(ep) = xf(epx, epy) {
                    out.push(GeomAnchorEntry {
                        handle: handle.to_string(),
                        etype: "ARC",
                        layer: layer.to_string(),
                        shape: GeomAnchorShape::Point(ep, "vertex"),
                    });
                }
            }
        }
        _ => {}
    }
}

pub(crate) fn point_to_segment_dist(px: f64, py: f64, a: [f64; 2], b: [f64; 2]) -> f64 {
    crate::dist_pt_seg([px, py], a, b)
}

pub(crate) fn bind_dim_targets_rs(
    dims: &mut [DimItem],
    anchors: &[GeomAnchorEntry],
    texts: &[TextItem],
    bbox: Option<&BBoxDict>,
) {
    use rstar::primitives::GeomWithData;
    use rstar::{RTree, AABB};
    if dims.is_empty() || anchors.is_empty() {
        return;
    }
    let (mut sw, mut sh) = bbox.map(|b| (b.width, b.height)).unwrap_or((1.0, 1.0));
    let hs: Vec<f64> = texts.iter().map(|t| t.height.abs()).collect();
    let base_ctx = cad_kernel::ScaleContext::new(sw, sh, &hs, 0, None);
    let mut spans: Vec<f64> = dims
        .iter()
        .filter_map(|d| d.measured_cad)
        .filter(|v| v.is_finite() && *v > 0.0)
        .collect();
    let p90_span = if spans.is_empty() {
        0.0
    } else {
        spans.sort_by(f64::total_cmp);
        spans[(spans.len() * 9 / 10).min(spans.len() - 1)]
    };
    let text_synthesized = p90_span > 0.0
        && base_ctx.sheet_diag > p90_span * 50.0
        && (base_ctx.median_text_h - base_ctx.sheet_diag * 0.004).abs()
            <= base_ctx.sheet_diag * 1e-9;
    let text_cap = if text_synthesized {
        0.0
    } else {
        base_ctx.median_text_h * 500.0
    };
    let feature_diag_cap = text_cap.max(p90_span * 12.0);
    if feature_diag_cap.is_finite()
        && feature_diag_cap > 0.0
        && feature_diag_cap < base_ctx.sheet_diag
    {
        let ratio = feature_diag_cap / base_ctx.sheet_diag;
        sw *= ratio;
        sh *= ratio;
    }
    let sctx = cad_kernel::ScaleContext::new(sw, sh, &hs, 0, None);
    let snap_tol = sctx.snap_tol().max(sctx.median_text_h * 0.25);

    let items: Vec<GeomWithData<rstar::primitives::Rectangle<[f64; 2]>, usize>> = anchors
        .iter()
        .enumerate()
        .map(|(i, a)| {
            let (x0, y0, x1, y1) = match a.shape {
                GeomAnchorShape::Point(p, _) => (p[0], p[1], p[0], p[1]),
                GeomAnchorShape::Segment(p0, p1) => (
                    p0[0].min(p1[0]),
                    p0[1].min(p1[1]),
                    p0[0].max(p1[0]),
                    p0[1].max(p1[1]),
                ),
            };
            GeomWithData::new(
                rstar::primitives::Rectangle::from_corners([x0, y0], [x1, y1]),
                i,
            )
        })
        .collect();
    let tree = RTree::bulk_load(items);

    for d in dims.iter_mut() {
        let mut out: Vec<DimBoundTarget> = Vec::new();
        for (anchor_name, pt_opt) in [("defpoint1", d.defpoint1), ("defpoint2", d.defpoint2)] {
            let Some([px, py]) = pt_opt else {
                continue;
            };
            let env = AABB::from_corners([px - snap_tol, py - snap_tol], [px + snap_tol, py + snap_tol]);
            let mut hits: Vec<(u8, f64, &GeomAnchorEntry, &'static str)> = Vec::new();
            for item in tree.locate_in_envelope_intersecting(env) {
                let ent = &anchors[item.data];
                let (dist, kind, rank) = match ent.shape {
                    GeomAnchorShape::Point(p, k) => ((px - p[0]).hypot(py - p[1]), k, 0u8),
                    GeomAnchorShape::Segment(a, b) => (point_to_segment_dist(px, py, a, b), "edge", 1u8),
                };
                if dist <= snap_tol {
                    hits.push((rank, dist, ent, kind));
                }
            }
            hits.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
            let mut seen_h: HashSet<String> = HashSet::new();
            for (_, dist, ent, kind) in hits {
                if !seen_h.insert(ent.handle.clone()) {
                    continue;
                }
                out.push(DimBoundTarget {
                    anchor: anchor_name,
                    handle: ent.handle.clone(),
                    etype: ent.etype.to_string(),
                    layer: ent.layer.clone(),
                    match_kind: kind,
                    dist: (dist * 10_000.0).round() / 10_000.0,
                });
                if seen_h.len() >= 2 {
                    break;
                }
            }
        }
        d.bound_targets = out;
    }
}

#[derive(Serialize, Clone)]
pub struct NativeTableItem {
    pub source: &'static str,
    pub layer: String,
    pub table_title: Option<String>,
    pub bbox: [f64; 4],
    pub row_count: usize,
    pub col_count: usize,
    pub cell_count: usize,
    pub rows: Vec<String>,
    pub grid: Vec<Vec<String>>,
    pub cells: Vec<GridCellItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
}

#[derive(Serialize, Clone)]
pub struct DesignNoteBlock {
    pub header: String,
    pub bbox: [f64; 4],
    pub line_count: usize,
    pub lines: Vec<String>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
pub struct TitleCandidate {
    pub text: String,
    pub cell: [usize; 2],
    pub score: f64,
    pub reasons: Vec<String>,
}


#[derive(Serialize, Clone, Debug)]
pub struct OtherLayoutHint {
    pub name: String,
    /// Exact DXF tab name, present only when `name` (decoded) differs from it or `hint`
    /// does not spell it out (selector-named tab or manual-quoting placeholder).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_name: Option<String>,
    pub entities: usize,
    pub texts: usize,
    pub direct_native_tables: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drawing_title: Option<String>,
    pub hint: String,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct RejectedTitleField {
    pub field: String,
    pub value: String,
    pub reason: &'static str,
}

#[derive(Serialize, Clone)]
pub struct TitleBlockInfo {
    // An attributed INSERT may include the entire sheet border. Keep its
    // text footprint separate from the public geometry used for framing.
    #[serde(skip)]
    pub(crate) attribute_bbox: Option<[f64; 4]>,
    pub source: &'static str,
    pub bbox: [f64; 4],
    pub company: Option<String>,
    pub project: Option<String>,
    pub drawing_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drawing_title_candidate: Option<TitleCandidate>,
    pub drawing_no: Option<String>,
    pub scale: Option<String>,
    pub date: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    pub fields: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields_rejected: Vec<RejectedTitleField>,
    pub raw_rows: Vec<String>,
    #[serde(default)]
    pub title_block_raw_cells: Vec<(String, String)>,
    #[serde(default)]
    pub grid: Vec<Vec<String>>,
}

impl TitleBlockInfo {
    pub(crate) fn text_bbox(&self) -> [f64; 4] {
        self.attribute_bbox.unwrap_or(self.bbox)
    }
}

#[derive(Serialize, Clone)]
pub struct VerticalLabelItem {
    pub text: String,
    pub x: f64,
    pub y: f64,
    pub bbox: [f64; 4],
    pub char_count: usize,
    pub layer: String,
}

#[derive(Serialize, Clone)]
pub struct CalloutClusterItem {
    /// Combined top-to-bottom callout text joined with spaces (e.g. "7#Station (630KVA)")
    pub text: String,
    /// Individual stacked lines ordered top-to-bottom
    pub lines: Vec<String>,
    /// Visual center of the stacked callout
    pub x: f64,
    pub y: f64,
    /// Tight world bounding box [xmin, ymin, xmax, ymax]
    pub bbox: [f64; 4],
    /// Entity handles of constituent text items (when available)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handles: Vec<String>,
    /// Distinct layers involved across the stacked lines
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layers: Vec<String>,
    /// True when a horizontal leader/landing bar separates or anchors the stacked lines
    pub has_leader_bar: bool,
}

#[derive(Serialize, Clone)]
pub struct TextRowItem {
    pub y: f64,
    pub x_min: f64,
    pub x_max: f64,
    pub line: String,
}

#[derive(Serialize, Clone)]
pub struct GridCellItem {
    pub r0: usize,
    pub c0: usize,
    pub rowspan: usize,
    pub colspan: usize,
    pub text: String,
    #[serde(skip_serializing)]
    pub area_ratio: f64,
}

#[derive(Serialize, Clone)]
pub struct GridTableItem {
    pub source: &'static str,
    pub table_title: Option<String>,
    pub bbox: [f64; 4],
    pub row_count: usize,
    pub col_count: usize,
    pub cell_count: usize,
    pub rows: Vec<String>,
    pub grid: Vec<Vec<String>>,
    pub cells: Vec<GridCellItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub angle_deg: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table_style: Option<&'static str>,
}

/// Canonical CAD text width estimator re-exported from `cad_kernel::mtext` (`#46`).
pub(crate) use cad_kernel::mtext::estimate_cad_text_width;

pub(crate) fn text_entity_visual_center_ocs(
    t: &acadrust::entities::Text,
    txt: &str,
    text_styles: &HashMap<String, (f64, f64)>,
) -> (f64, f64) {
    let (eff_wf, h) = resolve_style_wf_h(text_styles, &t.style, Some(t.width_factor), t.height, 0.88);
    let v_align_default = match t.vertical_alignment {
        TextVerticalAlignment::Top => 1.0,
        TextVerticalAlignment::Middle => 0.5,
        _ => 0.0,
    };
    let (align_x, align_y, anchor, est_w) = match t.horizontal_alignment {
        TextHorizontalAlignment::Center => (
            0.5,
            v_align_default,
            t.alignment_point.unwrap_or(t.insertion_point),
            estimate_cad_text_width(txt, h, eff_wf),
        ),
        TextHorizontalAlignment::Middle => (
            0.5,
            0.5,
            t.alignment_point.unwrap_or(t.insertion_point),
            estimate_cad_text_width(txt, h, eff_wf),
        ),
        TextHorizontalAlignment::Right => (
            1.0,
            v_align_default,
            t.alignment_point.unwrap_or(t.insertion_point),
            estimate_cad_text_width(txt, h, eff_wf),
        ),
        TextHorizontalAlignment::Fit | TextHorizontalAlignment::Aligned => {
            let p0 = t.insertion_point;
            let p1 = t.alignment_point.unwrap_or(p0);
            let span = (p1.x - p0.x).hypot(p1.y - p0.y);
            let w = if span > h.abs() * 1e-3 {
                span
            } else {
                estimate_cad_text_width(txt, h, eff_wf)
            };
            (0.0, v_align_default, p0, w)
        }
        _ => {
            let pt = if matches!(
                t.vertical_alignment,
                TextVerticalAlignment::Top | TextVerticalAlignment::Middle
            ) {
                t.alignment_point.unwrap_or(t.insertion_point)
            } else {
                t.insertion_point
            };
            (0.0, v_align_default, pt, estimate_cad_text_width(txt, h, eff_wf))
        }
    };
    let dx = (0.5 - align_x) * est_w;
    let dy = (0.5 - align_y) * h;
    let cr = t.rotation.cos();
    let sr = t.rotation.sin();
    let ocs_cx = anchor.x + dx * cr - dy * sr;
    let ocs_cy = anchor.y + dx * sr + dy * cr;
    cad_kernel::ocs_to_wcs_2d(t.normal, ocs_cx, ocs_cy, anchor.z)
}

pub(crate) fn find_table_title_rs(texts: &[TextItem], bbox: [f64; 4], row_h: f64) -> Option<String> {
    let [tx0, ty0, tx1, ty1] = bbox;
    let tbl_sctx = cad_kernel::ScaleContext::from_span_and_text_h(tx1 - tx0, ty1 - ty0, row_h);
    let tw = (tx1 - tx0).max(tbl_sctx.geom_eps());
    let mid_x = 0.5 * (tx0 + tx1);
    let mut best: Option<(f64, String)> = None;
    for t in texts {
        if t.etype == "ACAD_TABLE_CELL" {
            continue;
        }
        let s = t.text.trim();
        if s.chars().count() < 2 || s.chars().count() > 60 {
            continue;
        }
        let max_gap = (row_h * 3.8)
            .max(t.height.abs() * 3.8)
            .max(row_h * 0.5)
            .max(tbl_sctx.collinear_tol());
        let dy = t.cy - ty1;
        if dy <= 0.0 || dy > max_gap {
            continue;
        }
        if t.cx < tx0 - tw * 0.1 || t.cx > tx1 + tw * 0.1 {
            continue;
        }
        let is_table_kw = crate::cad_protocol::tb_is_table_title_keyword(s);
        if !is_table_kw && (t.cx - mid_x).abs() > tw * 0.35 {
            continue;
        }
        // Score: prefer closer to top border, centered, and containing table keyword
        let center_pen = ((t.cx - mid_x).abs() / tw) * row_h;
        let kw_bonus = if is_table_kw { -row_h * 1.5 } else { 0.0 };
        let score = dy + center_pen + kw_bonus;
        if best.as_ref().map(|(bs, _)| score < *bs).unwrap_or(true) {
            best = Some((score, s.to_string()));
        }
    }
    best.map(|(_, s)| s)
}

/// An angular dimension shows an angle, not a length, so it never witnesses a
/// length scale. The subtype is the protocol fact; the degree glyph covers rows
/// whose subtype was not recovered.
pub(crate) fn is_angular_dim(d: &DimItem) -> bool {
    d.dim_type
        .as_deref()
        .is_some_and(|dt| dt.to_ascii_lowercase().contains("angular"))
        || d.shown.contains('°')
        || d.shown.to_ascii_lowercase().contains("%%d")
}

pub(crate) fn compute_calibrated_scale_from_dims(dims: &[DimItem]) -> Option<CalibratedScale> {
    let mut ratios = Vec::new();
    for d in dims {
        if is_angular_dim(d) {
            continue;
        }
        let ov = d.override_txt.trim();
        let is_explicit_override = !ov.is_empty() && !ov.contains("<>");
        if is_explicit_override {
            continue;
        }
        // Use protocol `DIMLFAC` directly — never reverse-engineer ratios from "first positive number"
        let f = d.dimlfac.unwrap_or(1.0);
        if f.is_finite() && f > 1e-6 && f < 1e7 {
            ratios.push(f);
        }
    }
    compute_calibrated_scale_from_ratios(&ratios)
}

/// Share document and rendering warnings across raster, PDF, and SVG outputs.
/// Unused SHX styles remain in the document inventory but need not degrade a render.
pub(crate) fn append_render_doc_degraded_reasons(
    reasons: &mut Vec<String>,
    doc: &CadDocument,
    probe: &ProbeInfo,
    xref_status: &[fidelity_ext::XrefStatusItem],
    shx_dir: Option<&str>,
    drawing_path: Option<&std::path::Path>,
    skipped: crate::rich_ir::BlockSkips,
) {
    append_doc_degraded_reasons(reasons, probe, xref_status);
    let mut push_unique = |tag: String| {
        if !reasons.iter().any(|r| r == &tag) {
            reasons.push(tag);
        }
    };
    let missing_xrefs = xref_status
        .iter()
        .filter(|x| !x.found && !x.blocked_by_sandbox)
        .count();
    if missing_xrefs > 0 {
        push_unique(DegradedReasonKind::MissingXrefs.format_with_count(missing_xrefs));
    }
    if probe.invalid_entities > 0 {
        let n = probe.invalid_entities;
        push_unique(DegradedReasonKind::InvalidCoordinates.format_with_count(n));
    }
    let degen_dropped = probe.degenerate_entities_dropped();
    if degen_dropped > 0 {
        push_unique(format!("degenerate_entities_dropped({degen_dropped})"));
    }
    if skipped.cycles > 0 {
        push_unique(format!("block_cycle_refs({})", skipped.cycles));
    }
    if skipped.depth > 0 {
        push_unique(format!("block_depth_truncated({})", skipped.depth));
    }
    if skipped.unresolved > 0 {
        push_unique(crate::DegradedReasonKind::UnresolvedBlockRefs.format_with_count(skipped.unresolved));
    }
    let shx_reg = crate::render::cached_shx_registry_for_drawing(
        shx_dir.filter(|s| !s.trim().is_empty()).map(std::path::Path::new),
        drawing_path,
    );
    let missing_shx = crate::shx_font::find_missing_render_shx_fonts_with_registry(doc, &shx_reg);
    if !missing_shx.is_empty() {
        push_unique(format!("missing_shx_fonts({})", missing_shx.len()));
    }
    let multi_stop_gradients = doc
        .entities()
        .filter(|e| {
            matches!(
                e,
                acadrust::EntityType::Hatch(h)
                    if h.gradient_color.enabled && h.gradient_color.colors.len() > 2
            )
        })
        .count();
    if multi_stop_gradients > 0 {
        push_unique(format!(
            "hatch_gradient_exceeds_2_colors({multi_stop_gradients}):reduce_to_2_stops_for_strict_cad_compatibility"
        ));
    }
}

/// Infer the owning layout name (`"Model"` or a PaperSpace layout) for a slice of layout entities.
///
/// Returns `None` when `ents` is empty or contains detached synthetic entities not registered in
/// any of `doc`'s layout block records (allowing callers to fall back to `SceneWalker` directly).
pub(crate) fn infer_layout_name_for_ents(
    doc: &CadDocument,
    ents: &[&EntityType],
) -> Option<String> {
    if ents.is_empty() {
        return None;
    }
    let layouts = crate::collect_layouts(doc);
    let sample_handles: Vec<Handle> = ents
        .iter()
        .map(|e| e.common().handle)
        .filter(|h| !h.is_null())
        .take(32)
        .collect();
    if !sample_handles.is_empty() {
        for (raw_name, br_h) in &layouts {
            if let Some(br) = doc.block_records.iter().find(|b| b.handle == *br_h) {
                if !br.entity_handles.is_empty()
                    && sample_handles.iter().any(|h| br.entity_handles.contains(h))
                {
                    return Some(raw_name.clone());
                }
            }
        }
    }
    for &e in ents.iter().take(32) {
        let oh = e.common().owner_handle;
        if !oh.is_null() {
            if let Some((raw_name, _)) = layouts.iter().find(|(_, br_h)| *br_h == oh) {
                return Some(raw_name.clone());
            }
        }
    }
    None
}

/// Emit straight 2D segments from a normalized `LINE`, `LWPOLYLINE`, or `POLYLINE` entity,
/// skipping wipeout-occluded entities and curved bulge arcs while preserving closing edges.
pub(crate) fn for_each_scene_straight_seg(
    ent: &crate::scene_ir::SceneEntity,
    max_poly_verts: Option<usize>,
    mut f: impl FnMut([f64; 2], [f64; 2]),
) {
    if ent.occluded_by_wipeout {
        return;
    }
    match ent.etype.as_str() {
        "LINE" => {
            for w in ent.points.windows(2) {
                f(w[0], w[1]);
            }
        }
        "LWPOLYLINE" | "POLYLINE" => {
            if let Some(ref segs) = ent.curve_segments {
                if max_poly_verts.is_some_and(|cap| segs.len() > cap) {
                    return;
                }
                for seg in segs.iter() {
                    match *seg {
                        crate::scene_ir::PolyCurveSeg::Line(a, b)
                        | crate::scene_ir::PolyCurveSeg::Shallow(_, [a, b]) => f(a, b),
                        crate::scene_ir::PolyCurveSeg::Arc(_) => {}
                    }
                }
            } else {
                let n = ent.points.len();
                if n < 2 || max_poly_verts.is_some_and(|cap| n > cap) {
                    return;
                }
                let count = if ent.closed { n } else { n - 1 };
                for i in 0..count {
                    f(ent.points[i], ent.points[(i + 1) % n]);
                }
            }
        }
        _ => {}
    }
}

/// Emit straight 2D segments from a raw `Line`, `LwPolyline`, or `Polyline2D` under an SE(3)
/// transform matrix (used by `SceneWalker` fallbacks for detached synthetic entity slices).
pub(crate) fn emit_entity_straight_segs(
    e: &EntityType,
    mat: &cad_kernel::transform::Mat4,
    bulge_tol: f64,
    max_poly_verts: Option<usize>,
    mut f: impl FnMut((f64, f64), (f64, f64)),
) {
    match e {
        EntityType::Line(ln) => {
            f(
                mat.apply_xyz_xy(ln.start.x, ln.start.y, ln.start.z),
                mat.apply_xyz_xy(ln.end.x, ln.end.y, ln.end.z),
            );
        }
        EntityType::LwPolyline(lp) => {
            let n = lp.vertices.len();
            if n >= 2 && max_poly_verts.is_none_or(|cap| n <= cap) {
                let count = if lp.is_closed { n } else { n - 1 };
                for i in 0..count {
                    let va = &lp.vertices[i];
                    let vb = &lp.vertices[(i + 1) % n];
                    if va.bulge.abs() <= bulge_tol {
                        f(
                            mat.apply_ocs_xy(lp.normal, va.location.x, va.location.y, lp.elevation),
                            mat.apply_ocs_xy(lp.normal, vb.location.x, vb.location.y, lp.elevation),
                        );
                    }
                }
            }
        }
        EntityType::Polyline2D(p2) => {
            let curve = cad_kernel::entity_geom::polyline::polyline2d_curve(p2);
            let n = curve.len();
            if n >= 2 && max_poly_verts.is_none_or(|cap| n <= cap) {
                let count = if p2.flags.is_closed() { n } else { n - 1 };
                for i in 0..count {
                    let va = &curve[i];
                    let vb = &curve[(i + 1) % n];
                    if va.bulge.abs() <= bulge_tol {
                        f(
                            mat.apply_ocs_xy(p2.normal, va.location.x, va.location.y, p2.elevation),
                            mat.apply_ocs_xy(p2.normal, vb.location.x, vb.location.y, p2.elevation),
                        );
                    }
                }
            }
        }
        _ => {}
    }
}

pub fn detect_unit_mismatch_for_doc(
    doc: &CadDocument,
    ents: &[&EntityType],
) -> Option<UnitMismatchWarning> {
    if let Some(layout_name) = infer_layout_name_for_ents(doc, ents) {
        if let Ok(scene) = crate::doc_loader::request_or_build_unrotated_scene(doc, &layout_name) {
            return detect_unit_mismatch_from_texts(
                doc.header.insertion_units,
                scene
                    .entities
                    .iter()
                    .filter(|e| !e.occluded_by_wipeout)
                    .filter_map(|e| e.text.as_deref())
                    .filter(|s| !s.is_empty()),
            );
        }
    }
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
    let layer_states = build_layer_states(doc);
    struct UnitTextSink<'d> {
        decode_ctx: &'d crate::decode_ctx::DocDecodeCtx,
        snippets: Vec<String>,
    }
    impl<'a> cad_kernel::expander::SceneSink<'a> for UnitTextSink<'_> {
        fn on_entity(
            &mut self,
            visit: &cad_kernel::expander::EntityVisit<'a, '_>,
        ) -> cad_kernel::WalkControl {
            if self.snippets.len() >= 2000 {
                return cad_kernel::WalkControl::Stop;
            }
            match visit.entity {
                EntityType::MText(m) => {
                    let s = self.decode_ctx.strip_mtext(&m.value, "");
                    if !s.is_empty() {
                        self.snippets.push(s);
                    }
                }
                EntityType::Text(t) => {
                    let s = self.decode_ctx.decode_text(&t.value, "");
                    if !s.is_empty() {
                        self.snippets.push(s);
                    }
                }
                EntityType::AttributeEntity(att) if !att.flags.invisible => {
                    let s = self.decode_ctx.decode_text(&att.value, "");
                    if !s.is_empty() {
                        self.snippets.push(s);
                    }
                }
                _ => {}
            }
            if self.snippets.len() >= 2000 {
                cad_kernel::WalkControl::Stop
            } else {
                cad_kernel::WalkControl::Continue
            }
        }

        fn on_insert_attrib(&mut self, visit: &cad_kernel::expander::AttribVisit<'a, '_>) {
            if self.snippets.len() >= 2000 {
                return;
            }
            let s = self.decode_ctx.decode_text(&visit.attrib.value, "");
            if !s.is_empty() {
                self.snippets.push(s);
            }
        }
    }
    let mut sink = UnitTextSink {
        decode_ctx: &decode_ctx,
        snippets: Vec::new(),
    };
    let mut walker = cad_kernel::expander::SceneWalker::new(cad_kernel::expander::WalkOptions {
        max_depth: MAX_BLOCK_DEPTH,
        max_entities: 200_000,
        track_paths: false,
        ..Default::default()
    });
    let mut hooks = cad_kernel::expander::DefaultWalkHooks;
    walker.walk_entities(
        doc,
        Handle::NULL,
        ents,
        &layer_states,
        cad_kernel::transform::Mat4::IDENTITY,
        "Model",
        &mut hooks,
        &mut sink,
    );
    detect_unit_mismatch_from_texts(
        doc.header.insertion_units,
        sink.snippets.iter().map(|s| s.as_str()),
    )
}


#[derive(Serialize, Clone)]
pub struct PaperLayoutSummary {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_block: Option<TitleBlockInfo>,
    pub design_notes_count: usize,
    pub grid_tables_count: usize,
    pub native_tables_count: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub native_table_titles: Vec<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub title_block_budget_capped: bool,
    /// Paper block walked for this summary. Decoded `name`s can collide (`Tab%%065` decodes
    /// to `TabA`), so joins back to a `LayoutSummary` use this handle, never `name`.
    #[serde(skip)]
    pub(crate) block_handle: Handle,
}

/// Compact R*Tree entity row: `(handle, dxftype, layer, aci, xmin, ymin, xmax, ymax)`.
/// Serializes as an 8-element JSON tuple to preserve wire compatibility with `--include-entities`.
#[derive(Debug, Clone, PartialEq)]
pub struct EntityRow {
    pub handle: String,
    pub dxftype: String,
    pub layer: String,
    pub aci: u16,
    pub xmin: f64,
    pub ymin: f64,
    pub xmax: f64,
    pub ymax: f64,
}

impl EntityRow {
    #[inline]
    pub fn from_bbox(
        handle: String,
        dxftype: String,
        layer: String,
        aci: u16,
        bbox: (f64, f64, f64, f64),
    ) -> Self {
        Self {
            handle,
            dxftype,
            layer,
            aci,
            xmin: bbox.0,
            ymin: bbox.1,
            xmax: bbox.2,
            ymax: bbox.3,
        }
    }
}

impl Serialize for EntityRow {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeTuple;
        let mut tup = serializer.serialize_tuple(8)?;
        tup.serialize_element(&self.handle)?;
        tup.serialize_element(&self.dxftype)?;
        tup.serialize_element(&self.layer)?;
        tup.serialize_element(&self.aci)?;
        tup.serialize_element(&self.xmin)?;
        tup.serialize_element(&self.ymin)?;
        tup.serialize_element(&self.xmax)?;
        tup.serialize_element(&self.ymax)?;
        tup.end()
    }
}

#[derive(Serialize, Clone)]
pub struct InspectOutput {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc_id: Option<String>,
    pub probe: ProbeInfo,
    pub active_layout: String,
    pub raw_layout: String,
    #[serde(default)]
    pub layout_selection_reason: String,
    pub ucs_deg: f64,
    pub visible_entities: usize,
    pub bbox: Option<BBoxDict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheet_bbox: Option<BBoxDict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extents_bbox: Option<BBoxDict>,
    #[serde(default)]
    pub bbox_outliers_excluded: usize,
    #[serde(default)]
    pub excluded_outlier_clusters: usize,
    pub layouts: Vec<LayoutSummary>,
    pub rich_other_layouts: Vec<LayoutSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub other_layouts: Vec<OtherLayoutHint>,
    pub entity_types: BTreeMap<String, usize>,
    pub layers_counts: BTreeMap<String, usize>,
    pub aci_counts: BTreeMap<u16, usize>,
    /// Visible top-level objects by the linetype they are drawn with, after ByLayer.
    #[serde(default)]
    pub linetype_counts: BTreeMap<String, usize>,
    pub texts: Vec<TextItem>,
    #[serde(skip_serializing)]
    pub text_rows: Vec<TextRowItem>,
    pub vertical_labels: Vec<VerticalLabelItem>,
    #[serde(default)]
    pub callout_clusters: Vec<CalloutClusterItem>,
    pub dims: Vec<DimItem>,
    pub native_tables: Vec<NativeTableItem>,
    pub grid_tables: Vec<GridTableItem>,
    #[serde(default)]
    pub grid_tables_total: usize,
    #[serde(default)]
    pub grid_tables_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grid_tables_skipped_reason: Option<String>,
    pub design_notes: Vec<DesignNoteBlock>,
    pub title_block: Option<TitleBlockInfo>,
    pub xrefs: Vec<String>,
    pub has_3d: BTreeMap<String, usize>,
    /// Deprecated compatibility field (kept for v10->v11 window); prefer `degraded` + `degraded_reasons`.
    pub needs_oda_fallback: bool,
    /// Deprecated compatibility field (kept for v10->v11 window); prefer `degraded_reasons`.
    pub oda_fallback_reason: Option<String>,
    #[serde(default)]
    pub degraded: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub degraded_reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub degraded_hints: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibrated_scale: Option<CalibratedScale>,
    pub warning_counts: BTreeMap<String, usize>,
    pub warning_samples: BTreeMap<String, Vec<String>>,
    /// Compact R*Tree entity rows (serialized as 8-element JSON arrays when `--include-entities` is set).
    #[serde(skip_serializing)]
    pub entity_rows_total: usize,
    #[serde(skip_serializing)]
    pub entity_rows: Vec<EntityRow>,
    pub geodata: Option<tiles::GeoDataInfo>,
    pub diagonal_headers: Vec<advanced_tables::DiagonalHeaderInfo>,
    pub stitched_tables: Vec<advanced_tables::StitchedTableItem>,
    pub ole_tables: Vec<advanced_tables::OleTableItem>,
    pub xref_status: Vec<fidelity_ext::XrefStatusItem>,
    #[serde(default)]
    pub missing_shx_fonts: Vec<String>,
    #[serde(default)]
    pub rebar_font_inferred_by_name: bool,
    #[serde(default)]
    pub undecodable_percent_codes: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_mismatch_warning: Option<UnitMismatchWarning>,
    #[serde(default)]
    pub depth_truncated_count: usize,
    #[serde(default)]
    pub cycle_refs_count: usize,
    #[serde(default)]
    pub stitched_tokens_total: usize,
    #[serde(default)]
    pub occluded_entities_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paper_layouts_summary: Vec<PaperLayoutSummary>,
    #[serde(default)]
    pub dynamic_fields: Vec<DynamicFieldItem>,
    /// Dominant sheet text rotation angle (radians) normalized internally during layout analysis.
    /// Zero for standard upright sheets; used by `batch_frames` to share canonical frame orientation.
    #[doc(hidden)]
    #[serde(skip_serializing)]
    pub layout_rot_rad: f64,
    #[doc(hidden)]
    #[serde(skip_serializing)]
    pub layout_canon_bbox: Option<BBoxDict>,
    #[doc(hidden)]
    #[serde(skip_serializing)]
    pub layout_canon_grid_bboxes: Vec<[f64; 4]>,
    #[doc(hidden)]
    #[serde(skip_serializing)]
    pub layout_canon_note_bboxes: Vec<[f64; 4]>,
    #[doc(hidden)]
    #[serde(skip_serializing)]
    pub layout_canon_tb_bbox: Option<[f64; 4]>,
}

#[derive(Debug, Serialize, Clone)]
pub struct BlockStatRow {
    pub block: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_block: Option<String>,
    pub count: usize,
    pub layers: Vec<String>,
    pub dynamic_count: usize,
    pub sample_attribs: Vec<BTreeMap<String, String>>,
}

#[derive(Debug, Serialize, Clone)]
pub struct LayerStatRow {
    pub layer: String,
    pub entity_count: usize,
    pub total_length: f64,
    pub closed_area: Option<f64>,
    #[serde(default)]
    pub area_certainty: crate::scene_ir::AreaCertainty,
    pub types: BTreeMap<String, usize>,
}

#[derive(Serialize, Clone)]
pub struct StatsOutput {
    pub ok: bool,
    pub probe: ProbeInfo,
    pub active_layout: String,
    #[serde(default)]
    pub layout_selection_reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_layout_per_tilemode: Option<String>,
    pub units: crate::scene_ir::DrawingUnits,
    #[serde(default)]
    pub units_source: String,
    pub ucs_deg: f64,
    pub total_visible_entities: usize,
    pub total_inserts: usize,
    pub total_linear_length: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub length_basis: Option<crate::scene_ir::length::LengthBasisReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meters_per_scaled_unit: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xclip: Option<crate::scene_ir::source::ModelClipReport>,
    pub total_closed_area: Option<f64>,
    pub net_area_error: crate::scene_ir::NetAreaError,
    pub total_net_area: Option<f64>,
    pub total_gross_area: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_net_area_lower_bound: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_gross_area_lower_bound: Option<f64>,
    #[serde(default)]
    pub hatch_area: f64,
    #[serde(default)]
    pub loops_incomplete: bool,
    #[serde(default)]
    pub degraded: bool,
    #[serde(default)]
    pub degraded_reasons: Vec<String>,
    #[serde(default)]
    pub area_certainty: crate::scene_ir::AreaCertainty,
    #[serde(default)]
    pub area_scope: &'static str,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_scope_note: Option<&'static str>,
    #[serde(default)]
    pub excluded_nonplot_layers: Vec<crate::scene_ir::ExcludedNonplotLayer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_net_area_m2: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_insunits_area_m2: Option<f64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub area_m2_confidence: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scale_zones: Vec<ScaleZoneRow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_net_area_m2_declared: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibrated_scale: Option<CalibratedScale>,
    #[serde(default)]
    pub scale_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_m2_unavailable_reason: Option<String>,
    pub by_block: Vec<BlockStatRow>,
    pub by_layer: Vec<LayerStatRow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_mismatch_warning: Option<UnitMismatchWarning>,
    /// Annotation-level rebar marks with entity evidence (#1241); omitted when none are found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rebar_marks: Option<serde_json::Value>,
    #[serde(default)]
    pub depth_truncated_count: usize,
    #[serde(default)]
    pub cycle_refs_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unresolved_block_names: Vec<String>,
    #[serde(default)]
    pub invalid_entities_skipped: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measure_unit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measure_scale: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paper: Option<crate::scene_ir::PaperNativeMeasure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewports: Option<Vec<crate::scene_ir::ViewportMeasureEntry>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_visible_union: Option<crate::scene_ir::ViewportModelArea>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap_tol_applied: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap_snapped_count: Option<usize>,
    pub clustered_loop_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub touching_hole_candidate_count: Option<std::num::NonZeroUsize>,
}

// ---------------------------------------------------------------------------
// Phase 4.5: Debug-only heuristic trigger telemetry (compiled to no-op in release)
// ---------------------------------------------------------------------------
pub mod rule_telemetry {
    #[cfg(debug_assertions)]
    use std::collections::BTreeMap;
    #[cfg(debug_assertions)]
    use std::sync::{Mutex, OnceLock};

    #[cfg(debug_assertions)]
    static COUNTS: OnceLock<Mutex<BTreeMap<&'static str, u64>>> = OnceLock::new();

    #[inline]
    pub fn record_hit(_rule: &'static str) {
        #[cfg(debug_assertions)]
        {
            let lock = COUNTS.get_or_init(|| Mutex::new(BTreeMap::new()));
            if let Ok(mut guard) = lock.lock() {
                *guard.entry(_rule).or_insert(0) += 1;
            }
        }
    }

    #[cfg(debug_assertions)]
    pub fn snapshot() -> BTreeMap<&'static str, u64> {
        let lock = COUNTS.get_or_init(|| Mutex::new(BTreeMap::new()));
        lock.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

// ---------------------------------------------------------------------------
// Phase 4.3: Rotation normalization helpers (dominant text orientation)
// ---------------------------------------------------------------------------
pub(crate) fn rot_bbox_aabb(bb: [f64; 4], cos_a: f64, sin_a: f64) -> [f64; 4] {
    let corners = [
        rot_xy(bb[0], bb[1], cos_a, sin_a),
        rot_xy(bb[2], bb[1], cos_a, sin_a),
        rot_xy(bb[2], bb[3], cos_a, sin_a),
        rot_xy(bb[0], bb[3], cos_a, sin_a),
    ];
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    for (x, y) in corners {
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x);
        y1 = y1.max(y);
    }
    round_bbox4_like_inspect([x0, y0, x1, y1])
}

pub(crate) fn rotate_text_item_copy(t: &TextItem, cos_a: f64, sin_a: f64) -> TextItem {
    let norm = crate::inspect_engine::norm_coord;
    let (nx, ny) = rot_xy(t.x, t.y, cos_a, sin_a);
    let (ncx, ncy) = rot_xy(t.cx, t.cy, cos_a, sin_a);
    let mut out = t.clone();
    out.x = norm(nx);
    out.y = norm(ny);
    out.cx = ncx;
    out.cy = ncy;
    out.visual_bbox = t.visual_bbox.map(|vb| rot_bbox_aabb(vb, cos_a, sin_a));
    out
}

/// Detect the dominant sheet text orientation angle (in radians, wrapped to `(-pi, pi]`)
/// in the current output coordinate frame using character-weighted circular histogram mode,
/// and return the per-text samples `(out_x, out_y, angle_rad, char_weight)` so callers can
/// verify whether an axis-aligned outer border / title block already holds upright (`~0°`) text.
/// Returns `0.0` for standard upright drawings (`|angle| <= 2°`) or when no dominant orientation
/// accounts for >= 55% of non-whitespace text characters (min 20 chars).
pub(crate) fn detect_dominant_text_angle_with_samples(
    doc: &CadDocument,
    ents: &[&EntityType],
    layer_states: &HashMap<String, LayerState>,
    do_rot: bool,
    ucs_deg: f64,
) -> (f64, Vec<(f64, f64, f64, usize)>) {
    use std::f64::consts::{PI, TAU};
    let ucs_offset = if do_rot { -ucs_deg.to_radians() } else { 0.0 };
    let (ucs_cos, ucs_sin) = (ucs_offset.cos(), ucs_offset.sin());
    let mut samples: Vec<(f64, f64, f64, usize)> = Vec::with_capacity(256);

    let mut used_scene = false;
    if let Some(layout_name) = infer_layout_name_for_ents(doc, ents) {
        if let Ok(scene) = crate::doc_loader::request_or_build_unrotated_scene(doc, &layout_name) {
            used_scene = true;
            for ent in &scene.entities {
                if samples.len() >= 4000 {
                    break;
                }
                if ent.occluded_by_wipeout
                    || !matches!(ent.etype.as_str(), "TEXT" | "MTEXT" | "ATTRIB" | "MULTILEADER")
                {
                    continue;
                }
                let Some(ref txt) = ent.text else {
                    continue;
                };
                let w = txt.chars().filter(|c| !c.is_whitespace()).count();
                if w == 0 || !ent.rotation_deg.is_finite() {
                    continue;
                }
                let (wx, wy) = if ent.etype == "MULTILEADER" {
                    ent.multileader
                        .as_deref()
                        .and_then(|ml| ml.content_at)
                        .map(|p| (p[0], p[1]))
                        .unwrap_or_else(|| {
                            (
                                0.5 * (ent.bbox[0] + ent.bbox[2]),
                                0.5 * (ent.bbox[1] + ent.bbox[3]),
                            )
                        })
                } else if let Some(p) = ent.points.first() {
                    (p[0], p[1])
                } else {
                    (
                        0.5 * (ent.bbox[0] + ent.bbox[2]),
                        0.5 * (ent.bbox[1] + ent.bbox[3]),
                    )
                };
                let (ox, oy) = if do_rot {
                    rot_xy(wx, wy, ucs_cos, ucs_sin)
                } else {
                    (wx, wy)
                };
                let a = (ent.rotation_deg.to_radians() + ucs_offset).rem_euclid(TAU);
                samples.push((ox, oy, a, w));
            }
        }
    }
    if !used_scene {
        let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
        struct AngleSampleSink<'d> {
            decode_ctx: &'d crate::decode_ctx::DocDecodeCtx,
            do_rot: bool,
            ucs_offset: f64,
            ucs_cos: f64,
            ucs_sin: f64,
            samples: Vec<(f64, f64, f64, usize)>,
        }
        impl AngleSampleSink<'_> {
            fn push_sample(
                &mut self,
                mat: &cad_kernel::KernelMat2D,
                lx: f64,
                ly: f64,
                local_ang: f64,
                text: &str,
            ) {
                if self.samples.len() >= 4000 || !local_ang.is_finite() {
                    return;
                }
                let w = text.chars().filter(|c| !c.is_whitespace()).count();
                if w == 0 {
                    return;
                }
                let (s, c) = local_ang.sin_cos();
                let dx = mat.a * c + mat.b * s;
                let dy = mat.c * c + mat.d * s;
                if dx.hypot(dy) <= 1e-12 {
                    return;
                }
                let ang = (dy.atan2(dx) + self.ucs_offset).rem_euclid(TAU);
                let (wx, wy) = mat.apply(lx, ly);
                let (ox, oy) = if self.do_rot {
                    rot_xy(wx, wy, self.ucs_cos, self.ucs_sin)
                } else {
                    (wx, wy)
                };
                self.samples.push((ox, oy, ang, w));
            }
        }
        impl<'a> cad_kernel::expander::SceneSink<'a> for AngleSampleSink<'_> {
            fn on_entity(
                &mut self,
                visit: &cad_kernel::expander::EntityVisit<'a, '_>,
            ) -> cad_kernel::WalkControl {
                if self.samples.len() >= 4000 {
                    return cad_kernel::WalkControl::Stop;
                }
                let mat = cad_kernel::KernelMat2D::projected(visit.world_mat);
                match visit.entity {
                    EntityType::Text(t) => {
                        let s = self.decode_ctx.decode_text(&t.value, "");
                        self.push_sample(&mat, t.insertion_point.x, t.insertion_point.y, t.rotation, &s);
                    }
                    EntityType::MText(m) => {
                        let s = self.decode_ctx.strip_mtext(&m.value, "");
                        let angle = cad_scene_ir::mtext_layout::mtext_rotation(m);
                        self.push_sample(&mat, m.insertion_point.x, m.insertion_point.y, angle, &s);
                    }
                    EntityType::MultiLeader(ml) => {
                        let s = self.decode_ctx.strip_mtext(&ml.context.text_string, "");
                        let td = ml.context.text_direction;
                        let local_ang = if td.x.hypot(td.y) > 1e-9 {
                            td.y.atan2(td.x)
                        } else {
                            0.0
                        };
                        self.push_sample(
                            &mat,
                            ml.context.text_location.x,
                            ml.context.text_location.y,
                            local_ang,
                            &s,
                        );
                    }
                    EntityType::AttributeEntity(att) if !att.flags.invisible => {
                        let s = self.decode_ctx.decode_text(&att.value, "");
                        self.push_sample(
                            &mat,
                            att.insertion_point.x,
                            att.insertion_point.y,
                            att.rotation,
                            &s,
                        );
                    }
                    _ => {}
                }
                if self.samples.len() >= 4000 {
                    cad_kernel::WalkControl::Stop
                } else {
                    cad_kernel::WalkControl::Continue
                }
            }

            fn on_insert_attrib(&mut self, visit: &cad_kernel::expander::AttribVisit<'a, '_>) {
                let mat = cad_kernel::KernelMat2D::projected(visit.world_mat);
                let att = visit.attrib;
                let s = self.decode_ctx.decode_text(&att.value, "");
                self.push_sample(
                    &mat,
                    att.insertion_point.x,
                    att.insertion_point.y,
                    att.rotation,
                    &s,
                );
            }
        }
        let mut sink = AngleSampleSink {
            decode_ctx: &decode_ctx,
            do_rot,
            ucs_offset,
            ucs_cos,
            ucs_sin,
            samples,
        };
        let mut walker = cad_kernel::expander::SceneWalker::new(cad_kernel::expander::WalkOptions {
            max_depth: MAX_BLOCK_DEPTH,
            max_entities: 200_000,
            track_paths: false,
            ..Default::default()
        });
        let mut hooks = cad_kernel::expander::DefaultWalkHooks;
        walker.walk_entities(
            doc,
            Handle::NULL,
            ents,
            layer_states,
            cad_kernel::transform::Mat4::IDENTITY,
            "Model",
            &mut hooks,
            &mut sink,
        );
        samples = sink.samples;
    }
    let total_w: usize = samples.iter().map(|&(_, _, _, w)| w).sum();
    if total_w < 20 {
        return (0.0, samples);
    }
    let mut bins = [0usize; 360];
    for &(_, _, ang, w) in &samples {
        let deg = (ang.to_degrees().round() as i64).rem_euclid(360) as usize;
        bins[deg] += w;
    }
    // 3-degree circular smoothed window to absorb +/-1 deg rounding
    let mut best_deg = 0usize;
    let mut best_win = 0usize;
    for d in 0..360 {
        let win = bins[(d + 359) % 360] + bins[d] + bins[(d + 1) % 360];
        if win > best_win {
            best_win = win;
            best_deg = d;
        }
    }
    // Accumulate exact circular mean within +/-3 deg of the modal bin
    let peak_rad = (best_deg as f64).to_radians();
    let mut sum_sin = 0.0_f64;
    let mut sum_cos = 0.0_f64;
    let mut cluster_w = 0usize;
    for &(_, _, ang, w) in &samples {
        let mut diff = (ang - peak_rad + PI).rem_euclid(TAU) - PI;
        if diff < -PI {
            diff += TAU;
        }
        if diff.abs() <= 3.0_f64.to_radians() {
            sum_sin += (w as f64) * ang.sin();
            sum_cos += (w as f64) * ang.cos();
            cluster_w += w;
        }
    }
    if (cluster_w as f64) / (total_w as f64) < 0.55 {
        return (0.0, samples);
    }
    let mut mean_rad = sum_sin.atan2(sum_cos); // (-pi, pi]
    if mean_rad <= -PI {
        mean_rad += TAU;
    }
    if mean_rad.abs() <= 2.0_f64.to_radians() {
        return (0.0, samples);
    }
    (mean_rad, samples)
}

/// Fast geometric check for an axis-aligned (`0°`/`90°`) outer rectangular sheet border in the
/// current output coordinate frame. Used to prevent whole-sheet rotation from tilting an upright
/// sheet frame when a tilted main view (e.g. a 37° route alignment) holds > 55% of sheet text.
#[allow(clippy::too_many_arguments)]
pub(crate) fn has_axis_aligned_outer_border(
    doc: &CadDocument,
    ents: &[&EntityType],
    layer_states: &HashMap<String, LayerState>,
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
    bbox: Option<&BBoxDict>,
) -> bool {
    let Some(bb) = bbox else {
        return false;
    };
    let dim_floor = f64::MIN_POSITIVE * 1e16;
    if bb.width <= dim_floor || bb.height <= dim_floor {
        return false;
    }
    struct BorderAccum {
        bb_xmin: f64,
        bb_ymin: f64,
        bb_xmax: f64,
        bb_ymax: f64,
        min_h_seg: f64,
        min_v_seg: f64,
        band_x: f64,
        band_y: f64,
        slope_tol: f64,
        do_rot: bool,
        cos_a: f64,
        sin_a: f64,
        top_x: (f64, f64),
        bot_x: (f64, f64),
        left_y: (f64, f64),
        right_y: (f64, f64),
    }
    impl BorderAccum {
        fn feed(&mut self, p0: (f64, f64), p1: (f64, f64)) {
            let (x0, y0) = if self.do_rot {
                rot_xy(p0.0, p0.1, self.cos_a, self.sin_a)
            } else {
                p0
            };
            let (x1, y1) = if self.do_rot {
                rot_xy(p1.0, p1.1, self.cos_a, self.sin_a)
            } else {
                p1
            };
            let dx = (x1 - x0).abs();
            let dy = (y1 - y0).abs();
            if dx >= self.min_h_seg && dy <= dx * self.slope_tol {
                let ym = 0.5 * (y0 + y1);
                let lx = x0.min(x1);
                let rx = x0.max(x1);
                if ym >= self.bb_ymax - self.band_y {
                    self.top_x.0 = self.top_x.0.min(lx);
                    self.top_x.1 = self.top_x.1.max(rx);
                }
                if ym <= self.bb_ymin + self.band_y {
                    self.bot_x.0 = self.bot_x.0.min(lx);
                    self.bot_x.1 = self.bot_x.1.max(rx);
                }
            } else if dy >= self.min_v_seg && dx <= dy * self.slope_tol {
                let xm = 0.5 * (x0 + x1);
                let by = y0.min(y1);
                let ty = y0.max(y1);
                if xm <= self.bb_xmin + self.band_x {
                    self.left_y.0 = self.left_y.0.min(by);
                    self.left_y.1 = self.left_y.1.max(ty);
                }
                if xm >= self.bb_xmax - self.band_x {
                    self.right_y.0 = self.right_y.0.min(by);
                    self.right_y.1 = self.right_y.1.max(ty);
                }
            }
        }
    }
    impl<'a> cad_kernel::expander::SceneSink<'a> for BorderAccum {
        fn on_entity(
            &mut self,
            visit: &cad_kernel::expander::EntityVisit<'a, '_>,
        ) -> cad_kernel::WalkControl {
            emit_entity_straight_segs(visit.entity, &visit.world_mat, 1e-4, None, |a, b| {
                self.feed(a, b);
            });
            cad_kernel::WalkControl::Continue
        }
    }

    let mut accum = BorderAccum {
        bb_xmin: bb.xmin,
        bb_ymin: bb.ymin,
        bb_xmax: bb.xmax,
        bb_ymax: bb.ymax,
        min_h_seg: bb.width * 0.15,
        min_v_seg: bb.height * 0.15,
        band_x: bb.width * 0.25,
        band_y: bb.height * 0.25,
        slope_tol: 0.025, // ~1.4 deg
        do_rot,
        cos_a,
        sin_a,
        top_x: (f64::INFINITY, f64::NEG_INFINITY),
        bot_x: (f64::INFINITY, f64::NEG_INFINITY),
        left_y: (f64::INFINITY, f64::NEG_INFINITY),
        right_y: (f64::INFINITY, f64::NEG_INFINITY),
    };

    let mut used_scene = false;
    if let Some(layout_name) = infer_layout_name_for_ents(doc, ents) {
        if let Ok(scene) = crate::doc_loader::request_or_build_unrotated_scene(doc, &layout_name) {
            used_scene = true;
            for ent in &scene.entities {
                for_each_scene_straight_seg(ent, None, |p0, p1| {
                    accum.feed((p0[0], p0[1]), (p1[0], p1[1]));
                });
            }
        }
    }
    if !used_scene {
        let mut walker = cad_kernel::expander::SceneWalker::new(cad_kernel::expander::WalkOptions {
            max_depth: MAX_BLOCK_DEPTH,
            max_entities: 200_000,
            track_paths: false,
            emit_attribs_on_skip_children: false,
            ..Default::default()
        });
        let mut hooks = cad_kernel::expander::DefaultWalkHooks;
        walker.walk_entities(
            doc,
            Handle::NULL,
            ents,
            layer_states,
            cad_kernel::transform::Mat4::IDENTITY,
            "Model",
            &mut hooks,
            &mut accum,
        );
    }
    let has_top = accum.top_x.1 > accum.top_x.0 && (accum.top_x.1 - accum.top_x.0) >= bb.width * 0.45;
    let has_bot = accum.bot_x.1 > accum.bot_x.0 && (accum.bot_x.1 - accum.bot_x.0) >= bb.width * 0.45;
    let has_left =
        accum.left_y.1 > accum.left_y.0 && (accum.left_y.1 - accum.left_y.0) >= bb.height * 0.45;
    let has_right =
        accum.right_y.1 > accum.right_y.0 && (accum.right_y.1 - accum.right_y.0) >= bb.height * 0.45;
    has_top && has_bot && has_left && has_right
}

// ---------------------------------------------------------------------------
// Phase 4.4: Title-block field format validators
// ---------------------------------------------------------------------------
pub(crate) fn validate_title_drawing_no<F, G>(
    val: &str,
    is_date_fn: F,
    boilerplate_reason_fn: G,
) -> Option<&'static str>
where
    F: Fn(&str) -> bool,
    G: Fn(&str) -> Option<&'static str>,
{
    let t = val.trim();
    if t.is_empty() {
        return Some("empty");
    }
    if is_date_fn(t) {
        return Some("matches_date_format");
    }
    if let Some(reason) = boilerplate_reason_fn(t) {
        return Some(reason);
    }
    if t.chars().count() > 48 {
        return Some("too_long");
    }
    if !t.chars().any(|c| c.is_ascii_digit() || c.is_ascii_uppercase()) {
        return Some("no_identifier_alnum");
    }
    None
}

pub(crate) fn parse_english_month_token(tok: &str) -> Option<u32> {
    let clean = tok.trim_matches(|c: char| matches!(c, '.' | ',')).to_ascii_uppercase();
    match clean.as_str() {
        "JAN" | "JANUARY" => Some(1),
        "FEB" | "FEBRUARY" => Some(2),
        "MAR" | "MARCH" => Some(3),
        "APR" | "APRIL" => Some(4),
        "MAY" => Some(5),
        "JUN" | "JUNE" => Some(6),
        "JUL" | "JULY" => Some(7),
        "AUG" | "AUGUST" => Some(8),
        "SEP" | "SEPT" | "SEPTEMBER" => Some(9),
        "OCT" | "OCTOBER" => Some(10),
        "NOV" | "NOVEMBER" => Some(11),
        "DEC" | "DECEMBER" => Some(12),
        _ => None,
    }
}

/// Strict calendar-date predicate (used to prevent dates from being accepted into `drawing_no`).
/// Matches CJK dates (`2022年9月12日`), 4-digit-year numeric dates (`2022.09.12`, `2022-09`,
/// `20220912`), and standard English month + 4-digit-year dates (`12 Sep 2022`, `10-DEC-2026`,
/// `Sep 12, 2022`). Never falsely classifies dotted/dashed drawing numbers (`11-19`, `7.5.2-2`,
/// `8.2.2-7`, `DEC-01`).
pub(crate) fn is_strict_calendar_date(s: &str) -> bool {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return false;
    }
    // 1. Explicit CJK date forms: "2022年9月12日", "2022年9月", "22年9月"
    if trimmed.contains('年')
        && (trimmed.contains('月')
            || trimmed.contains('日')
            || trimmed.chars().filter(|c| c.is_ascii_digit()).count() >= 4)
    {
        return true;
    }
    // 2. Compact 8-digit ISO basic YYYYMMDD (e.g. "20220912")
    if trimmed.len() == 8 && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        if let (Ok(y), Ok(m), Ok(d)) = (
            trimmed[0..4].parse::<u32>(),
            trimmed[4..6].parse::<u32>(),
            trimmed[6..8].parse::<u32>(),
        ) {
            if (1950..=2099).contains(&y) && (1..=12).contains(&m) && (1..=31).contains(&d) {
                return true;
            }
        }
    }
    let parts: Vec<&str> = trimmed
        .split(|c: char| matches!(c, '.' | '-' | '/' | ' ' | ',' | '—' | '–'))
        .filter(|p| !p.is_empty())
        .collect();
    if parts.len() == 2 || parts.len() == 3 {
        // 3. Pure-numeric with 4-digit year 1950..=2099
        if parts.iter().all(|p| p.bytes().all(|b| b.is_ascii_digit())) {
            let nums: Vec<(usize, u32)> = parts
                .iter()
                .filter_map(|p| p.parse::<u32>().ok().map(|v| (p.len(), v)))
                .collect();
            if nums.len() == parts.len() {
                if let Some(yi) = nums.iter().position(|&(len, v)| len == 4 && (1950..=2099).contains(&v)) {
                    let others: Vec<u32> = nums
                        .iter()
                        .enumerate()
                        .filter(|&(i, _)| i != yi)
                        .map(|(_, &(_, v))| v)
                        .collect();
                    if others.len() == 1 {
                        return (1..=12).contains(&others[0]);
                    }
                    if others.len() == 2 {
                        return ((1..=12).contains(&others[0]) && (1..=31).contains(&others[1]))
                            || ((1..=31).contains(&others[0]) && (1..=12).contains(&others[1]));
                    }
                }
            }
        }
        // 4. Standard English month name/abbr + 4-digit year ("12 Sep 2022", "10-DEC-2026", "Sep 2022")
        let mon_positions: Vec<usize> = parts
            .iter()
            .enumerate()
            .filter_map(|(i, p)| parse_english_month_token(p).map(|_| i))
            .collect();
        if mon_positions.len() == 1 {
            let mi = mon_positions[0];
            let rest: Vec<&str> = parts
                .iter()
                .enumerate()
                .filter(|&(i, _)| i != mi)
                .map(|(_, &p)| p)
                .collect();
            if rest.iter().all(|p| p.bytes().all(|b| b.is_ascii_digit())) {
                let rnums: Vec<(usize, u32)> = rest
                    .iter()
                    .filter_map(|p| p.parse::<u32>().ok().map(|v| (p.len(), v)))
                    .collect();
                if rnums.len() == rest.len() {
                    if let Some(yi) = rnums.iter().position(|&(len, v)| len == 4 && (1950..=2099).contains(&v)) {
                        if rnums.len() == 1 {
                            return true;
                        }
                        let day = rnums[1 - yi];
                        return day.0 <= 2 && (1..=31).contains(&day.1);
                    }
                }
            }
        }
    }
    false
}

/// Permissive date-field validator (used strictly for validating cells already labeled `DATE`/`日期`).
/// Accepts every format in [`is_strict_calendar_date`] PLUS standard 2-digit-year dates
/// (`"22.09.12"`, `"22-09-12"`, `"09/12/22"`, `"12-Sep-22"`, `"Sep-22"`, `"22.09"`).
pub(crate) fn is_valid_date_field(s: &str) -> bool {
    if crate::cad_protocol::is_valid_date_bnf(s) || is_strict_calendar_date(s) {
        return true;
    }
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return false;
    }
    let parts: Vec<&str> = trimmed
        .split(|c: char| matches!(c, '.' | '-' | '/' | ' ' | ',' | '—' | '–'))
        .filter(|p| !p.is_empty())
        .collect();
    if parts.len() == 3 && parts.iter().all(|p| p.bytes().all(|b| b.is_ascii_digit())) {
        let nums: Vec<(usize, u32)> = parts
            .iter()
            .filter_map(|p| p.parse::<u32>().ok().map(|v| (p.len(), v)))
            .collect();
        if nums.len() == 3 && nums.iter().all(|&(len, _)| len == 1 || len == 2) {
            // YY.MM.DD (e.g. "22.09.12")
            if nums[0].0 == 2 && (1..=12).contains(&nums[1].1) && (1..=31).contains(&nums[2].1) {
                return true;
            }
            // DD/MM/YY or MM/DD/YY (e.g. "09/12/22", "12/09/22")
            if nums[2].0 == 2
                && (((1..=12).contains(&nums[0].1) && (1..=31).contains(&nums[1].1))
                    || ((1..=31).contains(&nums[0].1) && (1..=12).contains(&nums[1].1)))
            {
                return true;
            }
        }
    } else if parts.len() == 2 && parts.iter().all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_digit())) {
        // Two-digit YY.MM (e.g. "22.09", "22-09") when explicitly in DATE field
        if let (Ok(a), Ok(b)) = (parts[0].parse::<u32>(), parts[1].parse::<u32>()) {
            if (a <= 99 && (1..=12).contains(&b)) || ((1..=12).contains(&a) && b <= 99) {
                return true;
            }
        }
    }
    // English month name/abbr + 2-digit year ("12-Sep-22", "10 DEC 26", "Sep-22")
    if parts.len() == 2 || parts.len() == 3 {
        let mon_positions: Vec<usize> = parts
            .iter()
            .enumerate()
            .filter_map(|(i, p)| parse_english_month_token(p).map(|_| i))
            .collect();
        if mon_positions.len() == 1 {
            let mi = mon_positions[0];
            let rest: Vec<&str> = parts
                .iter()
                .enumerate()
                .filter(|&(i, _)| i != mi)
                .map(|(_, &p)| p)
                .collect();
            if rest.iter().all(|p| p.bytes().all(|b| b.is_ascii_digit())) {
                let rnums: Vec<(usize, u32)> = rest
                    .iter()
                    .filter_map(|p| p.parse::<u32>().ok().map(|v| (p.len(), v)))
                    .collect();
                if rnums.len() == rest.len() {
                    if rnums.len() == 1 && rnums[0].0 == 2 {
                        return true;
                    }
                    if rnums.len() == 2 {
                        let ok0 = rnums[0].0 <= 2 && (1..=31).contains(&rnums[0].1) && rnums[1].0 == 2;
                        let ok1 = rnums[1].0 <= 2 && (1..=31).contains(&rnums[1].1) && rnums[0].0 == 2;
                        if ok0 || ok1 {
                            return true;
                        }
                    }
                }
            }
        }
    }
    false
}

pub(crate) fn validate_title_scale(val: &str) -> Option<&'static str> {
    let t = val.trim();
    if t.is_empty() {
        return Some("empty");
    }
    if crate::cad_protocol::validate_scale_bnf(t).is_none() {
        return None;
    }
    // Support multi-scale compound strings such as "1:100, 1:200" where every part matches BNF scale grammar
    if t.contains(',') || t.contains('、') || t.contains(';') {
        let parts: Vec<&str> = t
            .split([',', '、', ';'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if !parts.is_empty()
            && parts
                .iter()
                .all(|p| crate::cad_protocol::validate_scale_bnf(p).is_none())
        {
            return None;
        }
    }
    Some("invalid_scale_format")
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{Dimension, DimensionAngular3Pt, DimensionLinear};
    use acadrust::tables::DimStyle;
    use acadrust::types::Vector3;

    #[test]
    fn dimension_insert_scale_uses_the_measured_axis_for_calibration() {
        let mut doc = CadDocument::new();
        let mut block = acadrust::tables::BlockRecord::new("MEASURE");
        block.handle = doc.allocate_handle();
        let owner = block.handle;
        doc.block_records.add(block).unwrap();
        // The two extension points are offset. Only their horizontal span is measured.
        let mut dim = DimensionLinear::horizontal(Vector3::ZERO, Vector3::new(100., 60., 0.));
        dim.definition_point = Vector3::new(100., 80., 0.);
        dim.base.text = "2 m".into();
        let mut entity = EntityType::Dimension(Box::new(Dimension::Linear(dim)));
        entity.common_mut().owner_handle = owner;
        doc.add_entity(entity).unwrap();
        let mut ins = acadrust::entities::Insert::new("MEASURE", Vector3::new(800., 900., 0.));
        ins.set_x_scale(-2.);
        ins.rotation = std::f64::consts::FRAC_PI_4;
        doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();

        let scene = crate::scene_ir::build_normalized_scene(&doc, "Model", &[]).unwrap();
        assert_eq!(scene.dim_samples.len(), 1);
        let scale = scene.dim_samples[0].explicit_m_per_cad.unwrap();
        assert!((scale - 2. / 200.).abs() < 1e-12, "{scale}");
    }

    #[test]
    fn dimension_insert_scale_uses_planar_radial_spans_for_calibration() {
        use acadrust::entities::DimensionRadius;
        use cad_scene_ir::dimension_insert_scale;

        let mat = cad_kernel::KernelMat2D::from_array([-2., 0., 0., 1., 800., 900.]);
        let mut r = DimensionRadius::new(Vector3::new(5., 7., 4.), Vector3::new(105., 7., 4.));
        r.base.text = "2 m".into();
        let dim = Dimension::Radius(r.clone());
        let scale = dimension_insert_scale(&dim, &mat);
        let sample = cad_scene_ir::extract_dim_scale_sample(
            &CadDocument::new(), &dim, [0., 0., 200., 200.], scale,
        ).unwrap();
        assert_eq!(sample.explicit_m_per_cad, Some(2. / 200.));

        r.definition_point.z += 1.;
        assert_eq!(dimension_insert_scale(&Dimension::Radius(r), &mat), mat.scale_est());
    }

    #[test]
    fn dimension_insert_scale_respects_rotated_ordinate_axes() {
        use acadrust::entities::DimensionOrdinate;
        use cad_kernel::KernelMat2D;
        use cad_scene_ir::dimension_insert_scale;

        let mirrored = KernelMat2D::from_array([-2., 0., 0., 1., 800., 900.]);
        let conformal = KernelMat2D::from_array([0., -3., -3., 0., 800., 900.]);
        for (is_x, expected) in [(true, 80.), (false, 200.)] {
            let mut ord = DimensionOrdinate::new(
                Vector3::new(120., 110., 0.), Vector3::new(130., 150., 0.), is_x,
            );
            ord.definition_point = Vector3::new(20., 30., 0.);
            ord.base.horizontal_direction = std::f64::consts::FRAC_PI_2;
            ord.base.text = "2 m".into();
            ord.refresh_measurement();
            let dim = Dimension::Ordinate(ord);
            assert_eq!(dimension_insert_scale(&dim, &conformal), conformal.scale_est());
            let scale = dimension_insert_scale(&dim, &mirrored);
            let sample = cad_scene_ir::extract_dim_scale_sample(
                &CadDocument::new(), &dim, [0., 0., 200., 200.], scale,
            ).unwrap();
            let meters = sample.explicit_m_per_cad.unwrap();
            assert!((meters - 2. / expected).abs() < 1e-12, "{is_x}: {meters}");
        }

        for dim in [
            Dimension::Radius(Default::default()),
            Dimension::Diameter(Default::default()),
            Dimension::Angular3Pt(Default::default()),
        ] {
            assert_eq!(dimension_insert_scale(&dim, &mirrored), mirrored.scale_est());
        }
    }

    #[test]
    fn resolve_dimension_text_handles_placeholder_dimlfac_empty_and_angular() {
        let mut doc = CadDocument::new();
        let mut ds = DimStyle::new("SCALE_2_5".to_string());
        ds.dimlfac = 2.5;
        // Block-less linear text follows the style's DIMZIN (#1146); suppress trailing zeros so
        // this test keeps checking placeholders and DIMLFAC rather than zero padding.
        ds.dimzin = 8;
        doc.dim_styles.add(ds).unwrap();

        // 1. Plain `<>` with dimlfac = 2.5 (40.0 * 2.5 = 100)
        let mut d_plain = DimensionLinear::horizontal(
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(40.0, 0.0, 0.0),
        );
        d_plain.base.style_name = "SCALE_2_5".to_string();
        d_plain.base.text = "<>".to_string();
        assert_eq!(
            resolve_dimension_text(&doc, &Dimension::Linear(d_plain), 1.0),
            "100"
        );

        // 2. `A<>B` with fractional scaled value and trailing-zero trimming (12.3 * 2.5 = 30.75)
        let mut d_wrap = DimensionLinear::horizontal(
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(12.3, 0.0, 0.0),
        );
        d_wrap.base.style_name = "SCALE_2_5".to_string();
        d_wrap.base.text = "A<>B".to_string();
        assert_eq!(
            resolve_dimension_text(&doc, &Dimension::Linear(d_wrap), 1.0),
            "A30.75B"
        );

        // 3. Empty measurement (NaN defpoint AND negative group-42 unmeasured sentinel):
        //    `<>` -> `""` (never literal `"<>"`), `A<>B` -> `"AB"`
        let mut d_nan = DimensionLinear::horizontal(
            Vector3::new(f64::NAN, 0.0, 0.0),
            Vector3::new(10.0, 0.0, 0.0),
        );
        d_nan.base.text = "<>".to_string();
        assert_eq!(resolve_dimension_text(&doc, &Dimension::Linear(d_nan), 1.0), "");

        let mut d_sentinel = DimensionLinear::default();
        d_sentinel.base.actual_measurement = -1.0;
        d_sentinel.base.text = "<>".to_string();
        assert_eq!(
            resolve_dimension_text(&doc, &Dimension::Linear(d_sentinel.clone()), 1.0),
            ""
        );
        d_sentinel.base.text = "A<>B".to_string();
        assert_eq!(
            resolve_dimension_text(&doc, &Dimension::Linear(d_sentinel), 1.0),
            "AB"
        );

        // 4. Angular dimension NEVER multiplies linear `DIMLFAC`
        let mut d_ang = DimensionAngular3Pt::new(
            Vector3::ZERO,
            Vector3::new(10.0, 0.0, 0.0),
            Vector3::new(10.0, 10.0, 0.0),
        );
        d_ang.definition_point = Vector3::new(8.0, 3.0, 0.0);
        d_ang.base.style_name = "SCALE_2_5".to_string();
        d_ang.base.text = "<> deg".to_string();
        assert_eq!(
            resolve_dimension_text(&doc, &Dimension::Angular3Pt(d_ang), 1.0),
            "45 deg"
        );
    }

    #[test]
    fn estimate_cad_text_width_distinguishes_cjk_narrow_wide_and_clamps_wf() {
        // 4 CJK ideographs -> exact 4 * 1.0 * h * wf
        let w_cjk = estimate_cad_text_width("\u{8BBE}\u{8BA1}\u{8BF4}\u{660E}", 10.0, 1.0);
        assert!((w_cjk - 40.0).abs() < 1e-9);

        // Narrow ASCII glyphs ('1', 'I', '.') are strictly narrower than wide glyphs ('W', 'M')
        let w_narrow = estimate_cad_text_width("1111", 10.0, 1.0);
        let w_std = estimate_cad_text_width("2345", 10.0, 1.0);
        let w_wide = estimate_cad_text_width("WWWW", 10.0, 1.0);
        assert!(w_narrow < w_std && w_std < w_wide);

        // Multi-line takes max line width, invalid wf falls back safely to 0.85
        let w_multi = estimate_cad_text_width("AB\n\u{56FE}\u{53F7}", 5.0, f64::NAN);
        assert!((w_multi - 2.0 * 5.0 * 0.85).abs() < 1e-9);
    }

    /// #776: a block-less dimension must report the same text the renderer draws from its
    /// resolved DimStyle (DIMLUNIT=4 feet-and-inches + stacked fraction), not a decimal number.
    #[test]
    fn blockless_dimension_text_uses_resolved_style_dimlunit() {
        let mut doc = CadDocument::new();
        let mut ds = DimStyle::new("E4".to_string());
        ds.dimlunit = 4;
        ds.dimdec = 4;
        ds.dimfrac = 0;
        doc.dim_styles.add(ds).unwrap();
        let mut d = DimensionLinear::horizontal(
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(102.53, 0.0, 0.0),
        );
        d.base.style_name = "E4".to_string();
        let dim = Dimension::Linear(d);
        assert_eq!(
            resolve_dimension_text(&doc, &dim, 1.0),
            "8'-6 1/2\"",
            "block-less dimension must use the same feet-and-inches formatter as render"
        );

        // An explicit text override still wins over the resolved style formatter.
        let mut over = DimensionLinear::horizontal(
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(102.53, 0.0, 0.0),
        );
        over.base.style_name = "E4".to_string();
        over.base.text = "SEE PLAN".to_string();
        assert_eq!(
            resolve_dimension_text(&doc, &Dimension::Linear(over), 1.0),
            "SEE PLAN"
        );
    }

    /// #776 review: `insert_scale` must still scale the shown value, and angular dimensions
    /// must not use the linear `DIMLUNIT` formatter.
    #[test]
    fn blockless_dimension_text_honors_insert_scale_and_skips_angular() {
        let mut doc = CadDocument::new();
        let mut ds = DimStyle::new("E4");
        ds.dimlunit = 4;
        ds.dimdec = 4;
        ds.dimfrac = 0;
        doc.dim_styles.add(ds).unwrap();

        let mut d = DimensionLinear::horizontal(
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(6.0, 0.0, 0.0),
        );
        d.base.style_name = "E4".to_string();
        let dim = Dimension::Linear(d);
        assert_eq!(resolve_dimension_text(&doc, &dim, 1.0), "6\"");
        assert_eq!(
            resolve_dimension_text(&doc, &dim, 2.0),
            "1'",
            "insert_scale must participate in the non-decimal formatted value"
        );

        let mut ang = DimensionAngular3Pt::new(
            Vector3::ZERO,
            Vector3::new(10.0, 0.0, 0.0),
            Vector3::new(10.0, 10.0, 0.0),
        );
        ang.base.style_name = "E4".to_string();
        let ang_text = resolve_dimension_text(&doc, &Dimension::Angular3Pt(ang), 1.0);
        assert_eq!(ang_text, "45", "angular dimensions must ignore DIMLUNIT");
        assert!(!ang_text.contains('\''), "{ang_text}");
    }

    /// #776 review: non-decimal formatting must not add R/Ø glyphs that the default decimal
    /// path never added for the same block-less dimension.
    #[test]
    fn blockless_radius_dimension_keeps_decimal_prefix_behavior() {
        let mut doc = CadDocument::new();
        let mut ds = DimStyle::new("E4");
        ds.dimlunit = 4;
        ds.dimdec = 4;
        ds.dimfrac = 0;
        doc.dim_styles.add(ds).unwrap();
        let mut dec = DimStyle::new("DEC");
        dec.dimlunit = 2;
        dec.dimzin = 8;
        doc.dim_styles.add(dec).unwrap();

        let mut radius = acadrust::entities::DimensionRadius::new(
            Vector3::ZERO,
            Vector3::new(12.0, 0.0, 0.0),
        );
        radius.base.style_name = "E4".to_string();
        let e4 = resolve_dimension_text(&doc, &Dimension::Radius(radius.clone()), 1.0);
        assert_eq!(e4, "1'");
        assert!(
            !e4.contains(['R', '\u{2205}', '\u{00d8}']),
            "non-decimal style must not gain a radius prefix: {e4}"
        );

        radius.base.style_name = "DEC".to_string();
        let dec_text = resolve_dimension_text(&doc, &Dimension::Radius(radius), 1.0);
        assert_eq!(dec_text, "12");
        assert!(
            !dec_text.contains(['R', '\u{2205}', '\u{00d8}']),
            "decimal style has no radius prefix: {dec_text}"
        );
    }
}
