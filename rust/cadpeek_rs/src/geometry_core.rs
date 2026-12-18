#![allow(unused_imports)]
use acadrust::entities::{AttachmentPoint, Entity, TextHorizontalAlignment, TextVerticalAlignment};
use acadrust::objects::ObjectType;
use acadrust::{CadDocument, Color, DwgReader, DxfReader, EntityType, Handle};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use crate::{
    advanced_tables, batch_frames, cad_protocol, cad_trace, ctb, curves, decode_ctx, domains,
    expander, fidelity_ext, format_units, hatch_table, health_annotate, mcp_stdio, pdf_export,
    protocol, render, rich_ir, scene_ir, shx_font, svg_labels, symbol_match, tiles, topology,
    transform, v7_bridge,
};

use crate::{
    build_layer_states, check_block_expand, detect_declared_unit_vote_from_texts,
    ensure_domain_hooks_registered, parse_dimpost_unit_to_m, BlockExpandGuard, DeclaredUnitVote,
    LayerState, BUILD_GIT_HEAD, BUILD_ID, BUILD_SRC_HASH, CORE_VERSION, MAX_BLOCK_DEPTH,
};
use crate::text_decode::*;
use crate::doc_loader::*;
use crate::dimensions_scale::*;
use crate::inspect_engine::*;
use crate::titleblock_tables::*;
use crate::measure_search::*;

/// Preserve the caller's short-segment policy and the original endpoint bits.
#[inline]
pub(crate) fn nearest_segment_point(
    p: [f64; 2], a: [f64; 2], b: [f64; 2], min_len_sq: f64,
) -> [f64; 2] {
    let line = rstar::primitives::Line::new(a, b);
    if line.length_2() <= min_len_sq {
        return a;
    }
    line.nearest_point(&p)
}

pub(crate) const MATCH_MIN_LEN_SQ: f64 = 1e-18;

#[inline]
pub(crate) fn dist_pt_seg(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let [x, y] = nearest_segment_point(p, a, b, MATCH_MIN_LEN_SQ);
    (p[0] - x).hypot(p[1] - y)
}

/// Transitional Z-only OCS wrapper routed through canonical `cad_kernel::transform::ocs_to_wcs_2d`.
/// Prefer `cad_kernel::transform::ocs_to_wcs_2d(normal, x, y, elevation)` wherever the full 3D
/// extrusion `Vector3` is available.
#[inline]
pub fn ocs_xy(normal_z: f64, x: f64, y: f64) -> (f64, f64) {
    cad_kernel::transform::ocs_to_wcs_2d(
        acadrust::types::Vector3::new(0.0, 0.0, normal_z),
        x,
        y,
        0.0,
    )
}

/// Full AutoCAD Arbitrary Axis Algorithm: map an OCS point `(x, y, elevation)` with
/// extrusion `normal` to 2D world `(wx, wy)`, delegated to `cad_kernel::transform::ocs_to_wcs_2d`.
#[inline]
pub fn ocs_to_wcs_xy(normal: acadrust::types::Vector3, x: f64, y: f64, elevation: f64) -> (f64, f64) {
    cad_kernel::transform::ocs_to_wcs_2d(normal, x, y, elevation)
}

/// Canonical entity type label for text recovered from `ACAD_PROXY_ENTITY` AcGi streams.
#[inline]
pub(crate) fn proxy_text_etype(class_name: &str) -> &'static str {
    let up = class_name.trim().to_ascii_uppercase();
    if up == "ACDBMLEADER" || up == "MULTILEADER" || up == "MLEADER" {
        "MULTILEADER"
    } else {
        "ACAD_PROXY_TEXT"
    }
}

/// Convert a DIMENSION entity's OCS `text_middle_point` (DXF group 11/21/31) to WCS XY.
/// Returns `None` when coordinates or extrusion normal are non-finite.
pub fn dimension_text_middle_wcs(base: &acadrust::entities::DimensionBase) -> Option<(f64, f64)> {
    let p = base.text_middle_point;
    let n = base.normal;
    if !(p.x.is_finite()
        && p.y.is_finite()
        && p.z.is_finite()
        && n.x.is_finite()
        && n.y.is_finite()
        && n.z.is_finite())
    {
        return None;
    }
    let (wx, wy) = cad_kernel::transform::ocs_to_wcs_2d(n, p.x, p.y, p.z);
    (wx.is_finite() && wy.is_finite()).then_some((wx, wy))
}

/// Convert an ATTRIB entity's effective OCS anchor (alignment point when aligned, else
/// insertion point) into WCS XY.
pub fn attrib_anchor_wcs(att: &acadrust::entities::AttributeEntity) -> (f64, f64) {
    attrib_anchor_xy(att)
}

/// Evaluate a point on an OCS circular arc at `ocs_angle_rad` and project it into WCS XY.
pub fn ocs_arc_point_wcs(
    normal: acadrust::types::Vector3,
    center: acadrust::types::Vector3,
    radius: f64,
    ocs_angle_rad: f64,
) -> (f64, f64) {
    let ox = center.x + radius * ocs_angle_rad.cos();
    let oy = center.y + radius * ocs_angle_rad.sin();
    cad_kernel::transform::ocs_to_wcs_2d(normal, ox, oy, center.z)
}

/// Map an OCS counter-clockwise arc angle span `(start_angle, end_angle)` into WCS XY
/// counter-clockwise angles when the canonical `Mat4::from_ocs_arbitrary_axis(normal)` basis
/// is conformal in XY (i.e. parallel to `±Z`, regardless of non-unit magnitude).
/// Returns `None` for tilted 3D normals (whose XY projection is elliptical and sampled via OCS).
pub fn ocs_arc_wcs_angles_xy(
    normal: acadrust::types::Vector3,
    start_angle: f64,
    end_angle: f64,
) -> Option<(f64, f64)> {
    let tau = std::f64::consts::TAU;
    let sweep = cad_kernel::transform::positive_sweep(start_angle, end_angle)?;
    let ocs_m = cad_kernel::transform::Mat4::from_ocs_arbitrary_axis(normal);
    if !ocs_m.is_conformal_xy() {
        return None;
    }
    if sweep >= tau {
        return Some((0.0, tau));
    }
    if ocs_m.is_mirrored_2d() {
        // Under arbitrary-axis reflection (-x, y), OCS CCW [start, end] becomes WCS CW,
        // which is equivalent to WCS CCW [PI - end, PI - start].
        Some((
            std::f64::consts::PI - end_angle,
            std::f64::consts::PI - start_angle,
        ))
    } else {
        Some((start_angle, end_angle))
    }
}

/// Include both source endpoints and the extrema of each projected arc.
/// Transforming the sampled OCS box would overestimate rotated inserts.
fn bulge_poly_bounds(
    mut vertices: impl Iterator<Item = ([f64; 2], f64)>,
    closed: bool, normal: acadrust::types::Vector3, elevation: f64,
    parent: &crate::transform::Mat4,
) -> Option<(f64, f64, f64, f64)> {
    let first = vertices.next()?;
    let m = parent.mul(&crate::transform::Mat4::from_ocs_arbitrary_axis(normal));
    let point = |[x, y]: [f64; 2]| kurbo::Point::from(m.apply_xyz_xy(x, y, elevation));
    let p = point(first.0);
    let mut bounds = kurbo::Rect::from_points(p, p);
    let mut prev = first;
    for next in vertices.chain(closed.then_some(first)) {
        bounds = bounds.union_pt(point(next.0));
        if let Some(arc) = curves::bulge_arc(prev.0, next.0, prev.1) {
            let r = arc.radii.x;
            let projected = crate::transform::ProjectedArc {
                center: m.apply_xyz_xy(arc.center.x, arc.center.y, elevation),
                u: (m.0[0] * r, m.0[4] * r),
                v: (m.0[1] * r, m.0[5] * r),
                start: arc.start_angle,
                sweep: arc.sweep_angle,
            };
            let ends = [point(prev.0), point(next.0)].map(|p| [p.x, p.y]);
            if let Some([x0, y0, x1, y1]) = scene_ir::shallow::bounds(projected, ends) {
                bounds = bounds.union(kurbo::Rect::new(x0, y0, x1, y1));
            }
        }
        prev = next;
    }
    let b = (bounds.x0, bounds.y0, bounds.x1, bounds.y1);
    is_finite_box(b).then_some(b)
}

#[cfg(test)]
#[test]
fn projected_bulge_bounds_include_extrema_between_samples() {
    use crate::transform::Mat4;
    use acadrust::types::Vector3;
    // Rotated diameter of a radius-five circle. Neither extremum is on the ten-degree grid.
    let pts = [([-3., -4.], 1.), ([3., 4.], 0.)];
    for (mirror, expected) in [(1., (-3., -5., 5., 4.)), (-1., (-5., -5., 3., 4.))] {
        let normal = Vector3::new(0., 0., mirror);
        let b = bulge_poly_bounds(pts.into_iter(), false, normal, 0., &Mat4::IDENTITY).unwrap();
        for (v, want) in [(b.0, expected.0), (b.1, expected.1), (b.2, expected.2), (b.3, expected.3)] {
            assert!((v - want).abs() < 1e-12, "{b:?}");
        }
    }
}

/// Project only after applying the full block placement. Boundary coordinates
/// and pattern origins share the same object plane.
pub(crate) fn hatch_plane(h: &acadrust::entities::Hatch, world: &crate::transform::Mat4) -> crate::transform::Mat4 {
    let axes = crate::transform::Mat4::from_ocs_arbitrary_axis(h.normal);
    let placed = if h.is_mpolygon {
        let offset = h.mpolygon_x_direction;
        world.mul(&crate::transform::Mat4::translation(offset.x, offset.y, 0.))
    } else {
        *world
    };
    placed.mul(&axes).mul(&crate::transform::Mat4::translation(0., 0., h.elevation))
}

/// The reader has already converted ellipse angles to parameters in radians.
pub(crate) fn hatch_arc(edge: &acadrust::entities::BoundaryEdge) -> Option<kurbo::Arc> {
    use acadrust::entities::BoundaryEdge;
    let (center, rx, ry, rotation, start, end, ccw) = match edge {
        BoundaryEdge::CircularArc(e) => (e.center, e.radius.abs(), e.radius.abs(),
            0., e.start_angle, e.end_angle, e.counter_clockwise),
        BoundaryEdge::EllipticArc(e) => {
            let axis = e.major_axis_endpoint;
            let r = axis.x.hypot(axis.y);
            (e.center, r, r * e.minor_axis_ratio.abs(), axis.y.atan2(axis.x),
                e.start_angle, e.end_angle, e.counter_clockwise)
        }
        _ => return None,
    };
    if !rx.is_finite() || rx <= 1e-12 || !ry.is_finite() || !start.is_finite() || !end.is_finite() {
        return None;
    }
    let sweep = cad_kernel::transform::positive_sweep(start, end)?;
    let sign = if ccw { 1. } else { -1. };
    Some(kurbo::Arc::new((center.x, center.y), (rx, ry), sign * start, sign * sweep, rotation))
}

pub(crate) fn hatch_boundary_loops(
    paths: &[acadrust::entities::BoundaryPath],
    plane: &crate::transform::Mat4,
    limit: usize,
) -> Vec<Vec<[f64; 2]>> {
    project_hatch_loops(paths, plane, limit, |_, n| n, |_| {})
}

pub(crate) fn project_hatch_loops(
    paths: &[acadrust::entities::BoundaryPath],
    plane: &crate::transform::Mat4,
    limit: usize,
    steps: impl Fn(f64, usize) -> usize,
    mut accepted: impl FnMut(usize),
) -> Vec<Vec<[f64; 2]>> {
    use acadrust::entities::BoundaryEdge;
    use kurbo::ParamCurve;

    let mut loops = Vec::with_capacity(paths.len().min(limit));
    for (index, path) in paths.iter().enumerate() {
        if loops.len() >= limit {
            break;
        }
        let mut path_pts: Vec<[f64; 2]> = Vec::new();
        let mut push_ocs = |x: f64, y: f64| {
            if x.is_finite() && y.is_finite() {
                let (wx, wy) = plane.apply_xy(x, y);
                if wx.is_finite() && wy.is_finite() {
                    path_pts.push([wx, wy]);
                }
            }
        };
        for edge in &path.edges {
            match edge {
                BoundaryEdge::Polyline(hp) => {
                    curves::visit_placed_bulge_poly(
                        hp.vertices.iter().map(|v| ([v.x, v.y], v.z)), hp.is_closed, plane,
                        |angle, r| steps(angle, curves::display_arc_steps(angle, r)),
                        |[x, y]| push_ocs(x, y),
                    );
                }
                BoundaryEdge::Line(l) => {
                    push_ocs(l.start.x, l.start.y);
                    push_ocs(l.end.x, l.end.y);
                }
                BoundaryEdge::CircularArc(_) | BoundaryEdge::EllipticArc(_) => {
                    let Some(arc) = hatch_arc(edge) else { continue };
                    let angle = arc.sweep_angle.abs();
                    let n = steps(angle, ((angle * 8.).ceil() as usize).clamp(4, 32));
                    for i in 0..=n {
                        let p = arc.eval(i as f64 / n as f64);
                        push_ocs(p.x, p.y);
                    }
                }
                BoundaryEdge::Spline(sp) => {
                    for (sx, sy) in crate::curves::eval_hatch_spline_edge_2d(sp) {
                        push_ocs(sx, sy);
                    }
                }
            }
        }
        if path_pts.is_empty() {
            continue;
        }
        // Skip degenerate zero-extent boundary loops anywhere in coordinate space
        // (translation- and rotation-invariant; avoids ODA DXF zero-extent island artifacts).
        let mut px0 = f64::INFINITY;
        let mut py0 = f64::INFINITY;
        let mut px1 = f64::NEG_INFINITY;
        let mut py1 = f64::NEG_INFINITY;
        for &[x, y] in &path_pts {
            px0 = px0.min(x);
            py0 = py0.min(y);
            px1 = px1.max(x);
            py1 = py1.max(y);
        }
        if (px1 - px0).abs() <= 1e-15 && (py1 - py0).abs() <= 1e-15 {
            continue;
        }
        accepted(index);
        loops.push(path_pts);
    }
    loops
}

/// Sample boundary points for standalone WCS bounds.
pub(crate) fn hatch_boundary_points_2d(h: &acadrust::entities::Hatch) -> impl Iterator<Item = (f64, f64)> {
    let plane = hatch_plane(h, &crate::transform::Mat4::IDENTITY);
    hatch_boundary_loops(&h.paths, &plane, usize::MAX).into_iter().flatten().map(Into::into)
}

fn point_bounds(mut pts: impl Iterator<Item = (f64, f64)>) -> Option<(f64, f64, f64, f64)> {
    let (x, y) = pts.next()?;
    let bbox = pts.fold((x, y, x, y), |(x0, y0, x1, y1), (x, y)| {
        (x0.min(x), y0.min(y), x1.max(x), y1.max(y))
    });
    is_finite_box(bbox).then_some(bbox)
}

/// DXF group 39 is signed extrusion distance, independent of plotted lineweight.
pub(crate) fn extrusion_thickness(e: &EntityType) -> f64 {
    match e {
        EntityType::Line(v) => v.thickness,
        EntityType::LwPolyline(v) => v.thickness,
        EntityType::Polyline2D(v) => v.thickness,
        EntityType::Circle(v) => v.thickness,
        EntityType::Arc(v) => v.thickness,
        EntityType::Text(v) => v.thickness,
        EntityType::Point(v) => v.thickness,
        EntityType::Solid(v) => v.thickness,
        _ => 0.,
    }
}

pub fn dxftype_name(e: &EntityType) -> &'static str {
    match e {
        EntityType::Point(_) => "POINT",
        EntityType::Line(_) => "LINE",
        EntityType::Circle(_) => "CIRCLE",
        EntityType::Arc(_) => "ARC",
        EntityType::Ellipse(_) => "ELLIPSE",
        EntityType::Polyline(_) | EntityType::Polyline2D(_) | EntityType::Polyline3D(_) => "POLYLINE",
        EntityType::LwPolyline(_) => "LWPOLYLINE",
        EntityType::Text(_) => "TEXT",
        EntityType::MText(_) => "MTEXT",
        EntityType::Spline(_) => "SPLINE",
        EntityType::Helix(_) => "HELIX",
        EntityType::Dimension(_) => "DIMENSION",
        EntityType::Hatch(_) => "HATCH",
        EntityType::Solid(_) => "SOLID",
        EntityType::Face3D(_) => "3DFACE",
        other if cad_kernel::is_insert(other) => "INSERT",
        EntityType::Ray(_) => "RAY",
        EntityType::XLine(_) => "XLINE",
        EntityType::Viewport(_) => "VIEWPORT",
        EntityType::AttributeDefinition(_) => "ATTDEF",
        EntityType::AttributeEntity(_) => "ATTRIB",
        EntityType::Leader(_) => "LEADER",
        EntityType::MultiLeader(_) => "MULTILEADER",
        EntityType::MLine(_) => "MLINE",
        EntityType::Mesh(_) => "MESH",
        EntityType::RasterImage(_) => "IMAGE",
        EntityType::Solid3D(_) => "3DSOLID",
        EntityType::Region(_) => "REGION",
        EntityType::Body(_) => "BODY",
        EntityType::Surface(_) => "SURFACE",
        EntityType::Table(_) => "ACAD_TABLE",
        EntityType::Tolerance(_) => "TOLERANCE",
        EntityType::PolyfaceMesh(_) => "POLYFACE",
        EntityType::Wipeout(_) => "WIPEOUT",
        EntityType::Shape(_) => "SHAPE",
        EntityType::Underlay(_) => "UNDERLAY",
        EntityType::Ole2Frame(_) => "OLE2FRAME",
        EntityType::PolygonMesh(_) => "POLYGONMESH",
        EntityType::Extended(_) => "ACAD_PROXY_ENTITY",
        EntityType::Unknown(_) => "UNKNOWN",
        _ => "OTHER",
    }
}

pub fn collect_layouts(doc: &CadDocument) -> Vec<(String, Handle)> {
    let mut layouts: Vec<(i16, String, Handle)> = Vec::new();
    for obj in iter_objects_deterministic(doc) {
        if let ObjectType::Layout(ly) = obj {
            layouts.push((ly.tab_order, ly.name.clone(), ly.block_record));
        }
    }
    layouts.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.value().cmp(&b.2.value()))
    });
    if layouts.is_empty() {
        if let Some(br) = doc.block_records.get("*Model_Space") {
            layouts.push((0, "Model".to_string(), br.handle));
        }
    }
    layouts.into_iter().map(|(_, n, h)| (n, h)).collect()
}

pub fn layout_entities<'a>(doc: &'a CadDocument, block_handle: Handle) -> Vec<&'a EntityType> {
    if let Some(br) = doc.block_records.iter().find(|b| b.handle == block_handle) {
        if !br.entity_handles.is_empty() {
            return br
                .entity_handles
                .iter()
                .filter_map(|h| doc.get_entity(*h))
                .collect();
        }
    }
    // Fallback by owner_handle scan
    doc.entities()
        .filter(|e| e.common().owner_handle == block_handle)
        .collect()
}

pub fn list_target_layouts_for_all(
    doc: &CadDocument,
    layer_states: &HashMap<String, LayerState>,
) -> Vec<String> {
    let mut out = Vec::new();
    for (raw_name, br_h) in collect_layouts(doc) {
        let vis = layout_entities(doc, br_h)
            .into_iter()
            .filter(|e| entity_is_visible(e, layer_states))
            .count();
        if vis > 0 {
            out.push(raw_name);
        }
    }
    if out.is_empty() {
        out.push("Model".to_string());
    }
    out
}

pub fn list_target_layouts_for_all_file(path_str: &str) -> Result<Vec<String>, String> {
    let cached = load_cad_doc_cached(path_str)?;
    let ls = build_layer_states(&cached.doc);
    Ok(list_target_layouts_for_all(&cached.doc, &ls))
}

pub fn resolve_active_layout<'a>(
    doc: &'a CadDocument,
    layout_arg: &str,
    layer_states: &HashMap<String, LayerState>,
) -> Result<(String, Handle, Vec<&'a EntityType>, Vec<LayoutSummary>), String> {
    let (n, h, ents, summaries, _reason) =
        resolve_active_layout_with_reason(doc, layout_arg, layer_states)?;
    Ok((n, h, ents, summaries))
}

/// Protocol-first active layout selection (`$TILEMODE` + `*Paper_Space` block record) with
/// explicit `layout_selection_reason` provenance:
/// - Explicit `--layout` -> `"explicit_arg"`
/// - `$TILEMODE=1` (`doc.header.show_model_space == true`) -> `"tilemode_1_model"` (never overridden
///   by aspect-ratio heuristics when Model has visible entities; falls back to active PaperSpace only
///   when Model is completely empty).
/// - `$TILEMODE=0` (`doc.header.show_model_space == false`) -> layout owning `*Paper_Space`
///   (`"tilemode_0_active_paperspace"`), falling back to richest non-Model layout.
pub fn resolve_active_layout_with_reason<'a>(
    doc: &'a CadDocument,
    layout_arg: &str,
    layer_states: &HashMap<String, LayerState>,
) -> Result<(String, Handle, Vec<&'a EntityType>, Vec<LayoutSummary>, String), String> {
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
    let all_layouts = collect_layouts(doc);
    let mut summaries = Vec::with_capacity(all_layouts.len());
    let mut cached_ents: Vec<(String, Handle, Vec<&'a EntityType>, usize, usize)> = Vec::new();

    for (raw_name, br_h) in all_layouts {
        let ents = layout_entities(doc, br_h);
        let mut vis = 0usize;
        let mut ann = 0usize;
        let mut native_tables = 0usize;
        for e in &ents {
            if entity_is_visible(e, layer_states) {
                vis += 1;
                native_tables += usize::from(matches!(e, EntityType::Table(_)));
                if matches!(
                    e,
                    EntityType::Text(_)
                        | EntityType::MText(_)
                        | EntityType::Dimension(_)
                        | EntityType::Table(_)
                        | EntityType::MultiLeader(_)
                ) || cad_kernel::is_insert(e) {
                    ann += 1;
                }
            }
        }
        summaries.push(LayoutSummary {
            name: decode_ctx.decode_text(&raw_name, ""),
            raw_name: raw_name.clone(),
            entities: vis,
            annotations: ann,
            direct_native_tables: native_tables,
            block_handle: br_h,
        });
        cached_ents.push((raw_name, br_h, ents, vis, ann));
    }

    if !layout_arg.is_empty() && !layout_arg.eq_ignore_ascii_case("auto") {
        // Keep exact matches first. Some writers spell the standard model tab MODEL.
        let index = summaries
            .iter()
            .position(|s| s.raw_name == layout_arg || s.name == layout_arg)
            .or_else(|| {
                if layout_arg.eq_ignore_ascii_case("Model") {
                    summaries.iter().position(|s| s.raw_name.eq_ignore_ascii_case("Model"))
                } else {
                    None
                }
            });
        if let Some(i) = index {
            let (raw_name, br_h, ents, _, _) = cached_ents.swap_remove(i);
            return Ok((raw_name, br_h, ents, summaries, "explicit_arg".to_string()));
        }
        let avail: Vec<String> = summaries.iter().map(|s| s.name.clone()).collect();
        return Err(format!("Layout '{layout_arg}' not found. Available: {avail:?}"));
    }

    let model_idx = cached_ents
        .iter()
        .position(|(n, _, _, _, _)| n.eq_ignore_ascii_case("Model"));
    let active_ps_handle = doc.block_records.get("*Paper_Space").map(|br| br.handle);
    let active_ps_idx = active_ps_handle.and_then(|ps_h| {
        cached_ents
            .iter()
            .position(|(n, bh, _, _, _)| !n.eq_ignore_ascii_case("Model") && *bh == ps_h)
    });

    if !doc.header.show_model_space {
        // Protocol `$TILEMODE=0`: PaperSpace is active; prefer the layout bound to `*Paper_Space`.
        if let Some(ps_i) = active_ps_idx {
            if cached_ents[ps_i].3 > 0 || model_idx.is_none() {
                let (n, bh, ents, _, _) = cached_ents.swap_remove(ps_i);
                return Ok((
                    n,
                    bh,
                    ents,
                    summaries,
                    "tilemode_0_active_paperspace".to_string(),
                ));
            }
        }
        if let Some((best_i, _)) = cached_ents
            .iter()
            .enumerate()
            .filter(|(i, (_, _, _, vis, _))| Some(*i) != model_idx && *vis > 0)
            .max_by_key(|(_, (_, _, _, vis, _))| *vis)
        {
            let (n, bh, ents, _, _) = cached_ents.swap_remove(best_i);
            return Ok((
                n,
                bh,
                ents,
                summaries,
                "tilemode_0_fallback_paperspace".to_string(),
            ));
        }
    }

    // Protocol `$TILEMODE=1` (Model active): honor Model directly whenever it has visible entities.
    if let Some(mi) = model_idx {
        if cached_ents[mi].3 == 0 {
            if let Some(ps_i) = active_ps_idx {
                if cached_ents[ps_i].3 > 0 {
                    let (n, bh, ents, _, _) = cached_ents.swap_remove(ps_i);
                    return Ok((
                        n,
                        bh,
                        ents,
                        summaries,
                        "empty_model_fallback_active_paperspace".to_string(),
                    ));
                }
            }
            if let Some((best_i, _)) = cached_ents
                .iter()
                .enumerate()
                .filter(|(i, (_, _, _, vis, _))| *i != mi && *vis > 0)
                .max_by_key(|(_, (_, _, _, vis, _))| *vis)
            {
                let (n, bh, ents, _, _) = cached_ents.swap_remove(best_i);
                return Ok((
                    n,
                    bh,
                    ents,
                    summaries,
                    "empty_model_fallback_paperspace".to_string(),
                ));
            }
        }
        let (n, h, ents, _, _) = cached_ents.swap_remove(mi);
        let reason = if !doc.header.show_model_space {
            "tilemode_0_empty_paperspace_fallback_model"
        } else {
            "tilemode_1_model"
        };
        return Ok((n, h, ents, summaries, reason.to_string()));
    }

    if let Some((n, h, ents, _, _)) = cached_ents.into_iter().next() {
        return Ok((n, h, ents, summaries, "first_available_layout".to_string()));
    }
    Err("No layouts found in CAD document".to_string())
}

/// Measure-specific layout resolution (`v5 §2`, user-approved Scheme A):
/// - Explicit `--layout <name>` -> honors `<name>` (`"explicit_arg"`).
/// - `auto` / empty -> defaults to `"Model"` whenever Model has visible entities (or no non-Model
///   layout has visible entities), with `layout_selection_reason = "measure_defaults_to_model_space"`
///   and `active_layout_per_tilemode` recording what `$TILEMODE` would select.
/// - Pure PaperSpace drawings (Model completely empty, PaperSpace non-empty) fall back to the
///   `$TILEMODE` PaperSpace layout (`"measure_fallback_empty_model"`).
pub fn resolve_measure_layout_with_reason(
    doc: &CadDocument,
    layout_arg: &str,
    layer_states: &HashMap<String, LayerState>,
) -> Result<(String, String, Option<String>), String> {
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
    let (tilemode_raw, _tm_h, _tm_ents, summaries, _tm_reason) =
        resolve_active_layout_with_reason(doc, "auto", layer_states)?;
    let tilemode_decoded = Some(decode_ctx.decode_text(&tilemode_raw, ""));

    if !layout_arg.is_empty() && !layout_arg.eq_ignore_ascii_case("auto") {
        let (raw_explicit, _, _, _, _) =
            resolve_active_layout_with_reason(doc, layout_arg, layer_states)?;
        return Ok((raw_explicit, "explicit_arg".to_string(), tilemode_decoded));
    }

    let model_summary = summaries
        .iter()
        .find(|s| s.raw_name.eq_ignore_ascii_case("Model"));
    let any_non_model_vis = summaries
        .iter()
        .any(|s| !s.raw_name.eq_ignore_ascii_case("Model") && s.entities > 0);

    if let Some(ms) = model_summary {
        if ms.entities > 0 || !any_non_model_vis {
            return Ok((
                ms.raw_name.clone(),
                "measure_defaults_to_model_space".to_string(),
                tilemode_decoded,
            ));
        }
        return Ok((
            tilemode_raw,
            "measure_fallback_empty_model".to_string(),
            tilemode_decoded,
        ));
    }
    Ok((
        tilemode_raw,
        "measure_fallback_no_model".to_string(),
        tilemode_decoded,
    ))
}

pub fn detect_ucs_deg(
    doc: &CadDocument,
    layout_name: &str,
    ents: &[&EntityType],
    layer_states: &HashMap<String, LayerState>,
) -> f64 {
    if !layout_name.eq_ignore_ascii_case("Model") {
        return 0.0;
    }
    let ux = doc.header.model_space_ucs_x_axis;
    let ang = ux.y.atan2(ux.x).to_degrees().rem_euclid(360.0);
    if !(1.0..=359.0).contains(&ang) {
        return 0.0;
    }
    fn push_world_text_rot(
        parent_mat: &cad_kernel::transform::Mat4,
        normal: acadrust::types::Vector3,
        local_rot: f64,
        vis_rots: &mut Vec<f64>,
    ) {
        let total_m = parent_mat.mul(&cad_kernel::transform::Mat4::from_ocs_arbitrary_axis(normal));
        let mir = if total_m.is_mirrored_2d() { -1.0 } else { 1.0 };
        let d = total_m.transform_vector(acadrust::types::Vector3::new(
            local_rot.cos(),
            local_rot.sin(),
            0.0,
        ));
        let (dx, dy) = (mir * d.x, mir * d.y);
        let deg = if dx.hypot(dy) < 1e-12 {
            0.0
        } else {
            dy.atan2(dx).to_degrees().rem_euclid(360.0).round()
        };
        vis_rots.push(deg);
    }
    fn collect_text_rots(
        doc: &CadDocument,
        e: &EntityType,
        layer_states: &HashMap<String, LayerState>,
        parent_layer: &str,
        parent_mat: cad_kernel::transform::Mat4,
        depth: usize,
        stack: &mut Vec<String>,
        vis_rots: &mut Vec<f64>,
    ) {
        if vis_rots.len() >= 2048 || e.common().invisible {
            return;
        }
        let eff_layer = cad_kernel::effective_child_layer(&e.common().layer, parent_layer, depth);
        if !crate::doc_loader::get_ascii_ci(layer_states, eff_layer)
            .map(|ls| ls.visible)
            .unwrap_or(true)
        {
            return;
        }
        match e {
            EntityType::Text(t) => {
                push_world_text_rot(&parent_mat, t.normal, t.rotation, vis_rots);
            }
            EntityType::MText(m) => {
                push_world_text_rot(&parent_mat, m.normal, m.rotation, vis_rots);
            }
            EntityType::AttributeEntity(a) if !a.flags.invisible => {
                push_world_text_rot(&parent_mat, a.normal, a.rotation, vis_rots);
            }
            other if cad_kernel::is_insert(other) => {
                let ins = cad_kernel::as_insert(other).unwrap();
                for att in &ins.attributes {
                    if !att.flags.invisible && !att.common.invisible {
                        let att_ly = cad_kernel::effective_child_layer(
                            &att.common.layer,
                            eff_layer,
                            depth + 1,
                        );
                        let att_vis = crate::doc_loader::get_ascii_ci(layer_states, att_ly)
                            .map(|ls| ls.visible)
                            .unwrap_or(true);
                        if att_vis {
                            push_world_text_rot(&parent_mat, att.normal, att.rotation, vis_rots);
                        }
                    }
                }
                if check_block_expand(depth, &ins.block_name, stack) == BlockExpandGuard::Allow {
                    if let Some(br) = cad_kernel::resolve_insert_block(doc, ins) {
                        let base_pt = cad_kernel::block_base_point(doc, &ins.block_name);
                        let child_mat = parent_mat.mul(
                            &cad_kernel::transform::Mat4::from_insert_cell(ins, base_pt, 0, 0, None),
                        );
                        stack.push(ins.block_name.clone());
                        for &h in &br.entity_handles {
                            if vis_rots.len() >= 2048 {
                                break;
                            }
                            if let Some(be) = doc.get_entity(h) {
                                collect_text_rots(
                                    doc,
                                    be,
                                    layer_states,
                                    eff_layer,
                                    child_mat,
                                    depth + 1,
                                    stack,
                                    vis_rots,
                                );
                            }
                        }
                        stack.pop();
                    }
                }
            }
            _ => {}
        }
    }
    let mut vis_rots = Vec::new();
    let mut stack = Vec::with_capacity(MAX_BLOCK_DEPTH + 2);
    for e in ents {
        collect_text_rots(
            doc,
            e,
            layer_states,
            "",
            cad_kernel::transform::Mat4::IDENTITY,
            0,
            &mut stack,
            &mut vis_rots,
        );
        if vis_rots.len() >= 2048 {
            break;
        }
    }
    if vis_rots.is_empty() {
        return 0.0;
    }
    let near_ucs = vis_rots
        .iter()
        .filter(|&&r| (r - ang).abs().min(360.0 - (r - ang).abs()) <= 5.0)
        .count();
    let near_zero = vis_rots
        .iter()
        .filter(|&&r| r.min(360.0 - r) <= 5.0)
        .count();
    let thresh = ((vis_rots.len() as f64) * 0.45) as usize;
    if near_ucs >= thresh.max(3) && near_ucs > near_zero {
        (ang * 100.0).round() / 100.0
    } else {
        0.0
    }
}

// ---------------------------------------------------------------------------
// Block local bboxes & exact 2D entity bbox
// ---------------------------------------------------------------------------
pub(crate) fn is_finite_box(b: (f64, f64, f64, f64)) -> bool {
    coord_is_valid(b.0)
        && coord_is_valid(b.1)
        && coord_is_valid(b.2)
        && coord_is_valid(b.3)
        && b.0 <= b.2
        && b.1 <= b.3
}

pub(crate) fn aabb_of_4(pts: &[(f64, f64); 4]) -> Option<(f64, f64, f64, f64)> {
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
    let b = (xmin, ymin, xmax, ymax);
    if is_finite_box(b) { Some(b) } else { None }
}

pub(crate) fn text_visual_corners_2d(
    t: &acadrust::entities::Text,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
) -> Option<[(f64, f64); 4]> {
    let txt = decode_ctx.decode_text(&t.value, "");
    let trimmed = txt.trim();
    if trimmed.is_empty() {
        return None;
    }
    let h = t.height.abs().max(1e-12);
    let est_w = estimate_cad_text_width(trimmed, h, t.width_factor).max(h * 0.25);
    let v_align_default = match t.vertical_alignment {
        TextVerticalAlignment::Top => 1.0,
        TextVerticalAlignment::Middle => 0.5,
        _ => 0.0,
    };
    let (align_x, align_y, anchor, w) = match t.horizontal_alignment {
        TextHorizontalAlignment::Center => (
            0.5,
            v_align_default,
            t.alignment_point.unwrap_or(t.insertion_point),
            est_w,
        ),
        TextHorizontalAlignment::Middle => (
            0.5,
            0.5,
            t.alignment_point.unwrap_or(t.insertion_point),
            est_w,
        ),
        TextHorizontalAlignment::Right => (
            1.0,
            v_align_default,
            t.alignment_point.unwrap_or(t.insertion_point),
            est_w,
        ),
        TextHorizontalAlignment::Fit | TextHorizontalAlignment::Aligned => {
            let p0 = t.insertion_point;
            let p1 = t.alignment_point.unwrap_or(p0);
            let span = (p1.x - p0.x).hypot(p1.y - p0.y);
            (0.0, v_align_default, p0, if span > h * 0.05 { span } else { est_w })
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
            (0.0, v_align_default, pt, est_w)
        }
    };
    let (ox, oy) = cad_kernel::transform::ocs_to_wcs_2d(t.normal, anchor.x, anchor.y, anchor.z);
    let lx0 = -align_x * w;
    let lx1 = (1.0 - align_x) * w;
    let ly0 = -align_y * h;
    let ly1 = (1.0 - align_y) * h;
    let ocs_m = cad_kernel::transform::Mat4::from_ocs_arbitrary_axis(t.normal);
    let mir = if ocs_m.is_mirrored_2d() { -1.0 } else { 1.0 };
    let (ux, uy) =
        cad_kernel::transform::ocs_to_wcs_2d(t.normal, t.rotation.cos(), t.rotation.sin(), 0.0);
    let ulen = ux.hypot(uy);
    let (cr, sr) = if ulen > 1e-12 {
        (mir * ux / ulen, mir * uy / ulen)
    } else {
        (t.rotation.cos(), t.rotation.sin())
    };
    Some([
        (ox + lx0 * cr - ly0 * sr, oy + lx0 * sr + ly0 * cr),
        (ox + lx1 * cr - ly0 * sr, oy + lx1 * sr + ly0 * cr),
        (ox + lx1 * cr - ly1 * sr, oy + lx1 * sr + ly1 * cr),
        (ox + lx0 * cr - ly1 * sr, oy + lx0 * sr + ly1 * cr),
    ])
}

pub(crate) fn mtext_visual_corners_2d(
    m: &acadrust::entities::MText,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
) -> Option<[(f64, f64); 4]> {
    let txt = decode_ctx.strip_mtext(&m.value, "");
    let trimmed = txt.trim();
    if trimmed.is_empty() {
        return None;
    }
    let base_h = m.height.abs().max(1e-12);
    let (raw_h, eff_wf) = parse_mtext_leading_hw(&m.value, base_h, 0.85);
    let h = raw_h.abs().max(1e-12);
    let (align_x, align_y) = match m.attachment_point {
        AttachmentPoint::TopLeft => (0.0, 1.0),
        AttachmentPoint::TopCenter => (0.5, 1.0),
        AttachmentPoint::TopRight => (1.0, 1.0),
        AttachmentPoint::MiddleLeft => (0.0, 0.5),
        AttachmentPoint::MiddleCenter => (0.5, 0.5),
        AttachmentPoint::MiddleRight => (1.0, 0.5),
        AttachmentPoint::BottomLeft => (0.0, 0.0),
        AttachmentPoint::BottomCenter => (0.5, 0.0),
        AttachmentPoint::BottomRight => (1.0, 0.0),
    };
    let raw_lines: Vec<&str> = trimmed.lines().collect();
    let max_line_w = raw_lines
        .iter()
        .map(|l| estimate_cad_text_width(l.trim(), h, eff_wf))
        .fold(0.0_f64, f64::max)
        .max(h * 0.25);
    let (vis_w, n_lines) = if m.rectangle_width.is_finite() && m.rectangle_width > h * 0.5 {
        let mut wrapped = 0usize;
        for l in &raw_lines {
            let lw = estimate_cad_text_width(l.trim(), h, eff_wf);
            wrapped += ((lw / m.rectangle_width).ceil() as usize).max(1);
        }
        (max_line_w.min(m.rectangle_width), wrapped.max(1))
    } else {
        (max_line_w, raw_lines.len().max(1))
    };
    let total_h = (n_lines as f64) * h * 1.25;
    let lx0 = -align_x * vis_w;
    let lx1 = (1.0 - align_x) * vis_w;
    let ly0 = -align_y * total_h;
    let ly1 = (1.0 - align_y) * total_h;
    let cr = m.rotation.cos();
    let sr = m.rotation.sin();
    // DXF spec: MTEXT insertion_point (group codes 10/20/30) is already in WCS (not OCS).
    let (ox, oy) = (m.insertion_point.x, m.insertion_point.y);
    Some([
        (ox + lx0 * cr - ly0 * sr, oy + lx0 * sr + ly0 * cr),
        (ox + lx1 * cr - ly0 * sr, oy + lx1 * sr + ly0 * cr),
        (ox + lx1 * cr - ly1 * sr, oy + lx1 * sr + ly1 * cr),
        (ox + lx0 * cr - ly1 * sr, oy + lx0 * sr + ly1 * cr),
    ])
}

pub(crate) fn attrib_anchor_xy(att: &acadrust::entities::AttributeEntity) -> (f64, f64) {
    let use_align = (att.horizontal_alignment != acadrust::entities::HorizontalAlignment::Left
        || att.vertical_alignment != acadrust::entities::VerticalAlignment::Baseline)
        && att.alignment_point.x.is_finite()
        && att.alignment_point.y.is_finite();
    let pt = if use_align {
        att.alignment_point
    } else {
        att.insertion_point
    };
    cad_kernel::transform::ocs_to_wcs_2d(att.normal, pt.x, pt.y, pt.z)
}

pub(crate) fn attrib_visual_corners_2d(
    att: &acadrust::entities::AttributeEntity,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
) -> Option<[(f64, f64); 4]> {
    if att.flags.invisible {
        return None;
    }
    let txt = decode_ctx.decode_text(&att.value, "");
    let trimmed = txt.trim();
    if trimmed.is_empty() {
        return None;
    }
    let h = att.height.abs().max(1e-12);
    let w = estimate_cad_text_width(trimmed, h, att.width_factor).max(h * 0.25);
    let align_x = match att.horizontal_alignment {
        acadrust::entities::HorizontalAlignment::Center
        | acadrust::entities::HorizontalAlignment::Middle => 0.5,
        acadrust::entities::HorizontalAlignment::Right => 1.0,
        _ => 0.0,
    };
    let align_y = match att.vertical_alignment {
        acadrust::entities::VerticalAlignment::Top => 1.0,
        acadrust::entities::VerticalAlignment::Middle => 0.5,
        _ => 0.0,
    };
    let (ox, oy) = attrib_anchor_xy(att);
    let lx0 = -align_x * w;
    let lx1 = (1.0 - align_x) * w;
    let ly0 = -align_y * h;
    let ly1 = (1.0 - align_y) * h;
    let ocs_m = cad_kernel::transform::Mat4::from_ocs_arbitrary_axis(att.normal);
    let mir = if ocs_m.is_mirrored_2d() { -1.0 } else { 1.0 };
    let (ux, uy) = cad_kernel::transform::ocs_to_wcs_2d(
        att.normal,
        att.rotation.cos(),
        att.rotation.sin(),
        0.0,
    );
    let ulen = ux.hypot(uy);
    let (cr, sr) = if ulen > 1e-12 {
        (mir * ux / ulen, mir * uy / ulen)
    } else {
        (att.rotation.cos(), att.rotation.sin())
    };
    Some([
        (ox + lx0 * cr - ly0 * sr, oy + lx0 * sr + ly0 * cr),
        (ox + lx1 * cr - ly0 * sr, oy + lx1 * sr + ly0 * cr),
        (ox + lx1 * cr - ly1 * sr, oy + lx1 * sr + ly1 * cr),
        (ox + lx0 * cr - ly1 * sr, oy + lx0 * sr + ly1 * cr),
    ])
}


#[cfg(test)]
pub(crate) fn entity_raw_bbox_2d(e: &EntityType) -> Option<(f64, f64, f64, f64)> {
    entity_raw_bbox_2d_with_ctx(e, &crate::decode_ctx::DocDecodeCtx::default_western())
}

pub(crate) fn entity_raw_bbox_2d_with_ctx(
    e: &EntityType,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
) -> Option<(f64, f64, f64, f64)> {
    match e {
        EntityType::Ray(_)
        | EntityType::XLine(_)
        | EntityType::Viewport(_)
        | EntityType::AttributeDefinition(_) => return None,
        EntityType::Point(p) => {
            let b = (p.location.x, p.location.y, p.location.x, p.location.y);
            return if is_finite_box(b) { Some(b) } else { None };
        }
        EntityType::Text(t) => return text_visual_corners_2d(t, decode_ctx).and_then(|pts| aabb_of_4(&pts)),
        EntityType::MText(m) => return mtext_visual_corners_2d(m, decode_ctx).and_then(|pts| aabb_of_4(&pts)),
        EntityType::Circle(c) => {
            return crate::transform::Mat4::IDENTITY.transform_circle_bbox_xy(c.center, c.radius, c.normal);
        }
        EntityType::Arc(a) => {
            return crate::transform::Mat4::IDENTITY.transform_arc_bbox_xy(
                a.center, a.radius, a.start_angle, a.end_angle, a.normal,
            );
        }
        EntityType::Ellipse(el) => {
            return crate::transform::Mat4::IDENTITY.project_ellipse(el)?.bbox();
        }
        other if cad_kernel::is_insert(other) => {
            let ins = cad_kernel::as_insert(other).unwrap();
            let (x, y) = cad_kernel::transform::ocs_to_wcs_2d(
                ins.normal,
                ins.insert_point.x,
                ins.insert_point.y,
                ins.insert_point.z,
            );
            let b = (x, y, x, y);
            return if is_finite_box(b) { Some(b) } else { None };
        }
        EntityType::Solid(s) => {
            let pts = [
                cad_kernel::transform::ocs_to_wcs_2d(s.normal, s.first_corner.x, s.first_corner.y, s.first_corner.z),
                cad_kernel::transform::ocs_to_wcs_2d(s.normal, s.second_corner.x, s.second_corner.y, s.second_corner.z),
                cad_kernel::transform::ocs_to_wcs_2d(s.normal, s.third_corner.x, s.third_corner.y, s.third_corner.z),
                cad_kernel::transform::ocs_to_wcs_2d(s.normal, s.fourth_corner.x, s.fourth_corner.y, s.fourth_corner.z),
            ];
            return aabb_of_4(&pts);
        }
        EntityType::Shape(shp) => {
            let (wx, wy) = cad_kernel::transform::ocs_to_wcs_2d(
                shp.normal,
                shp.insertion_point.x,
                shp.insertion_point.y,
                shp.insertion_point.z,
            );
            let r = (shp.size.abs() * 0.5).max(1e-4);
            let b = (wx - r, wy - r, wx + r, wy + r);
            return if is_finite_box(b) { Some(b) } else { None };
        }
        EntityType::Wipeout(w) => {
            let verts = w.world_boundary_vertices();
            if verts.len() >= 3 {
                let mut xmin = f64::INFINITY;
                let mut ymin = f64::INFINITY;
                let mut xmax = f64::NEG_INFINITY;
                let mut ymax = f64::NEG_INFINITY;
                for v in &verts {
                    xmin = xmin.min(v.x);
                    ymin = ymin.min(v.y);
                    xmax = xmax.max(v.x);
                    ymax = ymax.max(v.y);
                }
                let b = (xmin, ymin, xmax, ymax);
                return if is_finite_box(b) { Some(b) } else { None };
            }
            return None;
        }
        EntityType::Tolerance(tol) => {
            let b = (
                tol.insertion_point.x,
                tol.insertion_point.y,
                tol.insertion_point.x,
                tol.insertion_point.y,
            );
            return if is_finite_box(b) { Some(b) } else { None };
        }
        EntityType::AttributeEntity(att) => {
            return attrib_visual_corners_2d(att, decode_ctx).and_then(|pts| aabb_of_4(&pts));
        }
        EntityType::LwPolyline(lp) => return bulge_poly_bounds(
            lp.vertices.iter().map(|v| ([v.location.x, v.location.y], v.bulge)),
            lp.is_closed, lp.normal, lp.elevation, &crate::transform::Mat4::IDENTITY,
        ),
        EntityType::Polyline2D(pl) => return bulge_poly_bounds(
            pl.vertices.iter().map(|v| ([v.location.x, v.location.y], v.bulge)),
            pl.flags.is_closed(), pl.normal, pl.elevation, &crate::transform::Mat4::IDENTITY,
        ),
        EntityType::Hatch(h) => return point_bounds(hatch_boundary_points_2d(h)),
        EntityType::Spline(sp) => return spline_bbox(sp, crate::transform::Mat4::IDENTITY),
        EntityType::Solid3D(_)
        | EntityType::Region(_)
        | EntityType::Surface(_)
        | EntityType::Body(_)
        | EntityType::MLine(_) => {
            let exploded = crate::rich_ir::explode_bridge::explode_acis_or_mline(e);
            if exploded.is_empty() {
                return None;
            }
            let cam = crate::rich_ir::explode_bridge::OrthoCamera3D::top_down();
            let mut xmin = f64::INFINITY;
            let mut ymin = f64::INFINITY;
            let mut xmax = f64::NEG_INFINITY;
            let mut ymax = f64::NEG_INFINITY;
            let mut any = false;
            for sub in &exploded {
                for (pts2d, _) in crate::rich_ir::explode_bridge::project_exploded_entity_2d(sub, &cam) {
                    for p in pts2d {
                        if p[0].is_finite() && p[1].is_finite() {
                            xmin = xmin.min(p[0]);
                            ymin = ymin.min(p[1]);
                            xmax = xmax.max(p[0]);
                            ymax = ymax.max(p[1]);
                            any = true;
                        }
                    }
                }
            }
            let b = (xmin, ymin, xmax, ymax);
            return if any && is_finite_box(b) { Some(b) } else { None };
        }
        EntityType::Unknown(_) | EntityType::Extended(_) => {
            if let Some(dec) = crate::protocol::decode_single_tarch_dxf_entity(e) {
                if let Some(b) = dec.bbox_2d() {
                    if is_finite_box(b) {
                        return Some(b);
                    }
                }
            }
            if let Some(pf) = crate::fidelity_ext::extract_proxy_fallback_with_ctx(e, decode_ctx) {
                if !pf.is_placeholder {
                    if let Some(((x0, y0), (x1, y1))) = pf.bounds {
                        let b = (x0, y0, x1, y1);
                        let is_zero = x0.abs() < 1e-12
                            && y0.abs() < 1e-12
                            && x1.abs() < 1e-12
                            && y1.abs() < 1e-12;
                        if !is_zero && is_finite_box(b) {
                            return Some(b);
                        }
                    }
                }
            }
            return None;
        }
        _ => {}
    }
    let bb = e.bounding_box();
    let is_zero = bb.min.x.abs() < 1e-12
        && bb.min.y.abs() < 1e-12
        && bb.max.x.abs() < 1e-12
        && bb.max.y.abs() < 1e-12;
    if is_zero {
        return None;
    }
    let b = (bb.min.x, bb.min.y, bb.max.x, bb.max.y);
    if is_finite_box(b) {
        Some(b)
    } else {
        None
    }
}

pub(crate) fn dimension_bbox_points_2d(
    doc: &CadDocument,
    dim_ent: &EntityType,
    d: &acadrust::entities::Dimension,
) -> Vec<(f64, f64)> {
    use acadrust::entities::Dimension;
    let base = d.base();
    let mut pts = Vec::with_capacity(24);
    let mut push_valid = |x: f64, y: f64| {
        if coord_is_valid(x) && coord_is_valid(y) {
            pts.push((x, y));
        }
    };

    // 1. Text middle point (OCS -> WCS)
    let (tx, ty) = cad_kernel::transform::ocs_to_wcs_2d(
        base.normal,
        base.text_middle_point.x,
        base.text_middle_point.y,
        base.text_middle_point.z,
    );
    push_valid(tx, ty);

    // 2. All subtype geometric definition points (DXF groups 10/13/14/15/16)
    let mut push_vec3 = |v: acadrust::types::Vector3| {
        push_valid(v.x, v.y);
    };
    match d {
        Dimension::Linear(dl) => {
            push_vec3(dl.first_point);
            push_vec3(dl.second_point);
            push_vec3(dl.definition_point);
        }
        Dimension::Aligned(da) => {
            push_vec3(da.first_point);
            push_vec3(da.second_point);
            push_vec3(da.definition_point);
        }
        Dimension::Radius(dr) => {
            push_vec3(dr.angle_vertex);
            push_vec3(dr.definition_point);
        }
        Dimension::Diameter(dd) => {
            push_vec3(dd.angle_vertex);
            push_vec3(dd.definition_point);
        }
        Dimension::Angular2Ln(da2) => {
            push_vec3(da2.first_point);
            push_vec3(da2.second_point);
            push_vec3(da2.angle_vertex);
            push_vec3(da2.dimension_arc);
            push_vec3(da2.definition_point);
        }
        Dimension::Angular3Pt(da3) => {
            push_vec3(da3.first_point);
            push_vec3(da3.second_point);
            push_vec3(da3.angle_vertex);
            push_vec3(da3.definition_point);
        }
        Dimension::Ordinate(do_) => {
            push_vec3(do_.feature_location);
            push_vec3(do_.leader_endpoint);
        }
        Dimension::Arc(da) => {
            push_vec3(da.first_extension_point);
            push_vec3(da.second_extension_point);
            push_vec3(da.definition_point);
            push_vec3(da.first_leader_point);
            push_vec3(da.second_leader_point);
        }
        Dimension::LargeRadial(dlr) => {
            push_vec3(dlr.chord_point);
            push_vec3(dlr.definition_point);
            push_vec3(dlr.jog_point);
        }
    }

    // 3. Anonymous `*D` block geometry (when present) OR blockless exploded geometry
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
    let bname = base.block_name.trim();
    if !bname.is_empty() {
        if let Some(dbr) = doc.block_records.get(bname) {
            let dbp = cad_kernel::block_base_point(doc, bname);
            let ox = base.insertion_point.x - dbp.x;
            let oy = base.insertion_point.y - dbp.y;
            let shift_x = if ox.is_finite() { ox } else { 0.0 };
            let shift_y = if oy.is_finite() { oy } else { 0.0 };
            for &bh in dbr.entity_handles.iter().take(256) {
                let Some(be) = doc.get_entity(bh) else {
                    continue;
                };
                if be.common().invisible {
                    continue;
                }
                match be {
                    EntityType::Text(t) => {
                        if let Some(corners) = text_visual_corners_2d(t, &decode_ctx) {
                            for (cx, cy) in corners {
                                push_valid(cx + shift_x, cy + shift_y);
                            }
                        }
                    }
                    EntityType::MText(m) => {
                        if let Some(corners) = mtext_visual_corners_2d(m, &decode_ctx) {
                            for (cx, cy) in corners {
                                push_valid(cx + shift_x, cy + shift_y);
                            }
                        }
                    }
                    EntityType::Point(_) => {
                        // Skip auxiliary DEFPOINTS markers (often placed at origin by CAD tools)
                    }
                    _ => {
                        if let Some((bx0, by0, bx1, by1)) =
                            entity_raw_bbox_2d_with_ctx(be, &decode_ctx)
                        {
                            push_valid(bx0 + shift_x, by0 + shift_y);
                            push_valid(bx1 + shift_x, by1 + shift_y);
                        }
                    }
                }
            }
        }
    } else if crate::rich_ir::explode_bridge::is_blockless_dimension(doc, dim_ent) {
        for sub in crate::rich_ir::explode_bridge::explode_blockless_dimension(doc, dim_ent) {
            match sub {
                EntityType::Line(ln) => {
                    push_valid(ln.start.x, ln.start.y);
                    push_valid(ln.end.x, ln.end.y);
                }
                EntityType::Solid(so) => {
                    for v in [
                        so.first_corner,
                        so.second_corner,
                        so.third_corner,
                        so.fourth_corner,
                    ] {
                        let (wx, wy) =
                            cad_kernel::transform::ocs_to_wcs_2d(so.normal, v.x, v.y, v.z);
                        push_valid(wx, wy);
                    }
                }
                EntityType::Text(t) => {
                    if let Some(corners) = text_visual_corners_2d(&t, &decode_ctx) {
                        for (cx, cy) in corners {
                            push_valid(cx, cy);
                        }
                    }
                }
                EntityType::MText(m) => {
                    if let Some(corners) = mtext_visual_corners_2d(&m, &decode_ctx) {
                        for (cx, cy) in corners {
                            push_valid(cx, cy);
                        }
                    }
                }
                _ => {
                    if let Some((bx0, by0, bx1, by1)) =
                        entity_raw_bbox_2d_with_ctx(&sub, &decode_ctx)
                    {
                        push_valid(bx0, by0);
                        push_valid(bx1, by1);
                    }
                }
            }
        }
    }
    pts
}

/// Propagate `"{child_block_lower}|..."` host/parent layer overrides into `child.layer_states`,
/// restoring clean stripped canonical names so nested XREFs (`XR1|XR2|LAYER`) and non-plottable
/// layer exclusions share identical effective `LayerState` tables across `scene_ir` and `rich_ir`.
pub(crate) fn effective_xref_layer_states(
    parent_layer_states: &HashMap<String, LayerState>,
    child: &crate::fidelity_ext::ResolvedXref,
) -> HashMap<String, LayerState> {
    let prefix = format!("{}|", child.block_name.to_ascii_lowercase());
    let mut merged = child.layer_states.clone();
    for (k, ls) in merged.iter_mut() {
        if let Some(orig) = child.doc.layers.get(k) {
            ls.canonical_name = orig.name.clone();
        } else if let Some((_, tail)) = ls.canonical_name.rsplit_once('|') {
            if tail.eq_ignore_ascii_case(k) {
                ls.canonical_name = tail.to_string();
            }
        }
    }
    for (name, state) in parent_layer_states {
        if let Some(sub_key) = name.strip_prefix(&prefix) {
            let mut ovr = state.clone();
            if let Some(existing) = merged.get(sub_key) {
                ovr.canonical_name = existing.canonical_name.clone();
            } else if let Some(orig) = child.doc.layers.get(sub_key) {
                ovr.canonical_name = orig.name.clone();
            } else if let Some((_, tail)) = state.canonical_name.rsplit_once('|') {
                if tail.eq_ignore_ascii_case(sub_key) {
                    ovr.canonical_name = tail.to_string();
                } else {
                    ovr.canonical_name = sub_key.to_string();
                }
            }
            merged.insert(sub_key.to_string(), ovr);
        }
    }
    merged
}

// Layer zero / empty layer inherits the already-visible INSERT layer inside a block definition
// via canonical `cad_kernel::effective_child_layer`.
pub(crate) fn child_visible_with_layers(
    doc: &CadDocument,
    common: &acadrust::entities::EntityCommon,
    layer_states: Option<&HashMap<String, LayerState>>,
) -> bool {
    const VISIBLE_PARENT_SENTINEL: &str = "\x00__visible_parent__";
    if common.invisible {
        return false;
    }
    let eff = cad_kernel::effective_child_layer(&common.layer, VISIBLE_PARENT_SENTINEL, 1);
    if eff == VISIBLE_PARENT_SENTINEL {
        return true;
    }
    if let Some(ls_map) = layer_states {
        return crate::doc_loader::get_ascii_ci(ls_map, eff)
            .map(|ls| ls.visible)
            .unwrap_or(true);
    }
    doc.layers
        .get(eff)
        .is_none_or(|ly| ly.is_visible() && !ly.is_frozen() && !ly.is_off())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn transform_insert_local_box_rotated_with_layers(
    doc: &CadDocument,
    ins: &acadrust::entities::Insert,
    blk_box: Option<(f64, f64, f64, f64)>,
    layer_states: Option<&HashMap<String, LayerState>>,
    xclip_index: Option<&crate::scene_ir::XClipIndex>,
    cos_a: f64,
    sin_a: f64,
    do_rot: bool,
) -> Option<(f64, f64, f64, f64)> {
    let apply_rot = |x: f64, y: f64| -> (f64, f64) {
        if do_rot { rot_xy(x, y, cos_a, sin_a) } else { (x, y) }
    };
    let mut xmin = f64::INFINITY;
    let mut ymin = f64::INFINITY;
    let mut xmax = f64::NEG_INFINITY;
    let mut ymax = f64::NEG_INFINITY;
    let mut any = false;

    if let Some((bx0, by0, bx1, by1)) = blk_box {
        let base_pt = cad_kernel::block_base_point(doc, &ins.block_name);
        let (corner_cells, _) =
            cad_kernel::expand_insert_corner_cells_se3(ins, base_pt, None, cad_kernel::MAX_MINSERT_DIM);
        let corners = [(bx0, by0), (bx1, by0), (bx1, by1), (bx0, by1)];
        for cell in corner_cells {
            for &(lx, ly) in &corners {
                let (wx, wy) = cell.mat4.apply_xy(lx, ly);
                let (rx, ry) = apply_rot(wx, wy);
                if rx.is_finite() && ry.is_finite() {
                    xmin = xmin.min(rx);
                    ymin = ymin.min(ry);
                    xmax = xmax.max(rx);
                    ymax = ymax.max(ry);
                    any = true;
                }
            }
        }
    }

    if any {
        let xclip = insert_xclip_box_wcs(doc, xclip_index, ins);
        if let Some((cx0, cy0, cx1, cy1)) = xclip {
            let (rcx0, rcy0, rcx1, rcy1) = if do_rot {
                let (mut x0, mut y0, mut x1, mut y1) =
                    (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
                for (x, y) in [(cx0, cy0), (cx1, cy0), (cx1, cy1), (cx0, cy1)] {
                    let (rx, ry) = rot_xy(x, y, cos_a, sin_a);
                    x0 = x0.min(rx);
                    y0 = y0.min(ry);
                    x1 = x1.max(rx);
                    y1 = y1.max(ry);
                }
                (x0, y0, x1, y1)
            } else {
                (cx0, cy0, cx1, cy1)
            };
            let ix0 = xmin.max(rcx0);
            let iy0 = ymin.max(rcy0);
            let ix1 = xmax.min(rcx1);
            let iy1 = ymax.min(rcy1);
            if ix1 >= ix0 && iy1 >= iy0 {
                xmin = ix0;
                ymin = iy0;
                xmax = ix1;
                ymax = iy1;
            } else {
                any = false;
                xmin = f64::INFINITY;
                ymin = f64::INFINITY;
                xmax = f64::NEG_INFINITY;
                ymax = f64::NEG_INFINITY;
            }
        }
    }

    if !ins.attributes.is_empty() {
        let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
        for att in &ins.attributes {
            if att.flags.invisible || !child_visible_with_layers(doc, &att.common, layer_states) {
                continue;
            }
            if let Some(pts) = attrib_visual_corners_2d(att, &decode_ctx) {
                for (ax, ay) in pts {
                    let (rx, ry) = apply_rot(ax, ay);
                    if rx.is_finite() && ry.is_finite() {
                        xmin = xmin.min(rx);
                        ymin = ymin.min(ry);
                        xmax = xmax.max(rx);
                        ymax = ymax.max(ry);
                        any = true;
                    }
                }
            }
        }
    }

    if any && is_finite_box((xmin, ymin, xmax, ymax)) {
        Some((xmin, ymin, xmax, ymax))
    } else {
        None
    }
}

#[derive(Clone, Copy)]
pub(crate) struct CachedBlockBbox {
    pub bbox: Option<(f64, f64, f64, f64)>,
    pub subtree_inserts: usize,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_block_bbox_rec(
    doc: &CadDocument,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
    block_name: &str,
    layer_states: &HashMap<String, LayerState>,
    xclip_index: Option<&crate::scene_ir::XClipIndex>,
    depth: usize,
    stack: &mut Vec<String>,
    memo: &mut HashMap<String, CachedBlockBbox>,
    step_budget: &mut usize,
) -> (Option<(f64, f64, f64, f64)>, usize, bool) {
    if check_block_expand(depth, block_name, stack) != BlockExpandGuard::Allow {
        return (None, 0, true);
    }
    let memo_key = block_name.to_ascii_lowercase();
    if let Some(&cached) = memo.get(&memo_key) {
        if depth.saturating_add(cached.subtree_inserts) < MAX_BLOCK_DEPTH {
            return (cached.bbox, cached.subtree_inserts, false);
        }
    }
    if *step_budget == 0 {
        return (None, 0, true);
    }
    *step_budget -= 1;

    let mut xmin = f64::INFINITY;
    let mut ymin = f64::INFINITY;
    let mut xmax = f64::NEG_INFINITY;
    let mut ymax = f64::NEG_INFINITY;
    let mut count = 0usize;
    let mut max_sub_inserts = 0usize;
    let mut incomplete = false;

    stack.push(block_name.to_string());
    if let Some(br) = cad_kernel::resolve_block_record(doc, block_name) {
        for h in &br.entity_handles {
            let Some(e) = doc.get_entity(*h) else {
                continue;
            };
            if !child_visible_with_layers(doc, e.common(), Some(layer_states)) {
                continue;
            }
            let bb_opt = match e {
                other if cad_kernel::is_insert(other) => {
                    let sub = cad_kernel::as_insert(other).unwrap();
                    let (sub_blk_box, sub_ins_depth, sub_inc) = compute_block_bbox_rec(
                        doc,
                        decode_ctx,
                        &sub.block_name,
                        layer_states,
                        xclip_index,
                        depth + 1,
                        stack,
                        memo,
                        step_budget,
                    );
                    max_sub_inserts = max_sub_inserts.max(1 + sub_ins_depth);
                    incomplete |= sub_inc;
                    transform_insert_local_box_rotated_with_layers(
                        doc,
                        sub,
                        sub_blk_box,
                        Some(layer_states),
                        xclip_index,
                        1.0,
                        0.0,
                        false,
                    )
                }
                EntityType::AttributeDefinition(_) => None,
                EntityType::Dimension(d) => {
                    let pts = dimension_bbox_points_2d(doc, e, d);
                    if pts.is_empty() {
                        None
                    } else {
                        let mut x0 = f64::INFINITY;
                        let mut y0 = f64::INFINITY;
                        let mut x1 = f64::NEG_INFINITY;
                        let mut y1 = f64::NEG_INFINITY;
                        for (px, py) in pts {
                            x0 = x0.min(px);
                            y0 = y0.min(py);
                            x1 = x1.max(px);
                            y1 = y1.max(py);
                        }
                        if is_finite_box((x0, y0, x1, y1)) {
                            Some((x0, y0, x1, y1))
                        } else {
                            None
                        }
                    }
                }
                _ => entity_raw_bbox_2d_with_ctx(e, decode_ctx),
            };
            if let Some((x0, y0, x1, y1)) = bb_opt {
                xmin = xmin.min(x0);
                ymin = ymin.min(y0);
                xmax = xmax.max(x1);
                ymax = ymax.max(y1);
                count += 1;
            }
        }
    }
    stack.pop();
    let res = if count > 0 && is_finite_box((xmin, ymin, xmax, ymax)) {
        Some((xmin, ymin, xmax, ymax))
    } else {
        None
    };
    if !incomplete {
        memo.insert(
            memo_key,
            CachedBlockBbox {
                bbox: res,
                subtree_inserts: max_sub_inserts,
            },
        );
    }
    (res, max_sub_inserts, incomplete)
}

pub(crate) fn compute_block_bboxes_with_xclip(
    doc: &CadDocument,
    layer_states: &HashMap<String, LayerState>,
    xclip_index: Option<&crate::scene_ir::XClipIndex>,
) -> HashMap<String, (f64, f64, f64, f64)> {
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
    let mut memo: HashMap<String, CachedBlockBbox> = HashMap::new();
    let mut stack: Vec<String> = Vec::with_capacity(MAX_BLOCK_DEPTH + 2);
    let mut step_budget = 65_536usize;
    let mut out = HashMap::new();
    for br in doc.block_records.iter() {
        if br.name.starts_with("*Model_Space") || br.name.starts_with("*Paper_Space") {
            continue;
        }
        let (bb_opt, _, _) = compute_block_bbox_rec(
            doc,
            &decode_ctx,
            &br.name,
            layer_states,
            xclip_index,
            0,
            &mut stack,
            &mut memo,
            &mut step_budget,
        );
        if let Some(bb) = bb_opt {
            out.insert(br.name.clone(), bb);
        }
    }
    out
}

pub(crate) fn compute_block_bboxes(
    doc: &CadDocument,
    layer_states: &HashMap<String, LayerState>,
) -> HashMap<String, (f64, f64, f64, f64)> {
    let xclip_index = crate::scene_ir::build_xclip_index(doc);
    compute_block_bboxes_with_xclip(doc, layer_states, Some(&xclip_index))
}

/// Single-source XCLIP WCS AABB adapter backed exclusively by `scene_ir::XClipIndex`.
#[inline]
pub(crate) fn insert_xclip_box_wcs(
    doc: &CadDocument,
    xclip_index: Option<&crate::scene_ir::XClipIndex>,
    ins: &acadrust::entities::Insert,
) -> Option<(f64, f64, f64, f64)> {
    let bp = cad_kernel::block_base_point(doc, &ins.block_name);
    let arr = match xclip_index {
        Some(idx) => idx.clip_box_wcs(ins, (bp.x, bp.y)),
        None => {
            if ins.common.xdictionary_handle.is_none() {
                return None;
            }
            crate::scene_ir::XClipIndex::clip_box_wcs_single(doc, ins, (bp.x, bp.y))
        }
    }?;
    Some((arr[0], arr[1], arr[2], arr[3]))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn expand_insert_boxes_rec(
    doc: &CadDocument,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
    ins: &acadrust::entities::Insert,
    layer_states: &HashMap<String, LayerState>,
    parent_layer: &str,
    parent_mat: [f64; 6], // [a, b, c, d, tx, ty]
    cos_a: f64,
    sin_a: f64,
    do_rot: bool,
    depth: usize,
    stack: &mut Vec<String>,
    out: &mut Vec<(f64, f64, f64, f64)>,
) {
    if check_block_expand(depth, &ins.block_name, stack) != BlockExpandGuard::Allow {
        return;
    }
    let Some(br) = cad_kernel::resolve_insert_block(doc, ins) else {
        return;
    };
    let eff_ins_layer = cad_kernel::effective_child_layer(&ins.common.layer, parent_layer, depth);
    let base_pt = cad_kernel::block_base_point(doc, &ins.block_name);
    let (corner_cells, _) = cad_kernel::expand_insert_corner_cells_se3(
        ins,
        base_pt,
        None,
        cad_kernel::MAX_MINSERT_DIM,
    );
    let [pa, pb, pc, pd, ptx, pty] = parent_mat;
    stack.push(ins.block_name.clone());
    for cell in corner_cells {
        let cur = cad_kernel::compose_mat2d(parent_mat, cell.mat4.to_affine2d());
        let xform = |lx: f64, ly: f64| -> (f64, f64) {
            let wx = cur[0] * lx + cur[1] * ly + cur[4];
            let wy = cur[2] * lx + cur[3] * ly + cur[5];
            if do_rot {
                rot_xy(wx, wy, cos_a, sin_a)
            } else {
                (wx, wy)
            }
        };
        for h in &br.entity_handles {
            let Some(be) = doc.get_entity(*h) else {
                continue;
            };
            if be.common().invisible {
                continue;
            }
            let be_ly =
                cad_kernel::effective_child_layer(&be.common().layer, eff_ins_layer, depth + 1);
            if !crate::doc_loader::get_ascii_ci(layer_states, be_ly)
                .map(|ls| ls.visible)
                .unwrap_or(true)
            {
                continue;
            }
            match be {
                other if cad_kernel::is_insert(other) => {
                    let sub = cad_kernel::as_insert(other).unwrap();
                    expand_insert_boxes_rec(
                        doc,
                        decode_ctx,
                        sub,
                        layer_states,
                        eff_ins_layer,
                        cur,
                        cos_a,
                        sin_a,
                        do_rot,
                        depth + 1,
                        stack,
                        out,
                    );
                }
                EntityType::AttributeDefinition(_) => {}
                _ => {
                    let raw_bb = match be {
                        EntityType::Dimension(d) => {
                            let pts = dimension_bbox_points_2d(doc, be, d);
                            if pts.is_empty() {
                                None
                            } else {
                                let mut x0 = f64::INFINITY;
                                let mut y0 = f64::INFINITY;
                                let mut x1 = f64::NEG_INFINITY;
                                let mut y1 = f64::NEG_INFINITY;
                                for (px, py) in pts {
                                    x0 = x0.min(px);
                                    y0 = y0.min(py);
                                    x1 = x1.max(px);
                                    y1 = y1.max(py);
                                }
                                if is_finite_box((x0, y0, x1, y1)) {
                                    Some((x0, y0, x1, y1))
                                } else {
                                    None
                                }
                            }
                        }
                        _ => entity_raw_bbox_2d_with_ctx(be, decode_ctx),
                    };
                    if let Some((bx0, by0, bx1, by1)) = raw_bb {
                        let corners = [(bx0, by0), (bx1, by0), (bx1, by1), (bx0, by1)];
                        let mut xmin = f64::INFINITY;
                        let mut ymin = f64::INFINITY;
                        let mut xmax = f64::NEG_INFINITY;
                        let mut ymax = f64::NEG_INFINITY;
                        for (cx, cy) in corners {
                            let (wx, wy) = xform(cx, cy);
                            xmin = xmin.min(wx);
                            ymin = ymin.min(wy);
                            xmax = xmax.max(wx);
                            ymax = ymax.max(wy);
                        }
                        if is_finite_box((xmin, ymin, xmax, ymax)) {
                            out.push((xmin, ymin, xmax, ymax));
                        }
                    }
                }
            }
        }
    }
    // Include visible attached ATTRIB entities (in parent_mat coordinate space, matching scene_ir)
    for att in &ins.attributes {
        if att.flags.invisible || att.common.invisible {
            continue;
        }
        let att_ly =
            cad_kernel::effective_child_layer(&att.common.layer, eff_ins_layer, depth + 1);
        if !crate::doc_loader::get_ascii_ci(layer_states, att_ly)
            .map(|ls| ls.visible)
            .unwrap_or(true)
        {
            continue;
        }
        if let Some(corners) = attrib_visual_corners_2d(att, decode_ctx) {
            let mut xmin = f64::INFINITY;
            let mut ymin = f64::INFINITY;
            let mut xmax = f64::NEG_INFINITY;
            let mut ymax = f64::NEG_INFINITY;
            for (cx, cy) in corners {
                let wx = pa * cx + pb * cy + ptx;
                let wy = pc * cx + pd * cy + pty;
                let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
                xmin = xmin.min(rx);
                ymin = ymin.min(ry);
                xmax = xmax.max(rx);
                ymax = ymax.max(ry);
            }
            if is_finite_box((xmin, ymin, xmax, ymax)) {
                out.push((xmin, ymin, xmax, ymax));
            }
        }
    }
    stack.pop();
}

pub(crate) fn expand_insert_boxes_for_smart_bbox(
    doc: &CadDocument,
    ins: &acadrust::entities::Insert,
    layer_states: &HashMap<String, LayerState>,
    cos_a: f64,
    sin_a: f64,
    do_rot: bool,
    depth: usize,
    out: &mut Vec<(f64, f64, f64, f64)>,
) {
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
    let mut stack = Vec::new();
    expand_insert_boxes_rec(
        doc,
        &decode_ctx,
        ins,
        layer_states,
        "",
        [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        cos_a,
        sin_a,
        do_rot,
        depth,
        &mut stack,
        out,
    );
}

// The native multi-leader bounds only include control points. Include the
// displayed text as visual extents, never as additional leader vertices.
pub(crate) fn leader_text_box(
    ml: &acadrust::entities::MultiLeader,
    text: &str,
) -> Option<[(f64, f64); 4]> {
    let h = ml.context.text_height.abs();
    if text.is_empty() || h == 0. || !h.is_finite() {
        return None;
    }
    let p = ml.context.text_location;
    let w = text
        .lines()
        .map(|s| estimate_cad_text_width(s, h, 1.))
        .fold(h, f64::max)
        .max(ml.context.text_width);
    let half = h * text.lines().count() as f64 * 0.85;
    Some([
        (p.x, p.y - half),
        (p.x + w, p.y - half),
        (p.x + w, p.y + half),
        (p.x, p.y + half),
    ])
}

pub(crate) fn entity_bbox_rotated(
    doc: &CadDocument,
    e: &EntityType,
    blk_bboxes: &HashMap<String, (f64, f64, f64, f64)>,
    cos_a: f64,
    sin_a: f64,
    do_rot: bool,
) -> Option<(f64, f64, f64, f64)> {
    entity_bbox_rotated_indexed(doc, e, blk_bboxes, None, cos_a, sin_a, do_rot)
}

/// Apply the annotation context in world coordinates, before UCS normalization.
#[allow(clippy::too_many_arguments)]
pub(crate) fn annotated_entity_bbox(
    doc: &CadDocument,
    e: &EntityType,
    blk_bboxes: &HashMap<String, (f64, f64, f64, f64)>,
    xclip_index: &crate::scene_ir::XClipIndex,
    anno: &crate::scene_ir::SceneMat2D,
    cos_a: f64,
    sin_a: f64,
    do_rot: bool,
) -> Option<(f64, f64, f64, f64)> {
    if anno.is_identity() {
        return entity_bbox_rotated_indexed(doc, e, blk_bboxes, Some(xclip_index), cos_a, sin_a, do_rot);
    }
    let ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
    let corners = match e {
        EntityType::Text(t) => text_visual_corners_2d(t, &ctx),
        EntityType::MText(m) => mtext_visual_corners_2d(m, &ctx),
        _ => {
            let (l, b, r, t) = entity_bbox_rotated_indexed(
                doc, e, blk_bboxes, Some(xclip_index), 1.0, 0.0, false,
            )?;
            Some([(l, b), (r, b), (r, t), (l, t)])
        }
    };
    let mat = [anno.a, anno.b, anno.c, anno.d, anno.tx, anno.ty];
    visual_corners_aabb_xf(corners, Some(mat), do_rot, cos_a, sin_a)
        .map(|[l, b, r, t]| (l, b, r, t))
}

pub(crate) fn entity_bbox_rotated_indexed(
    doc: &CadDocument,
    e: &EntityType,
    blk_bboxes: &HashMap<String, (f64, f64, f64, f64)>,
    xclip_index: Option<&crate::scene_ir::XClipIndex>,
    cos_a: f64,
    sin_a: f64,
    do_rot: bool,
) -> Option<(f64, f64, f64, f64)> {
    entity_bbox_rotated_indexed_with_layers(
        doc,
        e,
        blk_bboxes,
        None,
        xclip_index,
        cos_a,
        sin_a,
        do_rot,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn entity_bbox_rotated_indexed_with_layers(
    doc: &CadDocument,
    e: &EntityType,
    blk_bboxes: &HashMap<String, (f64, f64, f64, f64)>,
    layer_states: Option<&HashMap<String, LayerState>>,
    xclip_index: Option<&crate::scene_ir::XClipIndex>,
    cos_a: f64,
    sin_a: f64,
    do_rot: bool,
) -> Option<(f64, f64, f64, f64)> {
    let apply_r = |x: f64, y: f64| -> (f64, f64) {
        if do_rot {
            rot_xy(x, y, cos_a, sin_a)
        } else {
            (x, y)
        }
    };
    let box_of_pts = |pts: &[(f64, f64)]| -> Option<(f64, f64, f64, f64)> {
        point_bounds(pts.iter().map(|&(x, y)| apply_r(x, y)))
    };

    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
    match e {
        EntityType::Text(t) => {
            return text_visual_corners_2d(t, &decode_ctx).and_then(|pts| box_of_pts(&pts));
        }
        EntityType::MText(m) => {
            return mtext_visual_corners_2d(m, &decode_ctx).and_then(|pts| box_of_pts(&pts));
        }
        EntityType::MultiLeader(ml) => {
            use acadrust::entities::LeaderContentType;
            let mut pts: Vec<(f64, f64)> = Vec::new();
            let is_block = matches!(ml.content_type, LeaderContentType::Block);
            let is_none = matches!(ml.content_type, LeaderContentType::None);
            if !is_block && !is_none {
                let text = decode_ctx.strip_mtext(&ml.context.text_string, "");
                let has_text = ml.context.has_text_contents || !text.is_empty();
                if has_text {
                    let p = ml.context.text_location;
                    pts.push((p.x, p.y));
                    if let Some(bounds) = leader_text_box(ml, &text) {
                        pts.extend_from_slice(&bounds);
                    }
                }
            } else if is_block
                && (ml.context.has_block_contents || ml.context.block_content_handle.is_some())
            {
                let p = ml.context.block_content_location;
                pts.push((p.x, p.y));
            }
            for root in &ml.context.leader_roots {
                let p = root.connection_point;
                let has_lines = root.lines.iter().any(|l| !l.points.is_empty());
                let dir_len = root.direction.x.hypot(root.direction.y);
                let has_landing = root.landing_distance.is_finite()
                    && root.landing_distance.abs() > 1e-6
                    && dir_len.is_finite()
                    && dir_len > 1e-9;
                if has_lines || has_landing {
                    pts.push((p.x, p.y));
                }
                if has_landing {
                    pts.push((
                        p.x + root.direction.x * root.landing_distance,
                        p.y + root.direction.y * root.landing_distance,
                    ));
                }
                for line in &root.lines {
                    pts.extend(line.points.iter().map(|p| (p.x, p.y)));
                }
            }
            return box_of_pts(&pts);
        }
        EntityType::Dimension(d) => {
            let pts = dimension_bbox_points_2d(doc, e, d);
            return box_of_pts(&pts);
        }
        other if cad_kernel::is_insert(other) => {
            let ins = cad_kernel::as_insert(other).unwrap();
            // Exact 3D Mat4 leaf-level traversal for small/moderate blocks (<= 2048 leaf entities)
            // eliminates cascaded rotated-AABB 41.4% bloat on sheared/rotated circles & geometry (`V6-08`),
            // falling back to cached block AABBs only for giant blocks.
            let base_rot = if do_rot {
                crate::transform::Mat4::rotation_z(sin_a.atan2(cos_a))
            } else {
                crate::transform::Mat4::IDENTITY
            };
            let mut visited_leaf_budget = 2048usize;
            let mut exact_stack: Vec<String> = Vec::with_capacity(MAX_BLOCK_DEPTH + 2);
            match exact_insert_bbox_mat4_with_clips(
                doc,
                ins,
                &base_rot,
                layer_states,
                xclip_index,
                &[],
                &mut exact_stack,
                &mut visited_leaf_budget,
                0,
            ) {
                ExactInsertBbox::Computed(opt) => return opt,
                ExactInsertBbox::Fallback => {}
            }
            let blk_box_opt = blk_bboxes
                .get(&ins.block_name)
                .or_else(|| {
                    blk_bboxes
                        .iter()
                        .find_map(|(k, v)| k.eq_ignore_ascii_case(&ins.block_name).then_some(v))
                })
                .copied();
            return transform_insert_local_box_rotated_with_layers(
                doc,
                ins,
                blk_box_opt,
                layer_states,
                xclip_index,
                cos_a,
                sin_a,
                do_rot,
            );
        }
        EntityType::Line(l) if do_rot => {
            return box_of_pts(&[(l.start.x, l.start.y), (l.end.x, l.end.y)]);
        }
        EntityType::LwPolyline(lp) if do_rot => {
            return bulge_poly_bounds(
                lp.vertices.iter().map(|v| ([v.location.x, v.location.y], v.bulge)),
                lp.is_closed, lp.normal, lp.elevation,
                &crate::transform::Mat4::rotation_z(sin_a.atan2(cos_a)),
            );
        }
        EntityType::Polyline2D(p) if do_rot => {
            return bulge_poly_bounds(
                p.vertices.iter().map(|v| ([v.location.x, v.location.y], v.bulge)),
                p.flags.is_closed(), p.normal, p.elevation,
                &crate::transform::Mat4::rotation_z(sin_a.atan2(cos_a)),
            );
        }
        EntityType::Polyline3D(p) if do_rot => {
            let pts: Vec<(f64, f64)> = p.vertices.iter().map(|v| (v.position.x, v.position.y)).collect();
            return box_of_pts(&pts);
        }
        EntityType::Polyline(p) if do_rot => {
            let pts: Vec<(f64, f64)> = p.vertices.iter().map(|v| (v.location.x, v.location.y)).collect();
            return box_of_pts(&pts);
        }
        EntityType::Circle(_) | EntityType::Arc(_) | EntityType::Ellipse(_) if do_rot => {
            let m = crate::transform::Mat4::from_affine2d([cos_a, -sin_a, sin_a, cos_a, 0.0, 0.0]);
            return match e {
                EntityType::Circle(c) => m.transform_circle_bbox_xy(c.center, c.radius, c.normal),
                EntityType::Arc(a) => m.transform_arc_bbox_xy(a.center, a.radius, a.start_angle, a.end_angle, a.normal),
                EntityType::Ellipse(el) => m.project_ellipse(el)?.bbox(),
                _ => unreachable!(),
            };
        }
        EntityType::Hatch(h) if do_rot => {
            return point_bounds(hatch_boundary_points_2d(h).map(|(x, y)| apply_r(x, y)));
        }
        EntityType::Spline(sp) if do_rot => {
            return spline_bbox(sp, crate::transform::Mat4::rotation_z(sin_a.atan2(cos_a)));
        }
        EntityType::Solid(s) if do_rot => {
            let pts = [
                cad_kernel::transform::ocs_to_wcs_2d(s.normal, s.first_corner.x, s.first_corner.y, s.first_corner.z),
                cad_kernel::transform::ocs_to_wcs_2d(s.normal, s.second_corner.x, s.second_corner.y, s.second_corner.z),
                cad_kernel::transform::ocs_to_wcs_2d(s.normal, s.third_corner.x, s.third_corner.y, s.third_corner.z),
                cad_kernel::transform::ocs_to_wcs_2d(s.normal, s.fourth_corner.x, s.fourth_corner.y, s.fourth_corner.z),
            ];
            return box_of_pts(&pts);
        }
        _ => {}
    }

    let raw = entity_raw_bbox_2d_with_ctx(e, &decode_ctx)?;
    if !do_rot {
        return Some(raw);
    }
    box_of_pts(&[(raw.0, raw.1), (raw.2, raw.1), (raw.2, raw.3), (raw.0, raw.3)])
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SmartBBoxResult {
    pub sheet: (f64, f64, f64, f64),
    pub extents: (f64, f64, f64, f64),
    pub outliers_excluded: usize,
}

#[inline]
pub(crate) fn is_text_like_entity(e: &EntityType) -> bool {
    matches!(
        e,
        EntityType::Text(_)
            | EntityType::MText(_)
            | EntityType::AttributeDefinition(_)
            | EntityType::AttributeEntity(_)
    )
}

pub(crate) fn compute_smart_bbox_rs(boxes: &[(f64, f64, f64, f64)]) -> Option<BBoxDict> {
    compute_smart_bbox_unrounded_rs(boxes)
        .map(|(xmin, ymin, xmax, ymax)| BBoxDict::from_bounds(xmin, ymin, xmax, ymax))
}

pub(crate) fn compute_smart_bbox_unrounded_rs(
    boxes: &[(f64, f64, f64, f64)],
) -> Option<(f64, f64, f64, f64)> {
    compute_smart_bbox_with_stats(boxes).map(|r| r.sheet)
}

pub(crate) fn compute_smart_bbox_unrounded_with_kinds(
    boxes: &[(f64, f64, f64, f64)],
    text_like: Option<&[bool]>,
) -> Option<(f64, f64, f64, f64)> {
    compute_smart_bbox_with_stats_and_kinds(boxes, text_like).map(|r| r.sheet)
}

pub(crate) fn compute_smart_bbox_with_stats(
    boxes: &[(f64, f64, f64, f64)],
) -> Option<SmartBBoxResult> {
    compute_smart_bbox_with_stats_and_kinds(boxes, None)
}

pub(crate) fn compute_smart_bbox_with_stats_and_kinds(
    boxes: &[(f64, f64, f64, f64)],
    text_like: Option<&[bool]>,
) -> Option<SmartBBoxResult> {
    use rstar::primitives::{GeomWithData, Rectangle};
    use rstar::{RTree, AABB};

    if boxes.is_empty() {
        return None;
    }
    let mut raw_xmin = f64::INFINITY;
    let mut raw_ymin = f64::INFINITY;
    let mut raw_xmax = f64::NEG_INFINITY;
    let mut raw_ymax = f64::NEG_INFINITY;
    for &(x0, y0, x1, y1) in boxes {
        raw_xmin = raw_xmin.min(x0);
        raw_ymin = raw_ymin.min(y0);
        raw_xmax = raw_xmax.max(x1);
        raw_ymax = raw_ymax.max(y1);
    }
    let extents = (raw_xmin, raw_ymin, raw_xmax, raw_ymax);
    let n = boxes.len();
    if n < 3 {
        return Some(SmartBBoxResult {
            sheet: extents,
            extents,
            outliers_excluded: 0,
        });
    }

    let mut excluded_mask = vec![false; n];
    let mut fallback_main_bb = extents;

    if n >= 8 {
        // Rotation-invariant isolated far-outlier filter:
        // 1) Measure median entity diagonal span & dense P10..P90 core diagonal.
        // 2) Cluster entities into 2D connected components via R*-Tree.
        // 3) Reject ONLY tiny isolated dots/slivers (`diag < median_entity_span * 0.05`) that lie
        //    `> 8 * main_cluster_diag` outside the main cluster. Any continuous geometry or rotated
        //    frame border (even rotated 35 deg or spanning 85% blank space) is 100% preserved.
        let mut diags: Vec<f64> = Vec::with_capacity(n);
        let mut pts_x: Vec<f64> = Vec::with_capacity(n * 2);
        let mut pts_y: Vec<f64> = Vec::with_capacity(n * 2);
        for &(x0, y0, x1, y1) in boxes {
            let d = (x1 - x0).hypot(y1 - y0);
            if d.is_finite() && d > 1e-9 {
                diags.push(d);
            }
            pts_x.push(x0);
            pts_x.push(x1);
            pts_y.push(y0);
            pts_y.push(y1);
        }
        let median_entity_span = if diags.is_empty() {
            1e-6
        } else {
            diags.sort_by(|a, b| a.total_cmp(b));
            diags[diags.len() / 2]
        };

        pts_x.sort_by(|a, b| a.total_cmp(b));
        pts_y.sort_by(|a, b| a.total_cmp(b));
        let p25_x = pts_x[pts_x.len() / 4];
        let p75_x = pts_x[((pts_x.len() * 3) / 4).min(pts_x.len() - 1)];
        let p25_y = pts_y[pts_y.len() / 4];
        let p75_y = pts_y[((pts_y.len() * 3) / 4).min(pts_y.len() - 1)];
        let core_diag = (p75_x - p25_x).hypot(p75_y - p25_y).max(median_entity_span);

        let cluster_tol = (core_diag * 0.25).max(median_entity_span * 10.0).max(1e-6);
        let cell_sz = (cluster_tol * 0.25).max(1e-6);
        struct SeedAcc {
            count: usize,
            bb: (f64, f64, f64, f64),
        }
        let mut seed_map: HashMap<(u8, i64, i64, i64, i64), usize> = HashMap::new();
        let mut seeds: Vec<SeedAcc> = Vec::new();
        let mut box_to_seed: Vec<usize> = Vec::with_capacity(n);
        let q_cell = |v: f64| -> i64 { (v / cell_sz).floor().clamp(-1e12, 1e12) as i64 };
        for &(x0, y0, x1, y1) in boxes {
            let key = if (x1 - x0).max(y1 - y0) <= cell_sz {
                let cx = 0.5 * (x0 + x1);
                let cy = 0.5 * (y0 + y1);
                (0u8, q_cell(cx), q_cell(cy), 0i64, 0i64)
            } else {
                (1u8, q_cell(x0), q_cell(y0), q_cell(x1), q_cell(y1))
            };
            let sid = match seed_map.get(&key) {
                Some(&idx) => {
                    let s = &mut seeds[idx];
                    s.count += 1;
                    s.bb.0 = s.bb.0.min(x0);
                    s.bb.1 = s.bb.1.min(y0);
                    s.bb.2 = s.bb.2.max(x1);
                    s.bb.3 = s.bb.3.max(y1);
                    idx
                }
                None => {
                    let idx = seeds.len();
                    seed_map.insert(key, idx);
                    seeds.push(SeedAcc {
                        count: 1,
                        bb: (x0, y0, x1, y1),
                    });
                    idx
                }
            };
            box_to_seed.push(sid);
        }
        let m = seeds.len();
        let rt_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = seeds
            .iter()
            .enumerate()
            .map(|(i, s)| {
                GeomWithData::new(Rectangle::from_corners([s.bb.0, s.bb.1], [s.bb.2, s.bb.3]), i)
            })
            .collect();
        let rt = RTree::bulk_load(rt_items);
        let mut groups = crate::components::UnionFind::new(m);
        for (i, s) in seeds.iter().enumerate() {
            let (x0, y0, x1, y1) = s.bb;
            let env = AABB::from_corners(
                [x0 - cluster_tol, y0 - cluster_tol],
                [x1 + cluster_tol, y1 + cluster_tol],
            );
            for hit in rt.locate_in_envelope_intersecting(env) {
                let j = hit.data;
                if j > i {
                    groups.union(i, j);
                }
            }
        }

        let labels = groups.into_labeling();
        struct CompBox {
            count: usize,
            bb: (f64, f64, f64, f64),
        }
        let mut comps = std::collections::BTreeMap::<usize, CompBox>::new();
        for (i, s) in seeds.iter().enumerate() {
            let root = labels[i];
            let ent = comps.entry(root).or_insert(CompBox {
                count: 0,
                bb: s.bb,
            });
            ent.count += s.count;
            ent.bb.0 = ent.bb.0.min(s.bb.0);
            ent.bb.1 = ent.bb.1.min(s.bb.1);
            ent.bb.2 = ent.bb.2.max(s.bb.2);
            ent.bb.3 = ent.bb.3.max(s.bb.3);
        }

        let (main_count, main_bb) = comps
            .values()
            .max_by(|a, b| {
                a.count.cmp(&b.count).then_with(|| {
                    let aa = (a.bb.2 - a.bb.0) * (a.bb.3 - a.bb.1);
                    let ba = (b.bb.2 - b.bb.0) * (b.bb.3 - b.bb.1);
                    aa.total_cmp(&ba)
                })
            })
            .map(|c| (c.count, c.bb))
            .unwrap_or((n, (p25_x, p25_y, p75_x, p75_y)));
        fallback_main_bb = main_bb;
        let main_cluster_diag = (main_bb.2 - main_bb.0)
            .hypot(main_bb.3 - main_bb.1)
            .max(core_diag)
            .max(1e-6);

        let rect_dist = |b: (f64, f64, f64, f64), m: (f64, f64, f64, f64)| -> f64 {
            let dx = (m.0 - b.2).max(0.0).max(b.0 - m.2);
            let dy = (m.1 - b.3).max(0.0).max(b.1 - m.3);
            dx.hypot(dy)
        };

        let tiny_diag_thresh = median_entity_span * 0.05;
        let far_dist_thresh = 8.0 * main_cluster_diag;
        let remote_island_thresh = 20.0 * main_cluster_diag;

        for (i, &(x0, y0, x1, y1)) in boxes.iter().enumerate() {
            let root = labels[box_to_seed[i]];
            let comp = &comps[&root];
            let d = (x1 - x0).hypot(y1 - y0);
            let is_tiny_far =
                d < tiny_diag_thresh && rect_dist((x0, y0, x1, y1), main_bb) > far_dist_thresh;
            let is_remote_stray_island = comp.count <= 2
                && comp.count * 8 <= main_count
                && rect_dist(comp.bb, main_bb) > remote_island_thresh;
            if is_tiny_far || is_remote_stray_island {
                excluded_mask[i] = true;
            }
        }
    }

    // Single-entity giant-blowup outlier guard (O(N), works even on small drawings with N >= 3,
    // e.g. a single giant_text_height=1e9 overlapping the origin). Only excludes a lone extreme
    // entity that inflates the sheet bbox area by >100x AND linear span by >10x.
    for _ in 0..4 {
        let mut active_cnt = 0usize;
        let mut min_x = (f64::INFINITY, usize::MAX);
        let mut min_x2 = f64::INFINITY;
        let mut min_y = (f64::INFINITY, usize::MAX);
        let mut min_y2 = f64::INFINITY;
        let mut max_x = (f64::NEG_INFINITY, usize::MAX);
        let mut max_x2 = f64::NEG_INFINITY;
        let mut max_y = (f64::NEG_INFINITY, usize::MAX);
        let mut max_y2 = f64::NEG_INFINITY;

        for (i, &(x0, y0, x1, y1)) in boxes.iter().enumerate() {
            if excluded_mask[i] {
                continue;
            }
            active_cnt += 1;
            if x0 < min_x.0 {
                min_x2 = min_x.0;
                min_x = (x0, i);
            } else if x0 < min_x2 {
                min_x2 = x0;
            }
            if y0 < min_y.0 {
                min_y2 = min_y.0;
                min_y = (y0, i);
            } else if y0 < min_y2 {
                min_y2 = y0;
            }
            if x1 > max_x.0 {
                max_x2 = max_x.0;
                max_x = (x1, i);
            } else if x1 > max_x2 {
                max_x2 = x1;
            }
            if y1 > max_y.0 {
                max_y2 = max_y.0;
                max_y = (y1, i);
            } else if y1 > max_y2 {
                max_y2 = y1;
            }
        }
        if active_cnt < 3 {
            break;
        }
        let full_w = (max_x.0 - min_x.0).max(0.0);
        let full_h = (max_y.0 - min_y.0).max(0.0);
        let full_diag = full_w.hypot(full_h);
        if !full_diag.is_finite() || full_diag <= 1e-6 {
            break;
        }
        let full_area =
            full_w.max(full_diag * 1e-3).max(1e-6) * full_h.max(full_diag * 1e-3).max(1e-6);

        let mut cands = [min_x.1, min_y.1, max_x.1, max_y.1];
        cands.sort_unstable();
        let mut worst: Option<(usize, f64)> = None;
        let mut prev_c = usize::MAX;
        for c in cands {
            if c == usize::MAX || c == prev_c {
                continue;
            }
            prev_c = c;
            let rx0 = if c == min_x.1 { min_x2 } else { min_x.0 };
            let ry0 = if c == min_y.1 { min_y2 } else { min_y.0 };
            let rx1 = if c == max_x.1 { max_x2 } else { max_x.0 };
            let ry1 = if c == max_y.1 { max_y2 } else { max_y.0 };
            if !(rx0.is_finite() && ry0.is_finite() && rx1.is_finite() && ry1.is_finite()) {
                continue;
            }
            let rw = (rx1 - rx0).max(0.0);
            let rh = (ry1 - ry0).max(0.0);
            let rdiag = rw.hypot(rh);
            if rdiag <= 1e-6 {
                continue;
            }
            let rarea = rw.max(rdiag * 1e-3).max(1e-6) * rh.max(rdiag * 1e-3).max(1e-6);
            let area_ratio = full_area / rarea;
            let diag_ratio = full_diag / rdiag;
            if area_ratio > 100.0 && diag_ratio > 10.0 {
                // Never eject a legitimate non-text outer drawing border that strictly encloses
                // the remaining sparse sheet contents (Issue #6.16); still eject giant corrupted
                // TEXT/MTEXT/ATTRIB (e.g. height=1e9) or stray far-away geometry outside the sheet.
                let (cx0, cy0, cx1, cy1) = boxes[c];
                let tol = (rdiag * 1e-6).max(1e-6);
                let encloses_rest =
                    cx0 <= rx0 + tol && cy0 <= ry0 + tol && cx1 >= rx1 - tol && cy1 >= ry1 - tol;
                let is_text = text_like
                    .and_then(|flags| flags.get(c).copied())
                    .unwrap_or(false);
                if encloses_rest && !is_text {
                    continue;
                }
                if worst.map(|(_, r)| area_ratio > r).unwrap_or(true) {
                    worst = Some((c, area_ratio));
                }
            }
        }
        if let Some((idx, _)) = worst {
            excluded_mask[idx] = true;
        } else {
            break;
        }
    }

    let mut xmin = f64::INFINITY;
    let mut ymin = f64::INFINITY;
    let mut xmax = f64::NEG_INFINITY;
    let mut ymax = f64::NEG_INFINITY;
    let mut kept = 0usize;
    let mut excluded = 0usize;
    for (i, &(x0, y0, x1, y1)) in boxes.iter().enumerate() {
        if excluded_mask[i] {
            excluded += 1;
            continue;
        }
        xmin = xmin.min(x0);
        ymin = ymin.min(y0);
        xmax = xmax.max(x1);
        ymax = ymax.max(y1);
        kept += 1;
    }
    let sheet = if kept == 0 || (xmax - xmin) < 1e-9 || (ymax - ymin) < 1e-9 {
        fallback_main_bb
    } else {
        (xmin, ymin, xmax, ymax)
    };
    Some(SmartBBoxResult {
        sheet,
        extents,
        outliers_excluded: excluded,
    })
}

fn spline_bbox(
    sp: &acadrust::entities::Spline,
    m: crate::transform::Mat4,
) -> Option<(f64, f64, f64, f64)> {
    let trace = crate::curves::trace_spline(sp, |p| {
        let (x, y) = m.apply_xyz_xy(p.x, p.y, p.z);
        acadrust::types::Vector3::new(x, y, 0.0)
    }).ok()?;
    trace.parts.iter().flat_map(|part| &part.points)
        .map(|p| (p.x, p.y, p.x, p.y))
        .reduce(|a, b| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)))
}

/// True Cox-de Boor NURBS + chord-length C² cubic fit-point spline evaluator.
/// Delegates to the single canonical implementation in [`crate::curves`].
pub fn eval_spline_2d(sp: &acadrust::entities::Spline) -> Vec<(f64, f64)> {
    crate::curves::eval_spline_2d(sp)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum ExactInsertBbox {
    /// Traversal completed within budget: `Some(bb)` when at least one entity/ATTRIB survived
    /// visibility & active `XCLIP`s, `None` when genuinely empty / all frozen / all clipped out.
    Computed(Option<(f64, f64, f64, f64)>),
    /// Exceeded leaf/grid/depth budget, hit a cycle/XREF, or encountered complex leaf types
    /// (`TEXT`, `TABLE`, etc.) requiring cached `blk_bboxes` fallback.
    Fallback,
}

/// Exact leaf-level 3D `Mat4` bounding-box evaluator for `INSERT` hierarchies within a leaf budget.
#[allow(clippy::too_many_arguments)]
pub(crate) fn exact_insert_bbox_mat4_with_clips(
    doc: &CadDocument,
    ins: &acadrust::entities::Insert,
    parent_mat: &crate::transform::Mat4,
    layer_states: Option<&HashMap<String, LayerState>>,
    xclip_index: Option<&crate::scene_ir::XClipIndex>,
    clips: &[crate::scene_ir::ActiveClip],
    stack: &mut Vec<String>,
    leaf_budget: &mut usize,
    depth: usize,
) -> ExactInsertBbox {
    if *leaf_budget == 0 {
        return ExactInsertBbox::Fallback;
    }
    match check_block_expand(depth, &ins.block_name, stack) {
        BlockExpandGuard::Allow => {}
        BlockExpandGuard::EmptyName
        | BlockExpandGuard::DepthExceeded
        | BlockExpandGuard::CycleDetected => {
            return ExactInsertBbox::Computed(None);
        }
    }
    let Some(br) = cad_kernel::resolve_insert_block(doc, ins) else {
        return ExactInsertBbox::Computed(None);
    };
    if crate::fidelity_ext::is_xref_block(br) {
        return ExactInsertBbox::Fallback;
    }

    let (rows, cols, _) = cad_kernel::minsert_grid_dims(ins, cad_kernel::MAX_MINSERT_DIM);
    if (cols as usize).saturating_mul(rows as usize) > 16 || br.entity_handles.len() > *leaf_budget {
        return ExactInsertBbox::Fallback;
    }
    stack.push(ins.block_name.clone());

    let mut xmin = f64::INFINITY;
    let mut ymin = f64::INFINITY;
    let mut xmax = f64::NEG_INFINITY;
    let mut ymax = f64::NEG_INFINITY;
    let mut any = false;
    let mut overflowed = false;

    macro_rules! push_raw_box {
        ($b:expr) => {{
            let b = $b;
            if is_finite_box(b) {
                xmin = xmin.min(b.0);
                ymin = ymin.min(b.1);
                xmax = xmax.max(b.2);
                ymax = ymax.max(b.3);
                any = true;
            }
        }};
    }
    macro_rules! push_clipped_box {
        ($b:expr, $clips:expr) => {{
            let mut cur = $b;
            if is_finite_box(cur) {
                let mut ok = true;
                for c in $clips {
                    match c.clamp_box(cur) {
                        Some(nb) => cur = nb,
                        None => {
                            ok = false;
                            break;
                        }
                    }
                }
                if ok {
                    push_raw_box!(cur);
                }
            }
        }};
    }
    macro_rules! push_clipped_xy {
        ($x:expr, $y:expr, $clips:expr) => {{
            let (x, y) = ($x, $y);
            if x.is_finite() && y.is_finite() && $clips.iter().all(|c: &crate::scene_ir::ActiveClip| c.passes(x, y)) {
                xmin = xmin.min(x);
                ymin = ymin.min(y);
                xmax = xmax.max(x);
                ymax = ymax.max(y);
                any = true;
            }
        }};
    }

    let owned_single_clip = if xclip_index.is_none() && ins.common.xdictionary_handle.is_some() {
        crate::scene_ir::XClipIndex::resolve_single_clip(doc, ins)
    } else {
        None
    };
    let local_clip = xclip_index
        .and_then(|idx| idx.get(ins))
        .or(owned_single_clip.as_ref());

    let base_pt = cad_kernel::block_base_point(doc, &ins.block_name);
    let (cells, _) =
        cad_kernel::expand_insert_cells_se3(ins, base_pt, None, cad_kernel::MAX_MINSERT_DIM);
    let mut cell_clips = clips.to_vec();
    for cell in cells {
        let cell_m = parent_mat.mul(&cell.mat4);
        cell_clips.truncate(clips.len());
        if let Some(clip) = local_clip {
            cell_clips.push(crate::scene_ir::ActiveClip::new(
                clip.placed(|x, y| cell_m.apply_xy(x, y)),
                clip.inverted,
            ));
        }
        for h in &br.entity_handles {
            if *leaf_budget == 0 {
                overflowed = true;
                break;
            }
            let Some(e) = doc.get_entity(*h) else {
                continue;
            };
            if !child_visible_with_layers(doc, e.common(), layer_states) {
                continue;
            }
            match e {
                EntityType::AttributeDefinition(_) => {}
                other if cad_kernel::is_insert(other) => {
                    let sub = cad_kernel::as_insert(other).unwrap();
                    match exact_insert_bbox_mat4_with_clips(
                        doc,
                        sub,
                        &cell_m,
                        layer_states,
                        xclip_index,
                        &cell_clips,
                        stack,
                        leaf_budget,
                        depth + 1,
                    ) {
                        ExactInsertBbox::Computed(Some(sub_bb)) => push_raw_box!(sub_bb),
                        ExactInsertBbox::Computed(None) => {}
                        ExactInsertBbox::Fallback => {
                            stack.pop();
                            return ExactInsertBbox::Fallback;
                        }
                    }
                }
                EntityType::Circle(ci) => {
                    *leaf_budget = leaf_budget.saturating_sub(1);
                    if let Some(b) = cell_m.transform_circle_bbox_xy(ci.center, ci.radius, ci.normal) {
                        push_clipped_box!(b, &cell_clips);
                    }
                }
                EntityType::Arc(ar) => {
                    *leaf_budget = leaf_budget.saturating_sub(1);
                    if let Some(b) = cell_m.transform_arc_bbox_xy(
                        ar.center,
                        ar.radius,
                        ar.start_angle,
                        ar.end_angle,
                        ar.normal,
                    ) {
                        push_clipped_box!(b, &cell_clips);
                    }
                }
                EntityType::Ellipse(el) => {
                    *leaf_budget = leaf_budget.saturating_sub(1);
                    if let Some(b) = cell_m.transform_ellipse_bbox_xy(
                        el.center,
                        el.major_axis,
                        el.minor_axis_ratio,
                        el.normal,
                        el.start_parameter,
                        el.end_parameter,
                    ) {
                        push_clipped_box!(b, &cell_clips);
                    }
                }
                EntityType::Hatch(hatch) if !hatch.is_mpolygon => {
                    *leaf_budget = leaf_budget.saturating_sub(1);
                    let plane = hatch_plane(hatch, &cell_m);
                    let mut hx0 = f64::INFINITY;
                    let mut hy0 = f64::INFINITY;
                    let mut hx1 = f64::NEG_INFINITY;
                    let mut hy1 = f64::NEG_INFINITY;
                    for [x, y] in hatch_boundary_loops(&hatch.paths, &plane, usize::MAX).into_iter().flatten() {
                        if x.is_finite() && y.is_finite() {
                            hx0 = hx0.min(x);
                            hy0 = hy0.min(y);
                            hx1 = hx1.max(x);
                            hy1 = hy1.max(y);
                        }
                    }
                    push_clipped_box!((hx0, hy0, hx1, hy1), &cell_clips);
                }
                EntityType::Line(l) => {
                    *leaf_budget = leaf_budget.saturating_sub(1);
                    let (x0, y0) = cell_m.apply_xyz_xy(l.start.x, l.start.y, l.start.z);
                    let (x1, y1) = cell_m.apply_xyz_xy(l.end.x, l.end.y, l.end.z);
                    if cell_clips.is_empty() {
                        push_raw_box!((x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)));
                    } else if let Some(sb) =
                        crate::scene_ir::ActiveClip::clip_segments_bbox(&cell_clips, (x0, y0), (x1, y1))
                    {
                        push_raw_box!(sb);
                    }
                }
                EntityType::LwPolyline(pl) => {
                    *leaf_budget = leaf_budget.saturating_sub(1);
                    if let Some(b) = bulge_poly_bounds(
                        pl.vertices.iter().map(|v| ([v.location.x, v.location.y], v.bulge)),
                        pl.is_closed, pl.normal, pl.elevation, &cell_m,
                    ) {
                        push_clipped_box!(b, &cell_clips);
                    }
                }
                EntityType::Polyline2D(pl) => {
                    *leaf_budget = leaf_budget.saturating_sub(1);
                    if let Some(b) = bulge_poly_bounds(
                        pl.vertices.iter().map(|v| ([v.location.x, v.location.y], v.bulge)),
                        pl.flags.is_closed(), pl.normal, pl.elevation, &cell_m,
                    ) {
                        push_clipped_box!(b, &cell_clips);
                    }
                }
                EntityType::Spline(sp) => {
                    *leaf_budget = leaf_budget.saturating_sub(1);
                    if let Some(bounds) = spline_bbox(sp, cell_m) {
                        push_clipped_box!(bounds, &cell_clips);
                    }
                }
                EntityType::Point(p) => {
                    *leaf_budget = leaf_budget.saturating_sub(1);
                    let (wx, wy) = cell_m.apply_xyz_xy(p.location.x, p.location.y, p.location.z);
                    push_clipped_xy!(wx, wy, &cell_clips);
                }
                EntityType::Solid(s) => {
                    *leaf_budget = leaf_budget.saturating_sub(1);
                    let mut sx0 = f64::INFINITY;
                    let mut sy0 = f64::INFINITY;
                    let mut sx1 = f64::NEG_INFINITY;
                    let mut sy1 = f64::NEG_INFINITY;
                    for c in [s.first_corner, s.second_corner, s.third_corner, s.fourth_corner] {
                        let (wx, wy) = cell_m.apply_ocs_xy(s.normal, c.x, c.y, c.z);
                        if wx.is_finite() && wy.is_finite() {
                            sx0 = sx0.min(wx);
                            sy0 = sy0.min(wy);
                            sx1 = sx1.max(wx);
                            sy1 = sy1.max(wy);
                        }
                    }
                    push_clipped_box!((sx0, sy0, sx1, sy1), &cell_clips);
                }
                _ => {
                    // Fall back cleanly on complex entities (TEXT, TABLE, etc.)
                    // so block_bboxes path handles full visual corners & layer visibility.
                    stack.pop();
                    return ExactInsertBbox::Fallback;
                }
            }
        }
        if overflowed {
            break;
        }
    }
    stack.pop();
    if overflowed {
        return ExactInsertBbox::Fallback;
    }

    // Include attached attributes (in parent space OCS; NOT clipped by local_clip, only ancestor `clips`)
    if !ins.attributes.is_empty() {
        let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
        for att in &ins.attributes {
            if att.flags.invisible || !child_visible_with_layers(doc, &att.common, layer_states) {
                continue;
            }
            if let Some(pts) = attrib_visual_corners_2d(att, &decode_ctx) {
                let mut ax0 = f64::INFINITY;
                let mut ay0 = f64::INFINITY;
                let mut ax1 = f64::NEG_INFINITY;
                let mut ay1 = f64::NEG_INFINITY;
                for (ax, ay) in pts {
                    let (wx, wy) = parent_mat.apply_xy(ax, ay);
                    if wx.is_finite() && wy.is_finite() {
                        ax0 = ax0.min(wx);
                        ay0 = ay0.min(wy);
                        ax1 = ax1.max(wx);
                        ay1 = ay1.max(wy);
                    }
                }
                push_clipped_box!((ax0, ay0, ax1, ay1), clips);
            }
        }
    }

    ExactInsertBbox::Computed(
        (any && is_finite_box((xmin, ymin, xmax, ymax))).then_some((xmin, ymin, xmax, ymax)),
    )
}

// ---------------------------------------------------------------------------
// Serializable JSON outputs
// ---------------------------------------------------------------------------
#[derive(Debug, Serialize, Clone)]
pub struct BBoxDict {
    pub xmin: f64,
    pub ymin: f64,
    pub xmax: f64,
    pub ymax: f64,
    pub width: f64,
    pub height: f64,
}

impl BBoxDict {
    pub(crate) fn from_bounds(xmin: f64, ymin: f64, xmax: f64, ymax: f64) -> Self {
        let span = (xmax - xmin).abs().max((ymax - ymin).abs());
        let dec = (3.0 - span.max(1e-9).log10().floor()).clamp(2.0, 6.0) as i32;
        let factor = 10_f64.powi(dec);
        let r = |v: f64| (v * factor).round() / factor;
        Self {
            xmin: r(xmin),
            ymin: r(ymin),
            xmax: r(xmax),
            ymax: r(ymax),
            width: r(xmax - xmin),
            height: r(ymax - ymin),
        }
    }
}

pub(crate) fn round_bbox4_like_inspect(b: [f64; 4]) -> [f64; 4] {
    let bb = BBoxDict::from_bounds(b[0], b[1], b[2], b[3]);
    [bb.xmin, bb.ymin, bb.xmax, bb.ymax]
}

#[derive(Serialize, Clone)]
pub struct LayoutSummary {
    pub name: String,
    pub raw_name: String,
    pub entities: usize,
    pub annotations: usize,
    /// Visible ACAD_TABLE entities owned directly by this layout, before INSERT expansion.
    pub direct_native_tables: usize,
    #[serde(skip)]
    pub(crate) block_handle: Handle,
}

#[derive(Serialize, Clone, Default)]
pub struct TextItem {
    pub x: f64,
    pub y: f64,
    #[serde(skip)]
    pub cx: f64,
    #[serde(skip)]
    pub cy: f64,
    pub text: String,
    #[serde(rename = "type")]
    pub etype: String,
    pub layer: String,
    pub aci: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rgb: Option<[u8; 3]>,
    pub height: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    /// Exact visual 4-corner OBB envelope projected into the sheet's active reference frame.
    #[serde(skip)]
    pub visual_bbox: Option<[f64; 4]>,
}

pub(crate) fn visual_corners_aabb_xf(
    corners: Option<[(f64, f64); 4]>,
    mat: Option<[f64; 6]>,
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
) -> Option<[f64; 4]> {
    let pts = corners?;
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    for (px, py) in pts {
        let (wx, wy) = if let Some(m) = mat {
            (m[0] * px + m[1] * py + m[4], m[2] * px + m[3] * py + m[5])
        } else {
            (px, py)
        };
        let (rx, ry) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
        if rx.is_finite() && ry.is_finite() {
            x0 = x0.min(rx);
            y0 = y0.min(ry);
            x1 = x1.max(rx);
            y1 = y1.max(ry);
        }
    }
    if x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite() {
        Some([x0, y0, x1, y1])
    } else {
        None
    }
}
