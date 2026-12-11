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

pub fn ocs_xy(normal_z: f64, x: f64, y: f64) -> (f64, f64) {
    if normal_z < -0.999 {
        (-x, y)
    } else {
        (x, y)
    }
}

/// Full AutoCAD Arbitrary Axis Algorithm: map an OCS point `(x, y, elevation)` with
/// extrusion `normal` to 2D world `(wx, wy)`, delegated to `transform::ocs_to_wcs_2d`.
#[inline]
pub fn ocs_to_wcs_xy(normal: acadrust::types::Vector3, x: f64, y: f64, elevation: f64) -> (f64, f64) {
    crate::transform::ocs_to_wcs_2d(normal, x, y, elevation)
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

/// Sample a single bulge segment `(p0 -> p1, bulge)` in OCS 2D, appending intermediate points
/// (excluding `p0`, including `p1`) into `out`.
pub(crate) fn push_ocs_bulge_segment(
    out: &mut Vec<(f64, f64)>,
    p0: (f64, f64),
    p1: (f64, f64),
    bulge: f64,
) {
    if !bulge.is_finite() || bulge.abs() < 1e-6 {
        out.push(p1);
        return;
    }
    let dx = p1.0 - p0.0;
    let dy = p1.1 - p0.1;
    let chord = dx.hypot(dy);
    if chord < 1e-9 {
        out.push(p1);
        return;
    }
    let theta = 4.0 * bulge.atan();
    let half = 0.5 * theta;
    let sin_h = half.sin();
    if sin_h.abs() < 1e-9 {
        out.push(p1);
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
    let steps = ((theta.abs() / (std::f64::consts::PI / 18.0)).ceil() as usize).clamp(4, 32);
    for s in 1..=steps {
        let a = a0 + theta * (s as f64) / (steps as f64);
        out.push((cx + r * a.cos(), cy + r * a.sin()));
    }
}

/// Sample exact 2D WCS boundary loops for a `HATCH` entity (one contour per non-degenerate boundary
/// path), without inflating partial circular or elliptic arcs into full `center ± radius` circles.
pub(crate) fn hatch_boundary_loops_2d(h: &acadrust::entities::Hatch) -> Vec<Vec<(f64, f64)>> {
    use acadrust::entities::BoundaryEdge;
    use std::f64::consts::TAU;

    let mut loops: Vec<Vec<(f64, f64)>> = Vec::with_capacity(h.paths.len());

    for path in &h.paths {
        let mut path_pts: Vec<(f64, f64)> = Vec::new();
        let mut push_ocs = |x: f64, y: f64| {
            if x.is_finite() && y.is_finite() {
                let (wx, wy) = ocs_to_wcs_xy(h.normal, x, y, h.elevation);
                if wx.is_finite() && wy.is_finite() {
                    path_pts.push((wx, wy));
                }
            }
        };
        for edge in &path.edges {
            match edge {
                BoundaryEdge::Polyline(hp) => {
                    let n = hp.vertices.len();
                    if n == 0 {
                        continue;
                    }
                    let mut local: Vec<(f64, f64)> = Vec::with_capacity(n + 8);
                    local.push((hp.vertices[0].x, hp.vertices[0].y));
                    let segs = if hp.is_closed { n } else { n.saturating_sub(1) };
                    for i in 0..segs {
                        let v0 = hp.vertices[i];
                        let v1 = hp.vertices[(i + 1) % n];
                        push_ocs_bulge_segment(&mut local, (v0.x, v0.y), (v1.x, v1.y), v0.z);
                    }
                    for (lx, ly) in local {
                        push_ocs(lx, ly);
                    }
                }
                BoundaryEdge::Line(l) => {
                    push_ocs(l.start.x, l.start.y);
                    push_ocs(l.end.x, l.end.y);
                }
                BoundaryEdge::CircularArc(a) => {
                    let r = a.radius.abs();
                    if !r.is_finite() || r <= 1e-12 || !a.start_angle.is_finite() || !a.end_angle.is_finite() {
                        continue;
                    }
                    let raw_span = a.end_angle - a.start_angle;
                    let mut sweep = raw_span.rem_euclid(TAU);
                    if raw_span.abs() >= TAU - 1e-6 || (sweep < 1e-9 && raw_span.abs() > 1e-9) {
                        sweep = TAU;
                    }
                    let steps = ((sweep * 8.0).ceil() as usize).clamp(4, 32);
                    for s in 0..=steps {
                        let frac = (s as f64) / (steps as f64);
                        let ang = if a.counter_clockwise {
                            a.start_angle + sweep * frac
                        } else {
                            -a.start_angle - sweep * frac
                        };
                        push_ocs(a.center.x + r * ang.cos(), a.center.y + r * ang.sin());
                    }
                }
                BoundaryEdge::EllipticArc(el) => {
                    let a_len = el.major_axis_endpoint.x.hypot(el.major_axis_endpoint.y);
                    if !a_len.is_finite()
                        || a_len <= 1e-12
                        || !el.minor_axis_ratio.is_finite()
                        || !el.start_angle.is_finite()
                        || !el.end_angle.is_finite()
                    {
                        continue;
                    }
                    let b_len = a_len * el.minor_axis_ratio.abs();
                    let rot = el.major_axis_endpoint.y.atan2(el.major_axis_endpoint.x);
                    let (cr, sr) = (rot.cos(), rot.sin());
                    let raw_span = el.end_angle - el.start_angle;
                    let mut sweep = raw_span.rem_euclid(TAU);
                    if raw_span.abs() >= TAU - 1e-6 || (sweep < 1e-9 && raw_span.abs() > 1e-9) {
                        sweep = TAU;
                    }
                    let steps = ((sweep * 8.0).ceil() as usize).clamp(4, 32);
                    for s in 0..=steps {
                        let frac = (s as f64) / (steps as f64);
                        let t = if el.counter_clockwise {
                            el.start_angle + sweep * frac
                        } else {
                            -el.start_angle - sweep * frac
                        };
                        let ex = a_len * t.cos();
                        let ey = b_len * t.sin();
                        push_ocs(
                            el.center.x + ex * cr - ey * sr,
                            el.center.y + ex * sr + ey * cr,
                        );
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
        for &(x, y) in &path_pts {
            px0 = px0.min(x);
            py0 = py0.min(y);
            px1 = px1.max(x);
            py1 = py1.max(y);
        }
        if (px1 - px0).abs() <= 1e-15 && (py1 - py0).abs() <= 1e-15 {
            continue;
        }
        loops.push(path_pts);
    }
    loops
}

/// Sample exact 2D WCS boundary points for a `HATCH` entity without inflating partial circular
/// or elliptic arcs into full `center ± radius` circles.
pub(crate) fn hatch_boundary_points_2d(h: &acadrust::entities::Hatch) -> Vec<(f64, f64)> {
    hatch_boundary_loops_2d(h).into_iter().flatten().collect()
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
        for e in &ents {
            if entity_is_visible(e, layer_states) {
                vis += 1;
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
        });
        cached_ents.push((raw_name, br_h, ents, vis, ann));
    }

    if !layout_arg.is_empty() && !layout_arg.eq_ignore_ascii_case("auto") {
        for (raw_name, br_h, ents, _, _) in cached_ents {
            if raw_name == layout_arg || decode_ctx.decode_text(&raw_name, "") == layout_arg {
                return Ok((raw_name, br_h, ents, summaries, "explicit_arg".to_string()));
            }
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
        return Ok((n, h, ents, summaries, "tilemode_1_model".to_string()));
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
    fn collect_text_rots(
        doc: &CadDocument,
        e: &EntityType,
        layer_states: &HashMap<String, LayerState>,
        parent_rot_rad: f64,
        depth: usize,
        stack: &mut Vec<String>,
        vis_rots: &mut Vec<f64>,
    ) {
        if depth > MAX_BLOCK_DEPTH || vis_rots.len() >= 2048 || !entity_is_visible(e, layer_states) {
            return;
        }
        match e {
            EntityType::Text(t) => {
                vis_rots.push((t.rotation + parent_rot_rad).to_degrees().rem_euclid(360.0).round());
            }
            EntityType::MText(m) => {
                vis_rots.push((m.rotation + parent_rot_rad).to_degrees().rem_euclid(360.0).round());
            }
            EntityType::AttributeEntity(a) if !a.flags.invisible => {
                vis_rots.push((a.rotation + parent_rot_rad).to_degrees().rem_euclid(360.0).round());
            }
            other if cad_kernel::is_insert(other) => {
                let ins = cad_kernel::as_insert(other).unwrap();
                let mir = if ins.normal.z < -0.999 { -1.0 } else { 1.0 };
                let eff_rot = parent_rot_rad + mir * ins.rotation;
                for att in &ins.attributes {
                    if !att.flags.invisible {
                        vis_rots.push((att.rotation + parent_rot_rad).to_degrees().rem_euclid(360.0).round());
                    }
                }
                if check_block_expand(depth, &ins.block_name, stack) == BlockExpandGuard::Allow {
                    if let Some(br) = doc.block_records.get(&ins.block_name) {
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
                                    eff_rot,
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
        collect_text_rots(doc, e, layer_states, 0.0, 0, &mut stack, &mut vis_rots);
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
    let h = t.height.abs().max(1e-4);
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
            (0.0, v_align_default, p0, if span > 1e-3 { span } else { est_w })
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
    let (ox, oy) = ocs_to_wcs_xy(t.normal, anchor.x, anchor.y, anchor.z);
    let lx0 = -align_x * w;
    let lx1 = (1.0 - align_x) * w;
    let ly0 = -align_y * h;
    let ly1 = (1.0 - align_y) * h;
    let cr = t.rotation.cos();
    let sr = t.rotation.sin();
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
    let base_h = m.height.abs().max(1e-4);
    let (raw_h, eff_wf) = parse_mtext_leading_hw(&m.value, base_h, 0.85);
    let h = raw_h.abs().max(1e-4);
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
    let (ox, oy) = ocs_to_wcs_xy(m.normal, m.insertion_point.x, m.insertion_point.y, m.insertion_point.z);
    Some([
        (ox + lx0 * cr - ly0 * sr, oy + lx0 * sr + ly0 * cr),
        (ox + lx1 * cr - ly0 * sr, oy + lx1 * sr + ly0 * cr),
        (ox + lx1 * cr - ly1 * sr, oy + lx1 * sr + ly1 * cr),
        (ox + lx0 * cr - ly1 * sr, oy + lx0 * sr + ly1 * cr),
    ])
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
    let h = att.height.abs().max(1e-4);
    let w = estimate_cad_text_width(trimmed, h, att.width_factor).max(h * 0.25);
    let use_align = (att.horizontal_alignment != acadrust::entities::HorizontalAlignment::Left
        || att.vertical_alignment != acadrust::entities::VerticalAlignment::Baseline)
        && (att.alignment_point.x.abs() > 1e-6 || att.alignment_point.y.abs() > 1e-6);
    let pt = if use_align {
        att.alignment_point
    } else {
        att.insertion_point
    };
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
    let (ox, oy) = ocs_to_wcs_xy(att.normal, pt.x, pt.y, pt.z);
    let lx0 = -align_x * w;
    let lx1 = (1.0 - align_x) * w;
    let ly0 = -align_y * h;
    let ly1 = (1.0 - align_y) * h;
    let cr = att.rotation.cos();
    let sr = att.rotation.sin();
    Some([
        (ox + lx0 * cr - ly0 * sr, oy + lx0 * sr + ly0 * cr),
        (ox + lx1 * cr - ly0 * sr, oy + lx1 * sr + ly0 * cr),
        (ox + lx1 * cr - ly1 * sr, oy + lx1 * sr + ly1 * cr),
        (ox + lx0 * cr - ly1 * sr, oy + lx0 * sr + ly1 * cr),
    ])
}

pub(crate) fn ellipse_sample_points_2d(el: &acadrust::entities::Ellipse) -> Vec<(f64, f64)> {
    let a_len = el.major_axis.x.hypot(el.major_axis.y);
    if !a_len.is_finite() || a_len < 1e-12 || !el.minor_axis_ratio.is_finite() {
        return Vec::new();
    }
    let b_len = a_len * el.minor_axis_ratio.abs();
    let rot = el.major_axis.y.atan2(el.major_axis.x);
    let (cr, sr) = (rot.cos(), rot.sin());
    let mut sweep = el.end_parameter - el.start_parameter;
    if !sweep.is_finite() {
        return Vec::new();
    }
    if sweep <= 1e-9 {
        sweep += std::f64::consts::TAU;
    }
    let closed = (sweep - std::f64::consts::TAU).abs() < 1e-4;
    let steps = ((sweep / (std::f64::consts::PI / 24.0)).ceil() as usize).clamp(12, 64);
    let limit_s = if closed { steps } else { steps + 1 };
    let sign = if el.normal.z < 0.0 { -1.0 } else { 1.0 };
    let mut pts = Vec::with_capacity(limit_s);
    for s in 0..limit_s {
        let t = el.start_parameter + sweep * (s as f64) / (steps as f64);
        let lx = a_len * t.cos();
        let ly = sign * b_len * t.sin();
        let ox = el.center.x + lx * cr - ly * sr;
        let oy = el.center.y + lx * sr + ly * cr;
        if ox.is_finite() && oy.is_finite() {
            pts.push((ox, oy));
        }
    }
    pts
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
            let r = c.radius.abs();
            if !r.is_finite() || r <= 1e-12 {
                return None;
            }
            if c.normal.x.abs() < 1e-6 && c.normal.y.abs() < 1e-6 {
                let (cx, cy) = ocs_xy(c.normal.z, c.center.x, c.center.y);
                let b = (cx - r, cy - r, cx + r, cy + r);
                return if is_finite_box(b) { Some(b) } else { None };
            }
            let mut xmin = f64::INFINITY;
            let mut ymin = f64::INFINITY;
            let mut xmax = f64::NEG_INFINITY;
            let mut ymax = f64::NEG_INFINITY;
            for k in 0..32 {
                let ang = std::f64::consts::TAU * (k as f64) / 32.0;
                let (wx, wy) = ocs_to_wcs_xy(
                    c.normal,
                    c.center.x + r * ang.cos(),
                    c.center.y + r * ang.sin(),
                    c.center.z,
                );
                xmin = xmin.min(wx);
                ymin = ymin.min(wy);
                xmax = xmax.max(wx);
                ymax = ymax.max(wy);
            }
            let b = (xmin, ymin, xmax, ymax);
            return if is_finite_box(b) { Some(b) } else { None };
        }
        EntityType::Arc(a) => {
            let r = a.radius.abs();
            if !r.is_finite() || r <= 1e-12 {
                return None;
            }
            let mut sweep = (a.end_angle - a.start_angle).rem_euclid(std::f64::consts::TAU);
            if sweep < 1e-9 {
                sweep = std::f64::consts::TAU;
            }
            let mut xmin = f64::INFINITY;
            let mut ymin = f64::INFINITY;
            let mut xmax = f64::NEG_INFINITY;
            let mut ymax = f64::NEG_INFINITY;
            let mut acc = |(x, y): (f64, f64)| {
                xmin = xmin.min(x);
                ymin = ymin.min(y);
                xmax = xmax.max(x);
                ymax = ymax.max(y);
            };
            if a.normal.x.abs() < 1e-6 && a.normal.y.abs() < 1e-6 {
                let (cx, cy) = ocs_xy(a.normal.z, a.center.x, a.center.y);
                let mirror = a.normal.z < -0.999;
                let pt_at = |ang: f64| -> (f64, f64) {
                    let dx = r * ang.cos();
                    let dy = r * ang.sin();
                    (cx + if mirror { -dx } else { dx }, cy + dy)
                };
                acc(pt_at(a.start_angle));
                acc(pt_at(a.start_angle + sweep));
                let sa = a.start_angle.rem_euclid(std::f64::consts::TAU);
                for k in 0..4 {
                    let card = (k as f64) * std::f64::consts::FRAC_PI_2;
                    let diff = (card - sa).rem_euclid(std::f64::consts::TAU);
                    if diff <= sweep + 1e-9 {
                        acc(pt_at(card));
                    }
                }
            } else {
                let steps = ((sweep * 8.0).ceil() as usize).clamp(8, 32);
                for s in 0..=steps {
                    let ang = a.start_angle + sweep * (s as f64) / (steps as f64);
                    acc(ocs_to_wcs_xy(
                        a.normal,
                        a.center.x + r * ang.cos(),
                        a.center.y + r * ang.sin(),
                        a.center.z,
                    ));
                }
            }
            let b = (xmin, ymin, xmax, ymax);
            return if is_finite_box(b) { Some(b) } else { None };
        }
        EntityType::Ellipse(el) => {
            let pts = ellipse_sample_points_2d(el);
            if pts.is_empty() {
                return None;
            }
            let mut xmin = f64::INFINITY;
            let mut ymin = f64::INFINITY;
            let mut xmax = f64::NEG_INFINITY;
            let mut ymax = f64::NEG_INFINITY;
            for (x, y) in pts {
                xmin = xmin.min(x);
                ymin = ymin.min(y);
                xmax = xmax.max(x);
                ymax = ymax.max(y);
            }
            let b = (xmin, ymin, xmax, ymax);
            return if is_finite_box(b) { Some(b) } else { None };
        }
        other if cad_kernel::is_insert(other) => {
            let ins = cad_kernel::as_insert(other).unwrap();
            let (x, y) = ocs_to_wcs_xy(ins.normal, ins.insert_point.x, ins.insert_point.y, ins.insert_point.z);
            let b = (x, y, x, y);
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
        EntityType::LwPolyline(lp) => {
            let n = lp.vertices.len();
            if n == 0 {
                return None;
            }
            let mut local: Vec<(f64, f64)> = Vec::with_capacity(n + 8);
            local.push((lp.vertices[0].location.x, lp.vertices[0].location.y));
            let segs = if lp.is_closed { n } else { n.saturating_sub(1) };
            for i in 0..segs {
                let v0 = &lp.vertices[i];
                let v1 = &lp.vertices[(i + 1) % n];
                push_ocs_bulge_segment(
                    &mut local,
                    (v0.location.x, v0.location.y),
                    (v1.location.x, v1.location.y),
                    v0.bulge,
                );
            }
            let mut xmin = f64::INFINITY;
            let mut ymin = f64::INFINITY;
            let mut xmax = f64::NEG_INFINITY;
            let mut ymax = f64::NEG_INFINITY;
            for (lx, ly) in local {
                let (x, y) = ocs_to_wcs_xy(lp.normal, lx, ly, lp.elevation);
                xmin = xmin.min(x);
                ymin = ymin.min(y);
                xmax = xmax.max(x);
                ymax = ymax.max(y);
            }
            let b = (xmin, ymin, xmax, ymax);
            return if is_finite_box(b) { Some(b) } else { None };
        }
        EntityType::Polyline2D(p) => {
            let n = p.vertices.len();
            if n == 0 {
                return None;
            }
            let mut local: Vec<(f64, f64)> = Vec::with_capacity(n + 8);
            local.push((p.vertices[0].location.x, p.vertices[0].location.y));
            let segs = if p.flags.is_closed() { n } else { n.saturating_sub(1) };
            for i in 0..segs {
                let v0 = &p.vertices[i];
                let v1 = &p.vertices[(i + 1) % n];
                push_ocs_bulge_segment(
                    &mut local,
                    (v0.location.x, v0.location.y),
                    (v1.location.x, v1.location.y),
                    v0.bulge,
                );
            }
            let mut xmin = f64::INFINITY;
            let mut ymin = f64::INFINITY;
            let mut xmax = f64::NEG_INFINITY;
            let mut ymax = f64::NEG_INFINITY;
            for (lx, ly) in local {
                let (x, y) = ocs_to_wcs_xy(p.normal, lx, ly, p.elevation);
                xmin = xmin.min(x);
                ymin = ymin.min(y);
                xmax = xmax.max(x);
                ymax = ymax.max(y);
            }
            let b = (xmin, ymin, xmax, ymax);
            return if is_finite_box(b) { Some(b) } else { None };
        }
        EntityType::Hatch(h) => {
            let pts = hatch_boundary_points_2d(h);
            if pts.is_empty() {
                return None;
            }
            let mut xmin = f64::INFINITY;
            let mut ymin = f64::INFINITY;
            let mut xmax = f64::NEG_INFINITY;
            let mut ymax = f64::NEG_INFINITY;
            for (x, y) in pts {
                xmin = xmin.min(x);
                ymin = ymin.min(y);
                xmax = xmax.max(x);
                ymax = ymax.max(y);
            }
            let b = (xmin, ymin, xmax, ymax);
            return if is_finite_box(b) { Some(b) } else { None };
        }
        EntityType::Spline(sp) => {
            let pts = eval_spline_2d(sp);
            if pts.is_empty() {
                return None;
            }
            let mut xmin = f64::INFINITY;
            let mut ymin = f64::INFINITY;
            let mut xmax = f64::NEG_INFINITY;
            let mut ymax = f64::NEG_INFINITY;
            for (x, y) in pts {
                if x.is_finite() && y.is_finite() {
                    xmin = xmin.min(x);
                    ymin = ymin.min(y);
                    xmax = xmax.max(x);
                    ymax = ymax.max(y);
                }
            }
            let b = (xmin, ymin, xmax, ymax);
            return if is_finite_box(b) { Some(b) } else { None };
        }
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
    let (tx, ty) = ocs_to_wcs_xy(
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
            let ox = base.insertion_point.x - dbr.base_point.x;
            let oy = base.insertion_point.y - dbr.base_point.y;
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
                        push_valid(v.x, v.y);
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

pub(crate) fn transform_insert_local_box_rotated(
    doc: &CadDocument,
    ins: &acadrust::entities::Insert,
    blk_box: Option<(f64, f64, f64, f64)>,
    xclip_map: Option<&XClipMap>,
    cos_a: f64,
    sin_a: f64,
    do_rot: bool,
) -> Option<(f64, f64, f64, f64)> {
    if !do_rot {
        return transform_insert_local_box(doc, ins, blk_box, xclip_map);
    }
    let cols = ins.column_count.max(1).min(200) as usize;
    let rows = ins.row_count.max(1).min(200) as usize;
    let col_idxs: &[usize] = if cols > 1 { &[0, cols - 1] } else { &[0] };
    let row_idxs: &[usize] = if rows > 1 { &[0, rows - 1] } else { &[0] };

    let mut xmin = f64::INFINITY;
    let mut ymin = f64::INFINITY;
    let mut xmax = f64::NEG_INFINITY;
    let mut ymax = f64::NEG_INFINITY;
    let mut any = false;

    if let Some((bx0, by0, bx1, by1)) = blk_box {
        let base_pt = doc
            .block_records
            .get(&ins.block_name)
            .map(|br| br.base_point)
            .unwrap_or(acadrust::types::Vector3::ZERO);
        let corners = [(bx0, by0), (bx1, by0), (bx1, by1), (bx0, by1)];
        for &r in row_idxs {
            for &c in col_idxs {
                let m = crate::transform::Mat4::from_insert_cell(ins, base_pt, r as u16, c as u16, None);
                for &(lx, ly) in &corners {
                    let (wx, wy) = m.apply_xy(lx, ly);
                    let (rx, ry) = rot_xy(wx, wy, cos_a, sin_a);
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

    if any {
        let xclip = match xclip_map {
            Some(xm) => resolve_insert_xclip_wcs_indexed(doc, xm, ins),
            None => resolve_insert_xclip_wcs(doc, ins),
        };
        if let Some((cx0, cy0, cx1, cy1)) = xclip {
            let mut rcx0 = f64::INFINITY;
            let mut rcy0 = f64::INFINITY;
            let mut rcx1 = f64::NEG_INFINITY;
            let mut rcy1 = f64::NEG_INFINITY;
            for (x, y) in [(cx0, cy0), (cx1, cy0), (cx1, cy1), (cx0, cy1)] {
                let (rx, ry) = rot_xy(x, y, cos_a, sin_a);
                rcx0 = rcx0.min(rx);
                rcy0 = rcy0.min(ry);
                rcx1 = rcx1.max(rx);
                rcy1 = rcy1.max(ry);
            }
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
            if let Some(pts) = attrib_visual_corners_2d(att, &decode_ctx) {
                for (ax, ay) in pts {
                    let (rx, ry) = rot_xy(ax, ay, cos_a, sin_a);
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

pub(crate) fn transform_insert_local_box(
    doc: &CadDocument,
    ins: &acadrust::entities::Insert,
    blk_box: Option<(f64, f64, f64, f64)>,
    xclip_map: Option<&XClipMap>,
) -> Option<(f64, f64, f64, f64)> {
    let cols = ins.column_count.max(1).min(200) as usize;
    let rows = ins.row_count.max(1).min(200) as usize;
    let col_idxs: &[usize] = if cols > 1 { &[0, cols - 1] } else { &[0] };
    let row_idxs: &[usize] = if rows > 1 { &[0, rows - 1] } else { &[0] };

    let mut xmin = f64::INFINITY;
    let mut ymin = f64::INFINITY;
    let mut xmax = f64::NEG_INFINITY;
    let mut ymax = f64::NEG_INFINITY;
    let mut any = false;

    if let Some((bx0, by0, bx1, by1)) = blk_box {
        let base_pt = doc
            .block_records
            .get(&ins.block_name)
            .map(|br| br.base_point)
            .unwrap_or(acadrust::types::Vector3::ZERO);
        let corners = [(bx0, by0), (bx1, by0), (bx1, by1), (bx0, by1)];
        for &r in row_idxs {
            for &c in col_idxs {
                let m = crate::transform::Mat4::from_insert_cell(ins, base_pt, r as u16, c as u16, None);
                for &(lx, ly) in &corners {
                    let (wx, wy) = m.apply_xy(lx, ly);
                    if wx.is_finite() && wy.is_finite() {
                        xmin = xmin.min(wx);
                        ymin = ymin.min(wy);
                        xmax = xmax.max(wx);
                        ymax = ymax.max(wy);
                        any = true;
                    }
                }
            }
        }
    }

    if any {
        let xclip = match xclip_map {
            Some(xm) => resolve_insert_xclip_wcs_indexed(doc, xm, ins),
            None => resolve_insert_xclip_wcs(doc, ins),
        };
        if let Some((cx0, cy0, cx1, cy1)) = xclip {
            let ix0 = xmin.max(cx0);
            let iy0 = ymin.max(cy0);
            let ix1 = xmax.min(cx1);
            let iy1 = ymax.min(cy1);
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
            if let Some(pts) = attrib_visual_corners_2d(att, &decode_ctx) {
                if let Some((ax0, ay0, ax1, ay1)) = aabb_of_4(&pts) {
                    xmin = xmin.min(ax0);
                    ymin = ymin.min(ay0);
                    xmax = xmax.max(ax1);
                    ymax = ymax.max(ay1);
                    any = true;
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

pub(crate) fn compute_block_bbox_rec(
    doc: &CadDocument,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
    block_name: &str,
    layer_states: &HashMap<String, LayerState>,
    xclip_map: Option<&XClipMap>,
    depth: usize,
    visiting: &mut HashSet<String>,
    memo: &mut HashMap<String, Option<(f64, f64, f64, f64)>>,
) -> Option<(f64, f64, f64, f64)> {
    if let Some(&cached) = memo.get(block_name) {
        return cached;
    }
    let visit_key = block_name.to_ascii_lowercase();
    if depth >= MAX_BLOCK_DEPTH || !visiting.insert(visit_key.clone()) {
        return None;
    }
    let mut xmin = f64::INFINITY;
    let mut ymin = f64::INFINITY;
    let mut xmax = f64::NEG_INFINITY;
    let mut ymax = f64::NEG_INFINITY;
    let mut count = 0usize;

    if let Some(br) = doc.block_records.get(block_name) {
        for h in &br.entity_handles {
            let Some(e) = doc.get_entity(*h) else {
                continue;
            };
            if !entity_is_visible(e, layer_states) {
                continue;
            }
            let bb_opt = match e {
                other if cad_kernel::is_insert(other) => {
                    let sub = cad_kernel::as_insert(other).unwrap();
                    let sub_blk_box = compute_block_bbox_rec(
                        doc,
                        decode_ctx,
                        &sub.block_name,
                        layer_states,
                        xclip_map,
                        depth + 1,
                        visiting,
                        memo,
                    );
                    transform_insert_local_box(doc, sub, sub_blk_box, xclip_map)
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
    visiting.remove(&visit_key);
    let res = if count > 0 && is_finite_box((xmin, ymin, xmax, ymax)) {
        Some((xmin, ymin, xmax, ymax))
    } else {
        None
    };
    memo.insert(block_name.to_string(), res);
    res
}

pub(crate) fn compute_block_bboxes_with_xclip(
    doc: &CadDocument,
    layer_states: &HashMap<String, LayerState>,
    xclip_map: Option<&XClipMap>,
) -> HashMap<String, (f64, f64, f64, f64)> {
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
    let mut memo: HashMap<String, Option<(f64, f64, f64, f64)>> = HashMap::new();
    let mut visiting: HashSet<String> = HashSet::new();
    let mut out = HashMap::new();
    for br in doc.block_records.iter() {
        if br.name.starts_with("*Model_Space") || br.name.starts_with("*Paper_Space") {
            continue;
        }
        if let Some(bb) = compute_block_bbox_rec(
            doc,
            &decode_ctx,
            &br.name,
            layer_states,
            xclip_map,
            0,
            &mut visiting,
            &mut memo,
        ) {
            out.insert(br.name.clone(), bb);
        }
    }
    out
}

pub(crate) fn compute_block_bboxes(
    doc: &CadDocument,
    layer_states: &HashMap<String, LayerState>,
) -> HashMap<String, (f64, f64, f64, f64)> {
    let xclip_map = XClipMap::from_doc(doc);
    compute_block_bboxes_with_xclip(doc, layer_states, Some(&xclip_map))
}

#[derive(Clone, Default)]
pub struct XClipMap(pub HashMap<u64, bool>);

impl XClipMap {
    /// Build inverted-XClip lookup map in a single deterministic pass over `doc.objects`,
    /// inspecting `ACAD_XREC_ROUNDTRIP`'s group `70` integer flag (`!= 0` => inverted).
    pub fn from_doc(doc: &CadDocument) -> Self {
        let mut inverted = HashMap::new();
        for obj in iter_objects_deterministic(doc) {
            if let ObjectType::Dictionary(d) = obj {
                for (k, xh) in &d.entries {
                    if k.eq_ignore_ascii_case("ACAD_XREC_ROUNDTRIP") {
                        if crate::scene_ir::is_xrec_roundtrip_inverted(doc, *xh) {
                            inverted.insert(d.owner.value(), true);
                        }
                    }
                }
            }
        }
        Self(inverted)
    }
}

pub(crate) fn find_insert_spatial_filter<'a>(
    doc: &'a CadDocument,
    ins: &acadrust::entities::Insert,
) -> Option<&'a acadrust::objects::SpatialFilter> {
    let xdic_h = ins.common.xdictionary_handle?;
    let ObjectType::Dictionary(root_dic) = doc.objects.get(&xdic_h)? else {
        return None;
    };
    let filter_h = root_dic
        .entries
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("ACAD_FILTER"))
        .map(|(_, h)| *h)?;
    let ObjectType::Dictionary(filter_dic) = doc.objects.get(&filter_h)? else {
        return None;
    };
    let spatial_h = filter_dic
        .entries
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("SPATIAL"))
        .map(|(_, h)| *h)?;
    let ObjectType::SpatialFilter(sf) = doc.objects.get(&spatial_h)? else {
        return None;
    };
    if !sf.display_enabled || sf.boundary_points.len() < 2 {
        return None;
    }
    Some(sf)
}

pub(crate) fn transform_spatial_filter_wcs(
    sf: &acadrust::objects::SpatialFilter,
    ins: &acadrust::entities::Insert,
) -> Option<(f64, f64, f64, f64)> {
    let mir = if ins.normal.z < -0.999 { -1.0 } else { 1.0 };
    let sx = mir * ins.x_scale();
    let sy = ins.y_scale();
    let eff_rot = mir * ins.rotation;
    let cr = eff_rot.cos();
    let sr = eff_rot.sin();
    let (ix, iy) = (mir * ins.insert_point.x, ins.insert_point.y);
    let mut xmin = f64::INFINITY;
    let mut ymin = f64::INFINITY;
    let mut xmax = f64::NEG_INFINITY;
    let mut ymax = f64::NEG_INFINITY;
    let raw_pts: Vec<[f64; 2]> = if sf.boundary_points.len() == 2 {
        let p0 = sf.boundary_points[0];
        let p1 = sf.boundary_points[1];
        let (x0, x1) = (p0.x.min(p1.x), p0.x.max(p1.x));
        let (y0, y1) = (p0.y.min(p1.y), p0.y.max(p1.y));
        vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
    } else {
        sf.boundary_points.iter().map(|p| [p.x, p.y]).collect()
    };
    for [px, py] in raw_pts {
        let p_ref = sf
            .clip_bound_transform
            .transform_point(acadrust::types::Vector3::new(px, py, 0.0));
        let p_blk = sf.inverse_block_transform.transform_point(p_ref);
        let tx = p_blk.x * sx;
        let ty = p_blk.y * sy;
        let wx = ix + tx * cr - ty * sr;
        let wy = iy + tx * sr + ty * cr;
        xmin = xmin.min(wx);
        ymin = ymin.min(wy);
        xmax = xmax.max(wx);
        ymax = ymax.max(wy);
    }
    if is_finite_box((xmin, ymin, xmax, ymax)) {
        Some((xmin, ymin, xmax, ymax))
    } else {
        None
    }
}

pub(crate) fn resolve_insert_xclip_wcs_indexed(
    doc: &CadDocument,
    xclip_map: &XClipMap,
    ins: &acadrust::entities::Insert,
) -> Option<(f64, f64, f64, f64)> {
    let sf = find_insert_spatial_filter(doc, ins)?;
    if xclip_map.0.get(&sf.handle.value()).copied().unwrap_or(false) {
        return None;
    }
    transform_spatial_filter_wcs(sf, ins)
}

pub(crate) fn resolve_insert_xclip_wcs(
    doc: &CadDocument,
    ins: &acadrust::entities::Insert,
) -> Option<(f64, f64, f64, f64)> {
    let sf = find_insert_spatial_filter(doc, ins)?;
    let is_inverted = iter_objects_deterministic(doc).into_iter().any(|obj| {
        if let ObjectType::Dictionary(d) = obj {
            d.owner == sf.handle
                && d.entries
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("ACAD_XREC_ROUNDTRIP"))
        } else {
            false
        }
    });
    if is_inverted {
        return None;
    }
    transform_spatial_filter_wcs(sf, ins)
}

pub(crate) fn expand_insert_boxes_rec(
    doc: &CadDocument,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
    ins: &acadrust::entities::Insert,
    layer_states: &HashMap<String, LayerState>,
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
    let Some(br) = doc.block_records.get(&ins.block_name) else {
        return;
    };
    let mir = if ins.normal.z < -0.999 { -1.0 } else { 1.0 };
    let sx = mir * ins.x_scale();
    let sy = ins.y_scale();
    let eff_rot = mir * ins.rotation;
    let cr = eff_rot.cos();
    let sr = eff_rot.sin();
    let (ix, iy) = (mir * ins.insert_point.x, ins.insert_point.y);
    let bp = br.base_point;
    // Local block transform: p' = R(rot) * S(sx, sy) * (p - base_point) + (ix, iy)
    let la = cr * sx;
    let lb = -sr * sy;
    let lc = sr * sx;
    let ld = cr * sy;
    let ltx = ix - (la * bp.x + lb * bp.y);
    let lty = iy - (lc * bp.x + ld * bp.y);
    // Compose parent_mat * local_mat
    let [pa, pb, pc, pd, ptx, pty] = parent_mat;
    let cur = [
        pa * la + pb * lc,
        pa * lb + pb * ld,
        pc * la + pd * lc,
        pc * lb + pd * ld,
        pa * ltx + pb * lty + ptx,
        pc * ltx + pd * lty + pty,
    ];
    let xform = |lx: f64, ly: f64| -> (f64, f64) {
        let wx = cur[0] * lx + cur[1] * ly + cur[4];
        let wy = cur[2] * lx + cur[3] * ly + cur[5];
        if do_rot {
            rot_xy(wx, wy, cos_a, sin_a)
        } else {
            (wx, wy)
        }
    };
    stack.push(ins.block_name.clone());
    for h in &br.entity_handles {
        let Some(be) = doc.get_entity(*h) else {
            continue;
        };
        if !entity_is_visible(be, layer_states) {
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
    // Include visible attached ATTRIB entities (in parent_mat coordinate space, matching scene_ir)
    for att in &ins.attributes {
        if att.flags.invisible || att.common.invisible {
            continue;
        }
        let att_ly = if att.common.layer.is_empty() || att.common.layer == "0" {
            ins.common.layer.as_str()
        } else {
            att.common.layer.as_str()
        };
        if let Some(st) = layer_states.get(&att_ly.to_ascii_lowercase()) {
            if !st.visible {
                continue;
            }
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
        [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        cos_a,
        sin_a,
        do_rot,
        depth,
        &mut stack,
        out,
    );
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

pub(crate) fn entity_bbox_rotated_indexed(
    doc: &CadDocument,
    e: &EntityType,
    blk_bboxes: &HashMap<String, (f64, f64, f64, f64)>,
    xclip_map: Option<&XClipMap>,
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
        if pts.is_empty() {
            return None;
        }
        let mut xmin = f64::INFINITY;
        let mut ymin = f64::INFINITY;
        let mut xmax = f64::NEG_INFINITY;
        let mut ymax = f64::NEG_INFINITY;
        for &(x, y) in pts {
            let (rx, ry) = apply_r(x, y);
            xmin = xmin.min(rx);
            ymin = ymin.min(ry);
            xmax = xmax.max(rx);
            ymax = ymax.max(ry);
        }
        let b = (xmin, ymin, xmax, ymax);
        if is_finite_box(b) { Some(b) } else { None }
    };

    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
    match e {
        EntityType::Text(t) => {
            return text_visual_corners_2d(t, &decode_ctx).and_then(|pts| box_of_pts(&pts));
        }
        EntityType::MText(m) => {
            return mtext_visual_corners_2d(m, &decode_ctx).and_then(|pts| box_of_pts(&pts));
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
            let mut visiting_exact: HashSet<String> = HashSet::new();
            if let Some(exact_bb) = exact_insert_bbox_mat4(
                doc,
                ins,
                &base_rot,
                xclip_map,
                &mut visiting_exact,
                &mut visited_leaf_budget,
                0,
            ) {
                return Some(exact_bb);
            }
            let blk_box_opt = blk_bboxes.get(&ins.block_name).copied();
            return transform_insert_local_box_rotated(
                doc,
                ins,
                blk_box_opt,
                xclip_map,
                cos_a,
                sin_a,
                do_rot,
            );
        }
        EntityType::Line(l) if do_rot => {
            return box_of_pts(&[(l.start.x, l.start.y), (l.end.x, l.end.y)]);
        }
        EntityType::LwPolyline(lp) if do_rot => {
            let pts: Vec<(f64, f64)> = lp
                .vertices
                .iter()
                .map(|v| ocs_to_wcs_xy(lp.normal, v.location.x, v.location.y, lp.elevation))
                .collect();
            return box_of_pts(&pts);
        }
        EntityType::Polyline2D(p) if do_rot => {
            let pts: Vec<(f64, f64)> = p
                .vertices
                .iter()
                .map(|v| ocs_to_wcs_xy(p.normal, v.location.x, v.location.y, p.elevation))
                .collect();
            return box_of_pts(&pts);
        }
        EntityType::Polyline3D(p) if do_rot => {
            let pts: Vec<(f64, f64)> = p.vertices.iter().map(|v| (v.position.x, v.position.y)).collect();
            return box_of_pts(&pts);
        }
        EntityType::Polyline(p) if do_rot => {
            let pts: Vec<(f64, f64)> = p.vertices.iter().map(|v| (v.location.x, v.location.y)).collect();
            return box_of_pts(&pts);
        }
        EntityType::Circle(c) if do_rot => {
            if c.normal.x.abs() < 1e-6 && c.normal.y.abs() < 1e-6 {
                let (cx, cy) = ocs_xy(c.normal.z, c.center.x, c.center.y);
                let (rx, ry) = apply_r(cx, cy);
                let r = c.radius.abs();
                let b = (rx - r, ry - r, rx + r, ry + r);
                return if is_finite_box(b) { Some(b) } else { None };
            }
            let r = c.radius.abs();
            let mut pts = Vec::with_capacity(32);
            for k in 0..32 {
                let ang = std::f64::consts::TAU * (k as f64) / 32.0;
                pts.push(ocs_to_wcs_xy(
                    c.normal,
                    c.center.x + r * ang.cos(),
                    c.center.y + r * ang.sin(),
                    c.center.z,
                ));
            }
            return box_of_pts(&pts);
        }
        EntityType::Arc(a) if do_rot => {
            let r = a.radius.abs();
            let mut sweep = (a.end_angle - a.start_angle).rem_euclid(std::f64::consts::TAU);
            if sweep < 1e-9 {
                sweep = std::f64::consts::TAU;
            }
            let mut pts = Vec::with_capacity(9);
            for s in 0..=8 {
                let ang = a.start_angle + sweep * (s as f64) / 8.0;
                pts.push(ocs_to_wcs_xy(
                    a.normal,
                    a.center.x + r * ang.cos(),
                    a.center.y + r * ang.sin(),
                    a.center.z,
                ));
            }
            return box_of_pts(&pts);
        }
        EntityType::Ellipse(el) if do_rot => {
            let pts = ellipse_sample_points_2d(el);
            return box_of_pts(&pts);
        }
        EntityType::Hatch(h) if do_rot => {
            let pts = hatch_boundary_points_2d(h);
            return box_of_pts(&pts);
        }
        EntityType::Spline(sp) if do_rot => {
            let pts = eval_spline_2d(sp);
            return box_of_pts(&pts);
        }
        EntityType::Solid(s) if do_rot => {
            let pts = [
                ocs_to_wcs_xy(s.normal, s.first_corner.x, s.first_corner.y, s.first_corner.z),
                ocs_to_wcs_xy(s.normal, s.second_corner.x, s.second_corner.y, s.second_corner.z),
                ocs_to_wcs_xy(s.normal, s.third_corner.x, s.third_corner.y, s.third_corner.z),
                ocs_to_wcs_xy(s.normal, s.fourth_corner.x, s.fourth_corner.y, s.fourth_corner.z),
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

pub(crate) fn compute_smart_bbox_rs(boxes: &[(f64, f64, f64, f64)]) -> Option<BBoxDict> {
    compute_smart_bbox_unrounded_rs(boxes)
        .map(|(xmin, ymin, xmax, ymax)| BBoxDict::from_bounds(xmin, ymin, xmax, ymax))
}

pub(crate) fn compute_smart_bbox_unrounded_rs(
    boxes: &[(f64, f64, f64, f64)],
) -> Option<(f64, f64, f64, f64)> {
    compute_smart_bbox_with_stats(boxes).map(|r| r.sheet)
}

pub(crate) fn compute_smart_bbox_with_stats(
    boxes: &[(f64, f64, f64, f64)],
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
        let mut parent: Vec<usize> = (0..m).collect();
        fn uf_find(p: &mut [usize], mut x: usize) -> usize {
            while p[x] != x {
                p[x] = p[p[x]];
                x = p[x];
            }
            x
        }
        for (i, s) in seeds.iter().enumerate() {
            let (x0, y0, x1, y1) = s.bb;
            let env = AABB::from_corners(
                [x0 - cluster_tol, y0 - cluster_tol],
                [x1 + cluster_tol, y1 + cluster_tol],
            );
            for hit in rt.locate_in_envelope_intersecting(env) {
                let j = hit.data;
                if j > i {
                    let ri = uf_find(&mut parent, i);
                    let rj = uf_find(&mut parent, j);
                    if ri != rj {
                        parent[rj] = ri;
                    }
                }
            }
        }

        struct CompBox {
            count: usize,
            bb: (f64, f64, f64, f64),
        }
        let mut comps: HashMap<usize, CompBox> = HashMap::new();
        for (i, s) in seeds.iter().enumerate() {
            let root = uf_find(&mut parent, i);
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
            let root = uf_find(&mut parent, box_to_seed[i]);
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

/// True Cox-de Boor NURBS + chord-length C² cubic fit-point spline evaluator.
/// Delegates to the single canonical implementation in [`crate::curves`].
pub fn eval_spline_2d(sp: &acadrust::entities::Spline) -> Vec<(f64, f64)> {
    crate::curves::eval_spline_2d(sp)
}

/// Exact leaf-level 3D `Mat4` bounding-box evaluator for `INSERT` hierarchies within a leaf budget.
/// Returns `None` if the hierarchy exceeds `leaf_budget` (signaling caller to use cached block AABBs)
/// or contains unsupported/empty geometry.
pub(crate) fn exact_insert_bbox_mat4(
    doc: &CadDocument,
    ins: &acadrust::entities::Insert,
    parent_mat: &crate::transform::Mat4,
    xclip_map: Option<&XClipMap>,
    visiting: &mut HashSet<String>,
    leaf_budget: &mut usize,
    depth: usize,
) -> Option<(f64, f64, f64, f64)> {
    if depth >= MAX_BLOCK_DEPTH || *leaf_budget == 0 {
        return None;
    }
    let br = doc.block_records.get(&ins.block_name)?;
    if br.flags.is_xref {
        return None;
    }
    let key = ins.block_name.to_ascii_lowercase();
    if !visiting.insert(key.clone()) {
        return None;
    }

    let cols = ins.column_count.max(1).min(200) as usize;
    let rows = ins.row_count.max(1).min(200) as usize;
    if cols.saturating_mul(rows) > 16 || br.entity_handles.len() > *leaf_budget {
        visiting.remove(&key);
        return None;
    }

    let mut xmin = f64::INFINITY;
    let mut ymin = f64::INFINITY;
    let mut xmax = f64::NEG_INFINITY;
    let mut ymax = f64::NEG_INFINITY;
    let mut any = false;
    let mut overflowed = false;

    macro_rules! push_box {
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
    macro_rules! push_xy {
        ($x:expr, $y:expr) => {{
            let (x, y) = ($x, $y);
            if x.is_finite() && y.is_finite() {
                xmin = xmin.min(x);
                ymin = ymin.min(y);
                xmax = xmax.max(x);
                ymax = ymax.max(y);
                any = true;
            }
        }};
    }

    for r in 0..rows {
        for c in 0..cols {
            let cell_m = parent_mat.child_insert_matrix(
                ins,
                br.base_point,
                r as u16,
                c as u16,
                None,
            );
            for h in &br.entity_handles {
                if *leaf_budget == 0 {
                    overflowed = true;
                    break;
                }
                let Some(e) = doc.get_entity(*h) else {
                    continue;
                };
                if e.common().invisible {
                    continue;
                }
                match e {
                    EntityType::AttributeDefinition(_) => {}
                    other if cad_kernel::is_insert(other) => {
                        let sub = cad_kernel::as_insert(other).unwrap();
                        if let Some(sub_bb) = exact_insert_bbox_mat4(
                            doc,
                            sub,
                            &cell_m,
                            xclip_map,
                            visiting,
                            leaf_budget,
                            depth + 1,
                        ) {
                            push_box!(sub_bb);
                        } else if *leaf_budget == 0 {
                            overflowed = true;
                            break;
                        }
                    }
                    EntityType::Circle(ci) => {
                        *leaf_budget = leaf_budget.saturating_sub(1);
                        if let Some(b) = cell_m.transform_circle_bbox_xy(ci.center, ci.radius, ci.normal) {
                            push_box!(b);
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
                            push_box!(b);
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
                            push_box!(b);
                        }
                    }
                    EntityType::Line(l) => {
                        *leaf_budget = leaf_budget.saturating_sub(1);
                        let (x0, y0) = cell_m.apply_xyz_xy(l.start.x, l.start.y, l.start.z);
                        let (x1, y1) = cell_m.apply_xyz_xy(l.end.x, l.end.y, l.end.z);
                        push_xy!(x0, y0);
                        push_xy!(x1, y1);
                    }
                    EntityType::LwPolyline(lp) => {
                        *leaf_budget = leaf_budget.saturating_sub(1);
                        let m_ocs = cell_m.mul(&crate::transform::Mat4::from_ocs_arbitrary_axis(lp.normal));
                        let nv = lp.vertices.len();
                        let segs = if lp.is_closed && nv >= 2 { nv } else { nv.saturating_sub(1) };
                        for v in &lp.vertices {
                            let (wx, wy) = m_ocs.apply_xyz_xy(v.location.x, v.location.y, lp.elevation);
                            push_xy!(wx, wy);
                        }
                        for i in 0..segs {
                            let v0 = &lp.vertices[i];
                            let b = v0.bulge;
                            if b.abs() > 1e-6 && b.is_finite() {
                                let v1 = &lp.vertices[(i + 1) % nv];
                                let (x0, y0) = (v0.location.x, v0.location.y);
                                let (x1, y1) = (v1.location.x, v1.location.y);
                                let chord = (x1 - x0).hypot(y1 - y0);
                                if chord > 1e-12 {
                                    let theta = 4.0 * b.atan();
                                    let half = theta * 0.5;
                                    let sin_h = half.sin();
                                    if sin_h.abs() > 1e-12 {
                                        let r = (chord * 0.5 / sin_h).abs();
                                        let h_c = chord * 0.5 / half.tan();
                                        let mx = 0.5 * (x0 + x1);
                                        let my = 0.5 * (y0 + y1);
                                        let nx = -(y1 - y0) / chord;
                                        let ny = (x1 - x0) / chord;
                                        let cx = mx + nx * h_c;
                                        let cy = my + ny * h_c;
                                        let a0 = (y0 - cy).atan2(x0 - cx);
                                        let (sa, ea) = if theta >= 0.0 {
                                            (a0, a0 + theta)
                                        } else {
                                            (a0 + theta, a0)
                                        };
                                        if let Some(ab) = cell_m.transform_arc_bbox_xy(
                                            acadrust::types::Vector3::new(cx, cy, lp.elevation),
                                            r,
                                            sa,
                                            ea,
                                            lp.normal,
                                        ) {
                                            push_box!(ab);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    EntityType::Spline(sp) => {
                        *leaf_budget = leaf_budget.saturating_sub(1);
                        for p in crate::curves::eval_spline_3d(sp) {
                            let (wx, wy) = cell_m.apply_xyz_xy(p.x, p.y, p.z);
                            push_xy!(wx, wy);
                        }
                    }
                    EntityType::Point(p) => {
                        *leaf_budget = leaf_budget.saturating_sub(1);
                        let (wx, wy) = cell_m.apply_xyz_xy(p.location.x, p.location.y, p.location.z);
                        push_xy!(wx, wy);
                    }
                    _ => {
                        // Fall back cleanly on complex entities (TEXT, HATCH, TABLE, etc.)
                        // so block_bboxes path handles full visual corners & layer visibility.
                        visiting.remove(&key);
                        return None;
                    }
                }
            }
            if overflowed {
                break;
            }
        }
        if overflowed {
            break;
        }
    }
    visiting.remove(&key);
    if overflowed || !any {
        return None;
    }

    // Apply XCLIP if present
    let xclip = match xclip_map {
        Some(xm) => resolve_insert_xclip_wcs_indexed(doc, xm, ins),
        None => resolve_insert_xclip_wcs(doc, ins),
    };
    if let Some((cx0, cy0, cx1, cy1)) = xclip {
        // Transform xclip corners by parent_mat
        let mut tcx0 = f64::INFINITY;
        let mut tcy0 = f64::INFINITY;
        let mut tcx1 = f64::NEG_INFINITY;
        let mut tcy1 = f64::NEG_INFINITY;
        for (px, py) in [(cx0, cy0), (cx1, cy0), (cx1, cy1), (cx0, cy1)] {
            let (wx, wy) = parent_mat.apply_xy(px, py);
            tcx0 = tcx0.min(wx);
            tcy0 = tcy0.min(wy);
            tcx1 = tcx1.max(wx);
            tcy1 = tcy1.max(wy);
        }
        xmin = xmin.max(tcx0);
        ymin = ymin.max(tcy0);
        xmax = xmax.min(tcx1);
        ymax = ymax.min(tcy1);
        if xmin > xmax || ymin > ymax {
            return None;
        }
    }

    // Include attached attributes (in parent space OCS)
    if !ins.attributes.is_empty() {
        let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
        for att in &ins.attributes {
            if att.flags.invisible {
                continue;
            }
            if let Some(pts) = attrib_visual_corners_2d(att, &decode_ctx) {
                for (ax, ay) in pts {
                    let (wx, wy) = parent_mat.apply_xy(ax, ay);
                    if wx.is_finite() && wy.is_finite() {
                        xmin = xmin.min(wx);
                        ymin = ymin.min(wy);
                        xmax = xmax.max(wx);
                        ymax = ymax.max(wy);
                    }
                }
            }
        }
    }

    is_finite_box((xmin, ymin, xmax, ymax)).then_some((xmin, ymin, xmax, ymax))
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

