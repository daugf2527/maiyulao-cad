use acadrust::entities::{Entity, TextHorizontalAlignment, TextVerticalAlignment};
use acadrust::objects::ObjectType;
use acadrust::{CadDocument, EntityType, Handle};
use cad_kernel::attrib_display_visible;
use cad_kernel::entity_geom::dimension::MAX_DIMENSION_GRAPHICS_CHILDREN;
use cad_kernel::entity_geom::polyline::polyline3d_curve;
use cad_kernel::geom2d::coord_is_valid;
use cad_kernel::mtext::estimate_cad_text_width;
use serde::Serialize;
use std::borrow::Cow;
use std::collections::HashMap;

use crate::decode_ctx::HostTextSyntax;
use crate::doc_loader::{entity_is_visible, load_cad_doc_cached, rot_xy};
use crate::mtext_layout::{layout_mtext, mtext_rotation, LayoutOpts, StyleShx, MTEXT_DEFAULT_WIDTH};
use crate::text_decode::{entity_text_style_name, iter_objects_deterministic, resolve_wf_h, text_style_wf_h};
use crate::{
    build_layer_states, check_block_expand, BlockExpandGuard, LayerState, MAX_BLOCK_DEPTH,
};

pub mod tolerance;

/// Preserve the caller's short-segment policy and the original endpoint bits.
#[inline]
pub fn nearest_segment_point(
    p: [f64; 2], a: [f64; 2], b: [f64; 2], min_len_sq: f64,
) -> [f64; 2] {
    let line = rstar::primitives::Line::new(a, b);
    if line.length_2() <= min_len_sq {
        return a;
    }
    line.nearest_point(&p)
}

pub const MATCH_MIN_LEN_SQ: f64 = 1e-18;

#[inline]
pub fn dist_pt_seg(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let [x, y] = nearest_segment_point(p, a, b, MATCH_MIN_LEN_SQ);
    (p[0] - x).hypot(p[1] - y)
}

/// Transitional Z-only OCS wrapper re-exported from canonical `cad_kernel::mat2d::ocs_xy`.
/// Prefer `cad_kernel::transform::ocs_to_wcs_2d(normal, x, y, elevation)` wherever the full 3D
/// extrusion `Vector3` is available.
pub use cad_kernel::mat2d::ocs_xy;

/// Full AutoCAD Arbitrary Axis Algorithm: map an OCS point `(x, y, elevation)` with
/// extrusion `normal` to 2D world `(wx, wy)`, delegated to `cad_kernel::transform::ocs_to_wcs_2d`.
#[inline]
pub fn ocs_to_wcs_xy(normal: acadrust::types::Vector3, x: f64, y: f64, elevation: f64) -> (f64, f64) {
    cad_kernel::transform::ocs_to_wcs_2d(normal, x, y, elevation)
}

/// Canonical entity type label for text recovered from `ACAD_PROXY_ENTITY` AcGi streams.
#[inline]
pub fn proxy_text_etype(class_name: &str) -> &'static str {
    let up = class_name.trim().to_ascii_uppercase();
    if up == "ACDBMLEADER" || up == "MULTILEADER" || up == "MLEADER" {
        "MULTILEADER"
    } else {
        "ACAD_PROXY_TEXT"
    }
}

/// WCS XY of a DIMENSION entity's text middle point, or its default place when none is stored.
/// Returns `None` when coordinates or extrusion normal are non-finite.
pub fn dimension_text_middle_wcs(d: &acadrust::entities::Dimension) -> Option<(f64, f64)> {
    cad_kernel::entity_geom::dimension::dimension_text_middle_wcs(d)
}

/// Convert an ATTRIB entity's effective OCS anchor (alignment point when aligned, else
/// insertion point; Aligned/Fit start at the insertion point like TEXT) into WCS XY.
pub fn attrib_anchor_wcs(att: &acadrust::entities::AttributeEntity) -> (f64, f64) {
    attrib_anchor_xy(att)
}

#[cfg(test)]
#[test]
fn projected_bulge_bounds_include_extrema_between_samples() {
    use crate::transform::Mat4;
    use acadrust::entities::{LwPolyline, LwVertex};
    use acadrust::types::{Vector2, Vector3};
    // Rotated diameter of a radius-five circle. Neither extremum is on the ten-degree grid.
    for (mirror, expected) in [(1., (-3., -5., 5., 4.)), (-1., (-5., -5., 3., 4.))] {
        let mut lp = LwPolyline::new();
        lp.normal = Vector3::new(0., 0., mirror);
        lp.vertices = vec![
            LwVertex::with_bulge(Vector2::new(-3., -4.), 1.),
            LwVertex::with_bulge(Vector2::new(3., 4.), 0.),
        ];
        let b = cad_kernel::entity_geom::polyline::lwpolyline_bbox_xy(&lp, &Mat4::IDENTITY).unwrap();
        for (v, want) in [(b[0], expected.0), (b[1], expected.1), (b[2], expected.2), (b[3], expected.3)] {
            assert!((v - want).abs() < 1e-12, "{b:?}");
        }
    }
}

pub use cad_kernel::entity_geom::hatch::{
    hatch_arc, hatch_boundary_loops, hatch_plane, project_hatch_loops,
};

/// Sample boundary points for standalone WCS bounds.
#[cfg(any(test, feature = "test-probes"))]
pub fn hatch_boundary_points_2d(h: &acadrust::entities::Hatch) -> impl Iterator<Item = (f64, f64)> {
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
pub fn extrusion_thickness(e: &EntityType) -> f64 {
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

pub use cad_kernel::dxftype_name;

pub fn model_block_handle(doc: &CadDocument) -> Option<Handle> {
    doc.block_records.get("*Model_Space").map(|br| br.handle)
}

/// Get the actual model tab for APIs that take a layout name. The reverse
/// link can be absent on older files, so also honor LAYOUT.block_record.
pub(crate) fn model_layout_name(doc: &CadDocument) -> Option<String> {
    let record = doc.block_records.get("*Model_Space")?;
    if let Some(ObjectType::Layout(layout)) = doc.objects.get(&record.layout) {
        if layout.block_record == record.handle {
            return Some(layout.name.clone());
        }
    }
    collect_layouts(doc).into_iter()
        .find_map(|(name, h)| (h == record.handle).then_some(name))
}

/// For resolved raw layout names. A paper tab may itself be named "Model".
pub fn is_model_layout(doc: &CadDocument, raw_name: &str) -> bool {
    let Some(model) = model_layout_name(doc) else { return false };
    model == raw_name || (model.eq_ignore_ascii_case(raw_name)
        && !doc.objects.values().any(|o| matches!(o, ObjectType::Layout(l) if l.name == raw_name)))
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
    list_target_layouts_with_hidden(doc, layer_states, false)
}

/// A sheet containing only frozen/off layers still contributes rows to a hidden-layer
/// query. Explicit entity invisibility continues to apply, just as in SceneWalker.
pub fn list_target_layouts_with_hidden(
    doc: &CadDocument,
    layer_states: &HashMap<String, LayerState>,
    include_hidden_layers: bool,
) -> Vec<String> {
    let mut out = Vec::new();
    for (raw_name, br_h) in collect_layouts(doc) {
        let has_rows = layout_entities(doc, br_h).into_iter().any(|e| {
            if include_hidden_layers {
                !e.common().invisible
            } else {
                entity_is_visible(e, layer_states)
            }
        });
        if has_rows {
            out.push(raw_name);
        }
    }
    if out.is_empty() {
        out.push(model_layout_name(doc).unwrap_or_else(|| "Model".to_owned()));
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
/// Distinguishes user selector syntax (`""` / `"auto"` auto-selects, then exact raw name,
/// then unique decoded name) from an exact raw layout name enumerated from the document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutSelector<'a> {
    Selector(&'a str),
    ExactRaw(&'a str),
}

impl<'a> LayoutSelector<'a> {
    pub fn as_layout_arg(self) -> &'a str {
        match self {
            Self::Selector(arg) | Self::ExactRaw(arg) => arg,
        }
    }

    pub fn is_exact(self) -> bool {
        matches!(self, Self::ExactRaw(_))
    }
}

fn find_explicit_layout_index(
    summaries: &[LayoutSummary],
    layout_arg: &str,
    model_idx: Option<usize>,
) -> Result<usize, crate::CadError> {
    // Exact raw DXF name always wins — even over an earlier layout's decoded display name
    // or a paper tab literally named `Model`.
    if let Some(i) = summaries.iter().position(|s| s.raw_name == layout_arg) {
        return Ok(i);
    }
    let decoded_matches: Vec<usize> = summaries
        .iter()
        .enumerate()
        .filter(|(_, s)| s.name == layout_arg)
        .map(|(i, _)| i)
        .collect();
    match decoded_matches.as_slice() {
        [i] => return Ok(*i),
        [] => {}
        _ => {
            let names: Vec<&str> = decoded_matches
                .iter()
                .map(|&i| summaries[i].raw_name.as_str())
                .collect();
            return Err(crate::CadError::invalid_args(format!(
                "Layout '{layout_arg}' is ambiguous; matching raw layout names: {names:?}"
            )));
        }
    }
    let wants_model = layout_arg.eq_ignore_ascii_case("Model")
        || (layout_arg.eq_ignore_ascii_case("Page 1")
            && summaries.iter().any(|s| s.raw_name.eq_ignore_ascii_case("Page 2")));
    if let Some(i) = model_idx.filter(|_| wants_model) {
        return Ok(i);
    }
    let avail: Vec<String> = summaries.iter().map(|s| s.name.clone()).collect();
    Err(crate::CadError::invalid_args(format!(
        "Layout '{layout_arg}' not found. Available: {avail:?}"
    )))
}

pub fn resolve_active_layout_with_reason<'a>(
    doc: &'a CadDocument,
    layout_arg: &str,
    layer_states: &HashMap<String, LayerState>,
) -> Result<(String, Handle, Vec<&'a EntityType>, Vec<LayoutSummary>, String), String> {
    resolve_layout_with_selector(doc, LayoutSelector::Selector(layout_arg), layer_states)
        .map_err(|err| err.message().to_owned())
}

pub fn resolve_layout_with_selector<'a>(
    doc: &'a CadDocument,
    selector: LayoutSelector<'_>,
    layer_states: &HashMap<String, LayerState>,
) -> Result<(String, Handle, Vec<&'a EntityType>, Vec<LayoutSummary>, String), crate::CadError> {
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
    let all_layouts = collect_layouts(doc);
    let mut summaries = Vec::with_capacity(all_layouts.len());
    let mut cached_ents: Vec<(String, Handle, Vec<&'a EntityType>, usize, usize)> = Vec::new();

    for (raw_name, br_h) in all_layouts {
        let ents = layout_entities(doc, br_h);
        let mut vis = 0usize;
        let mut ann = 0usize;
        let mut direct_texts = 0usize;
        let mut native_tables = 0usize;
        for e in &ents {
            if entity_is_visible(e, layer_states) {
                vis += 1;
                native_tables += usize::from(matches!(e, EntityType::Table(_)));
                direct_texts += usize::from(matches!(e, EntityType::Text(_) | EntityType::MText(_)));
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
            direct_texts,
            direct_native_tables: native_tables,
            block_handle: br_h,
        });
        cached_ents.push((raw_name, br_h, ents, vis, ann));
    }

    let model_handle = model_block_handle(doc);
    let model_idx = summaries.iter().position(|s| Some(s.block_handle) == model_handle);
    match selector {
        LayoutSelector::ExactRaw(raw) => {
            if let Some(i) = summaries.iter().position(|s| s.raw_name == raw) {
                let (raw_name, br_h, ents, _, _) = cached_ents.swap_remove(i);
                return Ok((raw_name, br_h, ents, summaries, "explicit_arg".to_string()));
            }
            let avail: Vec<String> = summaries.iter().map(|s| s.raw_name.clone()).collect();
            return Err(crate::CadError::invalid_args(format!(
                "Layout '{raw}' not found. Available raw names: {avail:?}"
            )));
        }
        LayoutSelector::Selector(layout_arg) => {
            if !layout_arg.is_empty() && !layout_arg.eq_ignore_ascii_case("auto") {
                let i = find_explicit_layout_index(&summaries, layout_arg, model_idx)?;
                let (raw_name, br_h, ents, _, _) = cached_ents.swap_remove(i);
                return Ok((raw_name, br_h, ents, summaries, "explicit_arg".to_string()));
            }
        }
    }

    let active_ps_handle = doc.block_records.get("*Paper_Space").map(|br| br.handle);
    let active_ps_idx = active_ps_handle.and_then(|ps_h| {
        cached_ents
            .iter()
            .position(|(_, bh, _, _, _)| *bh == ps_h)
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
    Err(crate::CadError::empty_drawing("No layouts found in CAD document"))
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

    let model_handle = model_block_handle(doc);
    if let Some(ms) = summaries.iter().find(|s| Some(s.block_handle) == model_handle) {
        if ms.entities > 0 || !summaries.iter().any(|s| s.entities > 0) {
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
    if !is_model_layout(doc, layout_name) {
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
        // An insert on a layer that is off still shows its children on visible layers (#1452).
        if crate::doc_loader::get_ascii_ci(layer_states, eff_layer).is_some_and(|ls| {
            !ls.visible && (!cad_kernel::is_insert(e) || cad_kernel::expander::layer_blocks_container(ls))
        }) {
            return;
        }
        match e {
            EntityType::Text(t) => {
                push_world_text_rot(&parent_mat, t.normal, t.rotation, vis_rots);
            }
            EntityType::MText(m) => {
                push_world_text_rot(&parent_mat, acadrust::Vector3::UNIT_Z, mtext_rotation(m), vis_rots);
            }
            EntityType::AttributeEntity(a) if attrib_display_visible(a, doc.header.attribute_visibility) => {
                push_world_text_rot(&parent_mat, a.normal, a.rotation, vis_rots);
            }
            other if cad_kernel::is_insert(other) => {
                let Some(ins) = cad_kernel::as_insert(other) else {
                    return;
                };
                for att in &ins.attributes {
                    if attrib_display_visible(att, doc.header.attribute_visibility) {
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
pub fn is_finite_box(b: (f64, f64, f64, f64)) -> bool {
    coord_is_valid(b.0)
        && coord_is_valid(b.1)
        && coord_is_valid(b.2)
        && coord_is_valid(b.3)
        && b.0 <= b.2
        && b.1 <= b.3
}

pub fn aabb_of_4(pts: &[(f64, f64); 4]) -> Option<(f64, f64, f64, f64)> {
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

pub(crate) fn doc_style_primary_font<'a>(doc: &'a CadDocument, style_name: &str) -> &'a str {
    let style_name = entity_text_style_name(style_name);
    doc.text_styles
        .iter()
        .find(|st| st.name.eq_ignore_ascii_case(style_name))
        .map(|st| {
            if !st.font_file.trim().is_empty() {
                st.font_file.trim()
            } else if !st.big_font_file.trim().is_empty() {
                st.big_font_file.trim()
            } else {
                st.true_type_font.trim()
            }
        })
        .unwrap_or("")
}

pub fn text_visual_corners_2d(
    t: &acadrust::entities::Text,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
) -> Option<[(f64, f64); 4]> {
    text_visual_corners_2d_with_font(t, decode_ctx, "")
}

/// Visual corners of a TEXT, its value decoded with the font of its text style, as `query`
/// reports them: a style font such as a rebar SHX decodes `%%130..134` to other glyphs.
pub fn text_corners_2d(t: &acadrust::entities::Text, source: TextSource<'_>) -> Option<[(f64, f64); 4]> {
    let font = doc_style_primary_font(source.doc, &t.style);
    text_visual_corners_2d_with_font(t, source.decode, font)
}

/// Non-mutating visual corner estimator using the resolved style font name so
/// rebar glyphs decode accurately and secondary bbox passes never inflate
/// `decode_ctx`'s `undecodable_percent_codes` telemetry.
pub fn text_visual_corners_2d_with_font(
    t: &acadrust::entities::Text,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
    font_name: &str,
) -> Option<[(f64, f64); 4]> {
    if t.value.is_empty() {
        return None;
    }
    let txt = crate::decode_ctx::decode_cad_text_with_registry(
        &t.value,
        font_name,
        &decode_ctx.code_page_name,
        decode_ctx.legacy_encoding,
        Some(&decode_ctx.shx_registry),
    )
    .0;
    let visible = crate::decode_ctx::single_line_visible_text(&txt)?;
    let h = t.height.abs().max(1e-12);
    let est_w = estimate_cad_text_width(visible, h, t.width_factor).max(h * 0.25);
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
    let origin = cad_kernel::transform::ocs_to_wcs_2d(t.normal, anchor.x, anchor.y, anchor.z);
    // Same readable frame as the rendered `PositionedText`: under a mirroring OCS the baseline
    // turns around and the justification swaps, so the box stays on the true advance side.
    let baseline = cad_kernel::ReadableTextBaseline::of_ocs(t.normal, t.rotation);
    Some(baseline.box_corners(origin, (align_x, align_y), (w, h)))
}

/// What the bounds of text need from its drawing: the styles and the decoder.
#[derive(Clone, Copy)]
pub struct TextSource<'a> {
    pub doc: &'a CadDocument,
    pub decode: &'a crate::decode_ctx::DocDecodeCtx,
}

pub fn mtext_visual_corners_2d(
    m: &acadrust::entities::MText,
    source: TextSource<'_>,
) -> Result<Option<[(f64, f64); 4]>, crate::CadError> {
    mtext_visual_corners_2d_with_font(m, source, "")
}

/// Non-mutating MTEXT visual corner estimator using the resolved style font name.
pub fn mtext_visual_corners_2d_with_font(
    m: &acadrust::entities::MText,
    source: TextSource<'_>,
    font_name: &str,
) -> Result<Option<[(f64, f64); 4]>, crate::CadError> {
    checked_mtext_value_corners_2d(m, &m.value, source, font_name)
}

/// An empty label has no extent. A partial layout has no *usable* extent:
/// scene and inspect must report the limit before publishing any bounds.
pub fn checked_mtext_value_corners_2d(
    m: &acadrust::entities::MText,
    value: &str,
    TextSource { doc, decode: decode_ctx }: TextSource<'_>,
    font_name: &str,
) -> Result<Option<[(f64, f64); 4]>, crate::CadError> {
    if value.is_empty() {
        return Ok(None);
    }
    let mappers = cad_kernel::mtext::MTextStackMappers {
        superscript: crate::map_unicode_superscript,
        subscript: crate::map_unicode_subscript,
    };
    // Not `decode_mtext_spans`: that one counts undecodable codes, and bounds run many times.
    let decoded = cad_kernel::mtext::parse_mtext_spans_with_mappers(
        value,
        font_name,
        Some(decode_ctx.legacy_encoding),
        mappers,
        |piece, eff_font| {
            crate::decode_ctx::decode_mtext_span_with_registry(
                piece,
                eff_font,
                &decode_ctx.code_page_name,
                decode_ctx.legacy_encoding,
                Some(&decode_ctx.shx_registry),
            )
            .0
        },
    );
    let style = doc.text_styles.get(entity_text_style_name(&m.style));
    let (base_wf, base_h) = resolve_wf_h(style.map(text_style_wf_h), None, m.height, MTEXT_DEFAULT_WIDTH);
    // The fonts the backends stroke this text with, so the box holds what they draw.
    let shx = style.map(|st| StyleShx {
        registry: &decode_ctx.shx_registry,
        primary: &st.font_file,
        big_font: &st.big_font_file,
    });
    let opts = LayoutOpts { font_advance: None, linked_column_width: None, shx };
    let layout = layout_mtext(m, &decoded, base_h, base_wf, opts);
    if layout.incomplete {
        return Err(crate::CadError::resource_limit("MTEXT exceeds the styled text run limit"));
    }
    let Some([x0, y0, x1, y1]) = layout.extent else {
        return Ok(None);
    };
    let (sr, cr) = mtext_rotation(m).sin_cos();
    // DXF spec: MTEXT insertion_point (group codes 10/20/30) is already in WCS (not OCS).
    let (ox, oy) = (m.insertion_point.x, m.insertion_point.y);
    let corners = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)];
    Ok(Some(corners.map(|(x, y)| (ox + x * cr - y * sr, oy + x * sr + y * cr))))
}

/// Baseline length of an Aligned or Fit ATTRIB/ATTDEF, `None` for any other alignment.
///
/// Like TEXT, the glyphs of these alignments run from the insertion point to the alignment
/// point, so the alignment point is the end of the text and never its anchor (#1165). An
/// unset alignment point (the origin while the insertion point is not) gives a length of 0.
pub fn attrib_fit_span(
    h_align: acadrust::entities::HorizontalAlignment,
    insertion: acadrust::types::Vector3,
    alignment: acadrust::types::Vector3,
) -> Option<f64> {
    use acadrust::entities::HorizontalAlignment as H;
    if !matches!(h_align, H::Aligned | H::Fit) {
        return None;
    }
    let unset = alignment.x == 0.0
        && alignment.y == 0.0
        && (insertion.x != 0.0 || insertion.y != 0.0);
    let span = (alignment.x - insertion.x).hypot(alignment.y - insertion.y);
    Some(if unset || !span.is_finite() { 0.0 } else { span })
}

/// Where a single-line ATTRIB or ATTDEF sits relative to its anchor, from its DXF
/// justification (group 72 horizontal, group 74 vertical; group 73 is field length).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AttribJustification {
    /// Share of the text advance before the anchor: 0 for Left, Aligned and Fit,
    /// 0.5 for Center and Middle, 1 for Right.
    pub align_x: f64,
    /// Share of the text height below the anchor: 1 for Top, 0.5 for Middle (both
    /// group 74 = 2 and group 72 = 4), 0 for Baseline and Bottom.
    pub align_y: f64,
    /// Group 11 holds a point: every justification other than Left/Baseline.
    pub stores_alignment_point: bool,
    /// Group 11 is the anchor the text is placed by. Aligned and Fit store group 11
    /// as the end of the baseline, so their text still starts at group 10.
    pub anchor_is_alignment_point: bool,
}

/// The single DXF justification rule shared by preview, scene geometry, viewport
/// bounds, title-block join and `cad.edit`. A finite group 11 is the anchor whenever
/// this says so, at the block origin too: the origin is a real coordinate (#1233).
pub fn attrib_justification(
    horizontal: acadrust::entities::HorizontalAlignment,
    vertical: acadrust::entities::VerticalAlignment,
) -> AttribJustification {
    use acadrust::entities::{HorizontalAlignment as H, VerticalAlignment as V};
    let stores_alignment_point = horizontal != H::Left || vertical != V::Baseline;
    let v_share = match vertical {
        V::Top => 1.0,
        V::Middle => 0.5,
        V::Baseline | V::Bottom => 0.0,
    };
    let (align_x, align_y, anchor_is_alignment_point) = match horizontal {
        H::Left => (0.0, v_share, stores_alignment_point),
        H::Center => (0.5, v_share, true),
        H::Right => (1.0, v_share, true),
        H::Middle => (0.5, 0.5, true),
        H::Aligned | H::Fit => (0.0, 0.0, false),
    };
    AttribJustification { align_x, align_y, stores_alignment_point, anchor_is_alignment_point }
}

/// Placement view shared by ATTRIB and ATTDEF (DXF groups 10, 11, 40, 41, 50, 72, 74 and 210).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AttribPlacement {
    pub insertion_point: acadrust::types::Vector3,
    pub alignment_point: acadrust::types::Vector3,
    pub normal: acadrust::types::Vector3,
    pub horizontal: acadrust::entities::HorizontalAlignment,
    pub vertical: acadrust::entities::VerticalAlignment,
}

impl From<&acadrust::entities::AttributeEntity> for AttribPlacement {
    fn from(att: &acadrust::entities::AttributeEntity) -> Self {
        Self {
            insertion_point: att.insertion_point,
            alignment_point: att.alignment_point,
            normal: att.normal,
            horizontal: att.horizontal_alignment,
            vertical: att.vertical_alignment,
        }
    }
}

impl From<&acadrust::entities::AttributeDefinition> for AttribPlacement {
    fn from(def: &acadrust::entities::AttributeDefinition) -> Self {
        Self {
            insertion_point: def.insertion_point,
            alignment_point: def.alignment_point,
            normal: def.normal,
            horizontal: def.horizontal_alignment,
            vertical: def.vertical_alignment,
        }
    }
}

impl AttribPlacement {
    pub fn justification(&self) -> AttribJustification {
        attrib_justification(self.horizontal, self.vertical)
    }

    pub fn anchor_ocs(&self) -> acadrust::types::Vector3 {
        attribute_anchor_ocs_point(
            self.horizontal,
            self.vertical,
            self.insertion_point,
            self.alignment_point,
        )
    }

    pub fn anchor_xy(&self) -> (f64, f64) {
        let pt = self.anchor_ocs();
        cad_kernel::transform::ocs_to_wcs_2d(self.normal, pt.x, pt.y, pt.z)
    }
}

/// OCS point an ATTRIB or ATTDEF is anchored at, shared by query, extents, render and the
/// viewport clip so they can never disagree (#1233).
///
/// Any justification other than left/baseline anchors at the alignment point (DXF group 11 is
/// meaningful whenever group 72 or 74 is nonzero), and an explicit origin is a valid anchor,
/// as for TEXT (#1206). Aligned/Fit start at the insertion point and span to the alignment
/// point (#1165). A non-finite alignment point has no defined anchor and keeps the insertion.
pub fn attribute_anchor_ocs_point(
    h_align: acadrust::entities::HorizontalAlignment,
    v_align: acadrust::entities::VerticalAlignment,
    insertion: acadrust::types::Vector3,
    alignment: acadrust::types::Vector3,
) -> acadrust::types::Vector3 {
    let justification = attrib_justification(h_align, v_align);
    let use_align = justification.anchor_is_alignment_point
        && alignment.x.is_finite()
        && alignment.y.is_finite()
        && alignment.z.is_finite();
    if use_align {
        alignment
    } else {
        insertion
    }
}

pub fn attrib_anchor_xy(att: &acadrust::entities::AttributeEntity) -> (f64, f64) {
    let pt = attribute_anchor_ocs_point(
        att.horizontal_alignment,
        att.vertical_alignment,
        att.insertion_point,
        att.alignment_point,
    );
    cad_kernel::transform::ocs_to_wcs_2d(att.normal, pt.x, pt.y, pt.z)
}

pub fn attrib_visual_corners_2d(
    att: &acadrust::entities::AttributeEntity,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
) -> Option<[(f64, f64); 4]> {
    attrib_visual_corners_2d_with_font(att, decode_ctx, "")
}

/// A standalone ATTDEF can show its tag. An INSERT only shows constant defaults.
/// A multiline ATTDEF is laid out like the ATTRIB it makes, so a label over the
/// MTEXT run limit is an error here too, never a missing box.
fn attdef_corners(
    def: &acadrust::entities::AttributeDefinition,
    source: TextSource<'_>,
    nested: bool,
) -> Result<Option<[(f64, f64); 4]>, crate::CadError> {
    let Ok(value) = crate::scene_ir::attdef_value(def, nested) else {
        return Ok(None);
    };
    let att = crate::decode_ctx::attdef_as_attrib(def, value);
    checked_attribute_corners_2d(&att, source)
}

fn attdef_entity_corners(
    e: &EntityType,
    source: TextSource<'_>,
    nested: bool,
) -> Option<Result<Option<[(f64, f64); 4]>, crate::CadError>> {
    let EntityType::AttributeDefinition(def) = e else {
        return None;
    };
    Some(attdef_corners(def, source, nested))
}

/// Keep the same finite-pair rule for attached and constant attributes.
fn placed_attribute_bbox(
    pts: [(f64, f64); 4],
    mat: &crate::transform::Mat4,
) -> Option<(f64, f64, f64, f64)> {
    let mut valid = pts.into_iter().map(|(x, y)| mat.apply_xy(x, y))
        .filter(|(x, y)| x.is_finite() && y.is_finite());
    let (x, y) = valid.next()?;
    Some(valid.fold((x, y, x, y), |(x0, y0, x1, y1), (u, v)| {
        (x0.min(u), y0.min(v), x1.max(u), y1.max(v))
    }))
}

/// Visual corners of an attribute, its text decoded with the font of its text style.
pub fn attribute_corners_2d(
    att: &acadrust::entities::AttributeEntity,
    source: TextSource<'_>,
) -> Option<[(f64, f64); 4]> {
    optional_estimate(checked_attribute_corners_2d(att, source)).flatten()
}

/// An embedded MTEXT has its own style, attachment and WCS insertion point.
/// Its host's single-line value and OCS anchor cannot bound the laid-out rows.
/// Like [`attrib_visual_corners_2d_with_font`] this measures the value as if shown:
/// display policy (`$ATTMODE`, group 70/60 flags, layers) belongs to the caller,
/// since editing still measures hidden values.
pub fn checked_attribute_corners_2d(
    att: &acadrust::entities::AttributeEntity,
    source: TextSource<'_>,
) -> Result<Option<[(f64, f64); 4]>, crate::CadError> {
    let font = doc_style_primary_font(source.doc, &att.text_style);
    if let Some(m) = source.decode.attrib_mtext(source.doc, att, font) {
        let mfont = doc_style_primary_font(source.doc, &m.style);
        return mtext_visual_corners_2d_with_font(&m, source, mfont);
    }
    Ok(attrib_visual_corners_2d_with_font(att, source.decode, font))
}

/// Estimate glyph bounds after the caller has applied display policy. Editing also
/// measures hidden values, so this calculation must not consult attribute flags.
pub fn attrib_visual_corners_2d_with_font(
    att: &acadrust::entities::AttributeEntity,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
    font_name: &str,
) -> Option<[(f64, f64); 4]> {
    if att.value.is_empty() {
        return None;
    }
    let txt = crate::decode_ctx::decode_cad_text_with_registry(
        &att.value,
        font_name,
        &decode_ctx.code_page_name,
        decode_ctx.legacy_encoding,
        Some(&decode_ctx.shx_registry),
    )
    .0;
    let trimmed = txt.trim();
    if trimmed.is_empty() {
        return None;
    }
    let h = att.height.abs().max(1e-12);
    let est_w = estimate_cad_text_width(trimmed, h, att.width_factor).max(h * 0.25);
    // Aligned/Fit: left-anchored at the insertion point over the baseline span, as for TEXT.
    let fit = attrib_fit_span(att.horizontal_alignment, att.insertion_point, att.alignment_point);
    let w = match fit {
        Some(span) if span > h * 0.05 => span,
        _ => est_w,
    };
    let justification = attrib_justification(att.horizontal_alignment, att.vertical_alignment);
    let (align_x, align_y) = (justification.align_x, justification.align_y);
    let baseline = cad_kernel::ReadableTextBaseline::of_ocs(att.normal, att.rotation);
    Some(baseline.box_corners(attrib_anchor_xy(att), (align_x, align_y), (w, h)))
}


/// Exact SE(3) `Mat4` bounding-box evaluator for insert-safe geometric leaf entities
/// (excluding `Line`/`Point` which carry dedicated segment/point clippers inside
/// [`exact_insert_bbox_mat4_with_clips`], and excluding `TEXT`/`TABLE`/`DIMENSION`/`3DSOLID`/etc.
/// that must fall back to cached `blk_bboxes`).
///
/// Returns `Some(bbox_opt)` when `e` is handled analytically, or `None` when `e` is outside
/// the exact-insert geometric subset.
fn exact_insert_leaf_bbox_mat4<'a>(
    e: &EntityType,
    world: &crate::transform::Mat4,
    source: impl FnOnce() -> TextSource<'a>,
) -> Option<Option<(f64, f64, f64, f64)>> {
    use cad_kernel::entity_geom::conic as conic_rule;
    // Conics read the same defined-geometry rule as the loader probe and the scene/render
    // extractors (like the polyline arms below, whose bbox helpers apply theirs): an undefined
    // conic (e.g. a NaN/Inf OCS normal that `normalize_ocs_normal` would quietly turn into +Z)
    // contributes no bounds instead of an INSERT extent nothing else draws or measures.
    match e {
        EntityType::Tolerance(tol) => Some(
            tolerance::Layout::new(tol, source()).bounds(|x, y| world.apply_xy(x, y)),
        ),
        EntityType::Shape(shp) => Some(shape_leaf_bbox_mat4(shp, world)),
        EntityType::Circle(c) => Some(
            conic_rule::circle_is_valid(c)
                .then(|| world.transform_circle_bbox_xy(c.center, c.radius, c.normal))
                .flatten(),
        ),
        EntityType::Arc(a) => Some(
            conic_rule::arc_is_valid(a)
                .then(|| {
                    world.transform_arc_bbox_xy(
                        a.center,
                        a.radius,
                        a.start_angle,
                        a.end_angle,
                        a.normal,
                    )
                })
                .flatten(),
        ),
        EntityType::Ellipse(el) => Some(
            conic_rule::ellipse_is_valid(el)
                .then(|| world.project_ellipse(el).and_then(|arc| arc.bbox()))
                .flatten(),
        ),
        EntityType::LwPolyline(lp) => Some(
            cad_kernel::entity_geom::polyline::lwpolyline_bbox_xy(lp, world)
                .map(|[x0, y0, x1, y1]| (x0, y0, x1, y1))
                .filter(|&b| is_finite_box(b)),
        ),
        EntityType::Polyline2D(pl) => Some(
            cad_kernel::entity_geom::polyline::polyline2d_bbox_xy(pl, world)
                .map(|[x0, y0, x1, y1]| (x0, y0, x1, y1))
                .filter(|&b| is_finite_box(b)),
        ),
        EntityType::Hatch(h) if !h.is_mpolygon => {
            let plane = hatch_plane(h, world);
            Some(point_bounds(
                hatch_boundary_loops(&h.paths, &plane, usize::MAX)
                    .into_iter()
                    .flatten()
                    .map(|[x, y]| (x, y)),
            ))
        }
        EntityType::Spline(sp) => Some(spline_bbox(sp, *world)),
        EntityType::Solid(s) => {
            let mut sx0 = f64::INFINITY;
            let mut sy0 = f64::INFINITY;
            let mut sx1 = f64::NEG_INFINITY;
            let mut sy1 = f64::NEG_INFINITY;
            for c in [s.first_corner, s.second_corner, s.third_corner, s.fourth_corner] {
                let (wx, wy) = world.apply_ocs_xy(s.normal, c.x, c.y, c.z);
                if wx.is_finite() && wy.is_finite() {
                    sx0 = sx0.min(wx);
                    sy0 = sy0.min(wy);
                    sx1 = sx1.max(wx);
                    sy1 = sy1.max(wy);
                }
            }
            let b = (sx0, sy0, sx1, sy1);
            Some(is_finite_box(b).then_some(b))
        }
        EntityType::Mesh(mesh) if crate::fidelity_ext::mesh_projection_uses_z(world) => {
            Some(point_bounds(
                mesh.vertices
                    .iter()
                    .map(|p| world.apply_xyz_xy(p.x, p.y, p.z)),
            ))
        }
        EntityType::PolyfaceMesh(mesh) if crate::fidelity_ext::mesh_projection_uses_z(world) => {
            Some(point_bounds(
                mesh.vertices
                    .iter()
                    .map(|p| world.apply_xyz_xy(p.location.x, p.location.y, p.location.z)),
            ))
        }
        EntityType::PolygonMesh(mesh) if crate::fidelity_ext::mesh_projection_uses_z(world) => {
            Some(point_bounds(
                mesh.vertices
                    .iter()
                    .map(|p| world.apply_xyz_xy(p.location.x, p.location.y, p.location.z)),
            ))
        }
        _ => None,
    }
}

fn leaf_exploded_acis_bbox(e: &EntityType) -> Option<(f64, f64, f64, f64)> {
    let exploded = crate::explode::expand_shared(e);
    if exploded.items.is_empty() {
        return None;
    }
    let cam = cad_kernel::transform::OrthoCamera3D::top_down();
    let mut xmin = f64::INFINITY;
    let mut ymin = f64::INFINITY;
    let mut xmax = f64::NEG_INFINITY;
    let mut ymax = f64::NEG_INFINITY;
    let mut any = false;
    for sub in &exploded.items {
        for (pts2d, _) in crate::explode::project_exploded_entity_2d(sub, &cam) {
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
    any.then_some((xmin, ymin, xmax, ymax))
}

fn leaf_custom_or_proxy_bbox(
    e: &EntityType,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
    dim_scale: f64,
) -> Option<(f64, f64, f64, f64)> {
    if let Some(dec) = crate::protocol::decode_single_tarch_dxf_entity_scaled(e, dim_scale) {
        if let Some(b) = dec.bbox_2d() {
            return Some(b);
        }
    }
    if let Some(pf) = crate::fidelity_ext::extract_proxy_fallback_with_ctx(e, decode_ctx) {
        if !pf.is_placeholder {
            if let Some(((x0, y0), (x1, y1))) = pf.bounds {
                let is_zero = x0.abs() < 1e-12
                    && y0.abs() < 1e-12
                    && x1.abs() < 1e-12
                    && y1.abs() < 1e-12;
                if !is_zero {
                    return Some((x0, y0, x1, y1));
                }
            }
        }
    }
    None
}

// Keep the actual endpoints for callers that apply a parent INSERT later.
// Opposite bbox corners lose the slope of a descending line under rotation.
fn projected_line_endpoints(
    line: &acadrust::entities::Line,
    world: &cad_kernel::transform::Mat4,
) -> Option<[(f64, f64); 2]> {
    if cad_kernel::entity_geom::polyline::is_degenerate_origin_line(line, world) {
        return None;
    }
    Some([line.start, line.end].map(|v| world.apply_xyz_xy(v.x, v.y, v.z)))
}

/// Single authoritative 2D XY bounding-box evaluator for leaf CAD entities under an arbitrary
/// SE(3) `world` transform (`Mat4::IDENTITY`, UCS rotation, or block-cell `Mat4`).
///
/// Degenerate origin `LINE`s (`is_degenerate_origin_line`) and `[0, 0, 0, 0]` fallback
/// `e.bounding_box()` entities (including `3DFACE`) are filtered on their own coordinates, so
/// origin placeholders never pull large-coordinate sheets back to `(0, 0)`.
pub fn leaf_entity_bbox_mat4(
    e: &EntityType,
    world: &crate::transform::Mat4,
    is_identity_world: bool,
    source: TextSource<'_>,
) -> Option<(f64, f64, f64, f64)> {
    estimated_bounds(leaf_entity_bbox_mat4_scaled(e, world, is_identity_world, source, 1.0))
}

/// Optional rendering estimates have no error channel. Never use a partial
/// rectangle for culling. The visible leaf walk reports the layout failure.
pub fn estimated_bounds(bounds: Result<Option<(f64, f64, f64, f64)>, crate::CadError>) -> Option<(f64, f64, f64, f64)> {
    optional_estimate(bounds).flatten()
}

fn optional_estimate<T>(bounds: Result<T, crate::CadError>) -> Option<T> {
    match bounds {
        Ok(bounds) => Some(bounds),
        Err(error) => {
            crate::cad_trace::emit("bounds.unavailable", serde_json::json!({"reason": error.to_string()}));
            None
        }
    }
}

/// The four vertices of the Scene IR anchor, before any bounding rectangle
/// is taken. Keep elevation until the parent INSERT has transformed the shape.
pub(crate) fn shape_placeholder_points(
    shp: &acadrust::entities::Shape,
    world: &crate::transform::Mat4,
) -> [[f64; 2]; 4] {
    let r = (shp.size.abs() * 0.5).max(1e-12);
    let p = shp.insertion_point;
    [[0.0, -r], [r, 0.0], [0.0, r], [-r, 0.0]].map(|[dx, dy]| {
        world.apply_ocs_xy(shp.normal, p.x + dx, p.y + dy, p.z).into()
    })
}

fn shape_leaf_bbox_mat4(
    shp: &acadrust::entities::Shape,
    world: &crate::transform::Mat4,
) -> Option<(f64, f64, f64, f64)> {
    cad_kernel::geom2d::bbox_from_points(&shape_placeholder_points(shp, world)).map(Into::into)
}

/// Dimension-scale-aware variant of [`leaf_entity_bbox_mat4`] for custom proxy decoding.
pub fn leaf_entity_bbox_mat4_scaled(
    e: &EntityType,
    world: &crate::transform::Mat4,
    is_identity_world: bool,
    source: TextSource<'_>,
    dim_scale: f64,
) -> Result<Option<(f64, f64, f64, f64)>, crate::CadError> {
    let decode_ctx = source.decode;
    if let Some(bb) = exact_insert_leaf_bbox_mat4(e, world, || source) {
        return Ok(bb);
    }
    let box_of_4 = |pts: [(f64, f64); 4]| -> Option<(f64, f64, f64, f64)> {
        if is_identity_world {
            aabb_of_4(&pts)
        } else {
            let xformed = pts.map(|(x, y)| world.apply_xy(x, y));
            aabb_of_4(&xformed)
        }
    };
    let transform_raw_box = |b: (f64, f64, f64, f64)| -> Option<(f64, f64, f64, f64)> {
        if !is_finite_box(b) {
            return None;
        }
        if is_identity_world {
            Some(b)
        } else {
            box_of_4([(b.0, b.1), (b.2, b.1), (b.2, b.3), (b.0, b.3)])
        }
    };
    Ok(match e {
        EntityType::Ray(_)
        | EntityType::XLine(_)
        | EntityType::Viewport(_) => None,
        EntityType::AttributeDefinition(def) => attdef_corners(def, source, false)?.and_then(box_of_4),
        EntityType::Point(p) => {
            let (wx, wy) = world.apply_xyz_xy(p.location.x, p.location.y, p.location.z);
            let b = (wx, wy, wx, wy);
            is_finite_box(b).then_some(b)
        }
        EntityType::Line(l) => {
            let Some([(x0, y0), (x1, y1)]) = projected_line_endpoints(l, world) else {
                return Ok(None);
            };
            let b = (x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1));
            is_finite_box(b).then_some(b)
        }
        EntityType::Text(t) => text_visual_corners_2d(t, decode_ctx).and_then(|pts| box_of_4(pts)),
        EntityType::MText(m) => {
            mtext_visual_corners_2d(m, source)?.and_then(|pts| box_of_4(pts))
        }
        EntityType::AttributeEntity(att) => {
            if !attrib_display_visible(att, source.doc.header.attribute_visibility) {
                return Ok(None);
            }
            let corners = if HostTextSyntax::of_attrib(att) == HostTextSyntax::MText {
                checked_attribute_corners_2d(att, source)?
            } else {
                attrib_visual_corners_2d(att, decode_ctx)
            };
            corners.and_then(box_of_4)
        }
        other if cad_kernel::is_insert(other) => {
            let Some(ins) = cad_kernel::as_insert(other) else { return Ok(None) };
            let (x, y) = world.apply_ocs_xy(
                ins.normal,
                ins.insert_point.x,
                ins.insert_point.y,
                ins.insert_point.z,
            );
            let b = (x, y, x, y);
            is_finite_box(b).then_some(b)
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
                transform_raw_box((xmin, ymin, xmax, ymax))
            } else {
                None
            }
        }
        EntityType::Hatch(h) => {
            // MPolygon hatch variant (standard Hatch is already handled by `exact_insert_leaf_bbox_mat4`).
            let plane = hatch_plane(h, world);
            point_bounds(
                hatch_boundary_loops(&h.paths, &plane, usize::MAX)
                    .into_iter()
                    .flatten()
                    .map(|[x, y]| (x, y)),
            )
        }
        // `bounding_box()` below counts a spline frame, so such a polyline is read here too.
        EntityType::Polyline3D(p) if !is_identity_world || matches!(polyline3d_curve(p), Cow::Owned(_)) => point_bounds(
            polyline3d_curve(p).iter().map(|v| world.apply_xyz_xy(v.position.x, v.position.y, v.position.z)),
        ),
        EntityType::Polyline(p) if !is_identity_world => point_bounds(
            p.vertices
                .iter()
                .map(|v| world.apply_xy(v.location.x, v.location.y)),
        ),
        EntityType::Solid3D(_)
        | EntityType::Region(_)
        | EntityType::Surface(_)
        | EntityType::Body(_)
        | EntityType::MLine(_) => leaf_exploded_acis_bbox(e).and_then(transform_raw_box),
        EntityType::Unknown(_) | EntityType::Extended(_) => {
            leaf_custom_or_proxy_bbox(e, decode_ctx, dim_scale).and_then(transform_raw_box)
        }
        // Block content is drawn wherever the leader is, nested or not, so frame it by its
        // block here too. The block walk handles leaders nested in that block itself, with
        // its own cycle stack, so this arm is never re-entered for the same chain.
        _ if crate::entity_geom::leader::placed_block_leader(source.doc, e).is_some() => {
            multileader_block_leaf_bbox(e, world, source)?
        }
        // Its own bounds leave out the text. Without text, the text point can be an unused zero.
        EntityType::MultiLeader(ml) if ml.text().is_some_and(|text| !text.is_empty()) => {
            crate::entity_geom::leader::extract_multileader(ml, decode_ctx, 1.0, |x, y| world.apply_xy(x, y))
                .map(|ex| (ex.bbox[0], ex.bbox[1], ex.bbox[2], ex.bbox[3]))
        }
        _ => {
            // Preserves existing `e.bounding_box()` + `is_zero` semantics (including `3DFACE`).
            let bb = e.bounding_box();
            let is_zero = bb.min.x.abs() < 1e-12
                && bb.min.y.abs() < 1e-12
                && bb.max.x.abs() < 1e-12
                && bb.max.y.abs() < 1e-12;
            if is_zero {
                return Ok(None);
            }
            transform_raw_box((bb.min.x, bb.min.y, bb.max.x, bb.max.y))
        }
    })
}

/// A block MULTILEADER measured on its own, outside a block walk: its content block is
/// walked from its definition, as an INSERT of that block at the top level would be. With no
/// caller states the document layer table decides visibility, read in place rather than
/// rebuilt for every leader. Walks that carry viewport states or XCLIPs measure block leaders
/// through [`LeaderContentBounds`] instead.
fn multileader_block_leaf_bbox(
    e: &EntityType,
    world: &crate::transform::Mat4,
    source: TextSource<'_>,
) -> Result<Option<(f64, f64, f64, f64)>, crate::CadError> {
    let Some((ml, content)) = crate::entity_geom::leader::placed_block_leader(source.doc, e) else {
        return Ok(None);
    };
    let leaf = BlockLeafBounds { decode: source.decode, shown: None };
    let mut stack = Vec::with_capacity(MAX_BLOCK_DEPTH + 2);
    LeaderContentBounds::new(source.doc, leaf, None, None).measure(ml, content, world, 0, &mut stack)
}

/// Frame of a block MULTILEADER from a content block box the caller measured itself, in
/// definition coordinates of that block, placed by `world`. `layer_states` decides which
/// instance values are shown; `None` reads the document layer table.
pub fn block_multileader_bounds(
    source: TextSource<'_>,
    ml: &acadrust::entities::MultiLeader,
    content_box: Option<(f64, f64, f64, f64)>,
    layer_states: Option<&HashMap<String, LayerState>>,
    world: &crate::transform::Mat4,
) -> Option<(f64, f64, f64, f64)> {
    crate::entity_geom::leader::multileader_bounds(
        source,
        ml,
        |_| content_box,
        layer_states,
        world,
        |x, y| world.apply_xy(x, y),
    )
    .map(Into::into)
}

/// Block MULTILEADERs met by one walk: their content blocks read the walk's own layer states
/// and XCLIP index, and share one memo and step budget, so every leader of the same block is
/// walked once.
pub struct LeaderContentBounds<'a> {
    doc: &'a CadDocument,
    leaf: BlockLeafBounds<'a>,
    layer_states: Option<&'a HashMap<String, LayerState>>,
    xclip_index: Option<&'a crate::scene_ir::XClipIndex>,
    memo: HashMap<(String, bool), CachedBlockBbox>,
    steps: usize,
}

impl<'a> LeaderContentBounds<'a> {
    /// `layer_states` `None` reads the document layer table; an XCLIP index `None` looks up
    /// the boundary of each nested insert on its own.
    pub fn new(
        doc: &'a CadDocument,
        leaf: BlockLeafBounds<'a>,
        layer_states: Option<&'a HashMap<String, LayerState>>,
        xclip_index: Option<&'a crate::scene_ir::XClipIndex>,
    ) -> Self {
        Self { doc, leaf, layer_states, xclip_index, memo: HashMap::new(), steps: BLOCK_BBOX_STEPS }
    }

    /// Frame of `ml`, whose content block is `content`, placed by `world`. `stack` is the
    /// walk's block stack, so a leader inside its own content block stops at the cycle.
    pub fn measure(
        &mut self,
        ml: &acadrust::entities::MultiLeader,
        content: &str,
        world: &crate::transform::Mat4,
        depth: usize,
        stack: &mut Vec<String>,
    ) -> Result<Option<(f64, f64, f64, f64)>, crate::CadError> {
        let (content_box, _, _) = compute_block_bbox_rec(
            self.doc,
            &self.leaf,
            content,
            self.layer_states,
            self.xclip_index,
            depth,
            // The leader is shown, so layer "0" of its content follows a shown layer.
            false,
            stack,
            &mut self.memo,
            &mut self.steps,
        )?;
        let source = TextSource { doc: self.doc, decode: self.leaf.decode };
        Ok(block_multileader_bounds(source, ml, content_box, self.layer_states, world))
    }
}

#[cfg(any(test, feature = "test-probes"))]
pub fn entity_raw_bbox_2d(e: &EntityType) -> Option<(f64, f64, f64, f64)> {
    let source = TextSource {
        doc: &CadDocument::new(),
        decode: &crate::decode_ctx::DocDecodeCtx::default_western(),
    };
    leaf_entity_bbox_mat4(e, &crate::transform::Mat4::IDENTITY, true, source)
}

pub fn entity_raw_bbox_2d_in_doc(e: &EntityType, source: TextSource<'_>) -> Result<Option<(f64, f64, f64, f64)>, crate::CadError> {
    let dim_scale = source.doc.header.dim_scale;
    leaf_entity_bbox_mat4_scaled(e, &crate::transform::Mat4::IDENTITY, true, source, dim_scale)
}

/// Bounds of the same definition, text and anonymous-block points used by Scene IR.
/// Project each point before taking extrema so a rotated dimension stays tight.
pub fn dimension_bounds_2d(
    doc: &CadDocument,
    entity: &EntityType,
    dim: &acadrust::entities::Dimension,
    project: impl Fn(f64, f64) -> (f64, f64),
) -> Result<Option<(f64, f64, f64, f64)>, crate::CadError> {
    let points = dimension_bbox_points_2d(doc, entity, dim)?;
    Ok(point_bounds(points.into_iter().map(|(x, y)| project(x, y))))
}

mod dimension_graphics;
pub use dimension_graphics::{dimension_graphics_budget, DIMENSION_EXPANSION_LIMIT};

/// A prefix cannot certify the extent of the whole dimension.
fn checked_dimension_children(handles: &[Handle]) -> Result<&[Handle], crate::CadError> {
    if handles.len() > MAX_DIMENSION_GRAPHICS_CHILDREN {
        return Err(crate::CadError::resource_limit(format!(
            "DIMENSION graphics exceed the {MAX_DIMENSION_GRAPHICS_CHILDREN}-child limit"
        )));
    }
    Ok(handles)
}

pub fn dimension_bbox_points_2d(
    doc: &CadDocument,
    dim_ent: &EntityType,
    d: &acadrust::entities::Dimension,
) -> Result<Vec<(f64, f64)>, crate::CadError> {
    dimension_bbox_points_2d_with_layers(doc, None, dim_ent, d)
}

/// [`dimension_bbox_points_2d`] with the caller's layer states for `doc`, so a caller that
/// measures many dimensions (or sits inside an xref with effective states) walks INSERT-bearing
/// graphics with the same layers it renders with instead of rebuilding them per dimension.
pub fn dimension_bbox_points_2d_with_layers(
    doc: &CadDocument,
    layers: Option<&HashMap<String, LayerState>>,
    dim_ent: &EntityType,
    d: &acadrust::entities::Dimension,
) -> Result<Vec<(f64, f64)>, crate::CadError> {
    use acadrust::entities::Dimension;
    let base = d.base();
    let mut pts = Vec::with_capacity(24);
    let mut push_valid = |x: f64, y: f64| {
        if coord_is_valid(x) && coord_is_valid(y) {
            pts.push((x, y));
        }
    };

    // 1. Text middle point, where the label is drawn
    if let Some((tx, ty)) = dimension_text_middle_wcs(d) {
        push_valid(tx, ty);
    }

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
            if da.has_leader {
                push_vec3(da.first_leader_point);
                push_vec3(da.second_leader_point);
            }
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
    if let Some(dbr) = crate::explode::dimension_graphics_block(doc, bname) {
        dimension_graphics::collect(
            TextSource { doc, decode: &decode_ctx },
            layers,
            dim_ent,
            d,
            checked_dimension_children(&dbr.entity_handles)?,
            &mut push_valid,
        )?;
    } else {
        for sub in crate::explode::explode_blockless_dimension(doc, dim_ent) {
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
                    let font = doc_style_primary_font(doc, &t.style);
                    if let Some(corners) = text_visual_corners_2d_with_font(&t, &decode_ctx, font) {
                        for (cx, cy) in corners {
                            push_valid(cx, cy);
                        }
                    }
                }
                EntityType::MText(m) => {
                    let font = doc_style_primary_font(doc, &m.style);
                    if let Some(corners) =
                        mtext_visual_corners_2d_with_font(&m, TextSource { doc, decode: &decode_ctx }, font)?
                    {
                        for (cx, cy) in corners {
                            push_valid(cx, cy);
                        }
                    }
                }
                _ => {
                    if let Some((bx0, by0, bx1, by1)) =
                        entity_raw_bbox_2d_in_doc(&sub, TextSource { doc, decode: &decode_ctx })?
                    {
                        push_valid(bx0, by0);
                        push_valid(bx1, by1);
                    }
                }
            }
        }
    }
    Ok(pts)
}

/// Propagate `"{child_block_lower}|..."` host/parent layer overrides into `child.layer_states`,
/// restoring clean stripped canonical names so nested XREFs (`XR1|XR2|LAYER`) and non-plottable
/// layer exclusions share identical effective `LayerState` tables across `scene_ir` and `rich_ir`.
pub fn effective_xref_layer_states(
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
            // A host override can switch the xref layer on or off, but never makes a layer the
            // xref drawing itself can never plot (Defpoints, constraint system layers) plottable
            // again: consumers such as `hide_unplottable` read only `plottable` (#1329).
            ovr.plottable &= !cad_kernel::is_never_plotted_layer(sub_key);
            merged.insert(sub_key.to_string(), ovr);
        }
    }
    merged
}

/// How a block child shows when its placing `INSERT` hands an OFF layer to layer-`"0"`
/// children (`parent_off`): `None` when hidden, else whether the child, as an `INSERT`, hands
/// OFF on to its own. Like the expander, an `INSERT` on an OFF (unfrozen) layer still shows its
/// children on other layers (`layer_blocks_container`); leaves follow `layer_hides_leaf`.
pub fn block_child_shown(
    doc: &CadDocument,
    common: &acadrust::entities::EntityCommon,
    is_insert: bool,
    layer_states: Option<&HashMap<String, LayerState>>,
    parent_off: bool,
) -> Option<bool> {
    const INHERITED: &str = "\x00__inherited_layer__";
    if common.invisible {
        return None;
    }
    let eff = cad_kernel::effective_child_layer(&common.layer, INHERITED, 1);
    if eff == INHERITED {
        return (is_insert || !parent_off).then_some(parent_off);
    }
    let (frozen, hidden) = match layer_states {
        Some(ls_map) => crate::doc_loader::get_ascii_ci(ls_map, eff)
            .map_or((false, false), |ls| (ls.frozen, !ls.visible)),
        None => doc.layers.get(eff).map_or((false, false), |ly| {
            (ly.is_frozen(), !(ly.is_visible() && !ly.is_frozen() && !ly.is_off()))
        }),
    };
    if is_insert {
        (!frozen).then_some(hidden)
    } else {
        (!hidden).then_some(false)
    }
}

/// [`block_child_shown`] for an entity of a block definition, as the block bounds paths measure
/// it. A member on a dimensional-constraint system layer never plots, so like a top-level one it
/// frames nothing, at any nesting depth (#1329).
///
/// Deliberate trade-off: an `INSERT` on a constraint layer drops its whole subtree from framing
/// (here, in `InsertBoxWalk::member_shown`, in the sparse-insert expansion and in
/// [`OffInsertFrame::of_insert`] when the constraint layer is OFF), unlike an `INSERT` on an
/// ordinary OFF layer, whose members on visible layers still frame ([`OffInsertFrame`]).
/// PDF export's `hide_unplottable` only turns the constraint layer invisible, i.e. OFF-like, so in
/// theory such members could still draw outside the frame. AutoCAD never puts an `INSERT` on these
/// hidden system layers, so the simpler rule stays; align it with the OFF semantics if a real
/// drawing ever does.
pub fn block_entity_shown(
    doc: &CadDocument,
    e: &EntityType,
    layer_states: Option<&HashMap<String, LayerState>>,
    parent_off: bool,
) -> Option<bool> {
    if cad_kernel::is_dynamic_constraint_layer(&e.common().layer) {
        return None;
    }
    block_child_shown(doc, e.common(), cad_kernel::is_insert(e), layer_states, parent_off)
}

/// `parent_off`: the owner of `ins` hands an OFF layer to its layer-`"0"` children
/// (`block_child_shown`); `false` for a top-level `INSERT`, whose own layer still counts.
#[allow(clippy::too_many_arguments)]
pub fn transform_insert_local_box_rotated_with_layers(
    doc: &CadDocument,
    ins: &acadrust::entities::Insert,
    blk_box: Option<(f64, f64, f64, f64)>,
    layer_states: Option<&HashMap<String, LayerState>>,
    xclip_index: Option<&crate::scene_ir::XClipIndex>,
    cos_a: f64,
    sin_a: f64,
    do_rot: bool,
    parent_off: bool,
    decode: Option<&crate::decode_ctx::DocDecodeCtx>,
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
        let fallback = std::cell::LazyCell::new(|| crate::decode_ctx::DocDecodeCtx::from_doc(doc, None));
        let decode_ctx = decode.unwrap_or_else(|| &**fallback);
        if let Some(ins_off) = block_child_shown(doc, &ins.common, true, layer_states, parent_off) {
            // A MINSERT shows its ATTRIBs in every cell moved by the cell offset (#1371); the
            // offset is affine in (row, col), so the corner cells bound every cell exactly.
            let (corner_cells, _) = cad_kernel::expand_insert_corner_cells_se3(
                ins,
                acadrust::types::Vector3::ZERO,
                None,
                cad_kernel::MAX_MINSERT_DIM,
            );
            let offsets = cad_kernel::minsert_attrib_offsets_xy(ins, &corner_cells);
            for att in &ins.attributes {
                if !attrib_display_visible(att, doc.header.attribute_visibility)
                    || block_child_shown(doc, &att.common, false, layer_states, ins_off).is_none()
                {
                    continue;
                }
                // Laid out as shown (a multiline label as its MTEXT); an unmeasurable
                // label leaves the whole box unknown rather than shrinking it.
                let source = TextSource { doc, decode: decode_ctx };
                if let Some(pts) = optional_estimate(checked_attribute_corners_2d(att, source))? {
                    let shown = pts
                        .iter()
                        .flat_map(|&(ax, ay)| offsets.iter().map(move |&(dx, dy)| (ax + dx, ay + dy)));
                    for (ax, ay) in shown {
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
    }

    if any && is_finite_box((xmin, ymin, xmax, ymax)) {
        Some((xmin, ymin, xmax, ymax))
    } else {
        None
    }
}

/// Bounds of an entity whose extent the drawing does not store, such as the page of an attached
/// PDF, in the coordinates of its owner. `None` leaves the entity to its stored geometry.
pub type ShownBounds<'a> = &'a dyn Fn(&EntityType) -> Option<(f64, f64, f64, f64)>;

/// How the leaves of a block are measured.
#[derive(Clone, Copy)]
pub struct BlockLeafBounds<'a> {
    pub decode: &'a crate::decode_ctx::DocDecodeCtx,
    pub shown: Option<ShownBounds<'a>>,
}

impl BlockLeafBounds<'_> {
    /// Bounds of a leaf that is neither an insert nor an attribute definition, in the
    /// coordinates of its block.
    pub fn leaf(&self, doc: &CadDocument, e: &EntityType) -> Result<Option<(f64, f64, f64, f64)>, crate::CadError> {
        if let Some(bounds) = self.shown.and_then(|shown| shown(e)) {
            return Ok(Some(bounds));
        }
        match e {
            EntityType::Dimension(d) => dimension_bounds_2d(doc, e, d, |x, y| (x, y)),
            _ => entity_raw_bbox_2d_in_doc(e, TextSource { doc, decode: self.decode }),
        }
    }

    /// Bounds of a block member that is not an insert, in the coordinates of its block. Block
    /// members have instance semantics even when the INSERT transform is identity, so an
    /// attribute definition contributes only a visible constant default.
    pub fn member(&self, doc: &CadDocument, e: &EntityType) -> Result<Option<(f64, f64, f64, f64)>, crate::CadError> {
        if let Some(corners) = attdef_entity_corners(e, TextSource { doc, decode: self.decode }, true) {
            return Ok(corners?.and_then(|pts| aabb_of_4(&pts)));
        }
        self.leaf(doc, e)
    }
}

#[derive(Clone, Copy)]
pub struct CachedBlockBbox {
    pub bbox: Option<(f64, f64, f64, f64)>,
    pub subtree_inserts: usize,
}

/// `parent_off`: the `INSERT` placing the block hands an OFF layer to its layer-`"0"` children,
/// so only children on other layers count (`block_child_shown`); `memo` keys it apart.
#[allow(clippy::too_many_arguments)]
pub fn compute_block_bbox_rec(
    doc: &CadDocument,
    leaf: &BlockLeafBounds<'_>,
    block_name: &str,
    layer_states: Option<&HashMap<String, LayerState>>,
    xclip_index: Option<&crate::scene_ir::XClipIndex>,
    depth: usize,
    parent_off: bool,
    stack: &mut Vec<String>,
    memo: &mut HashMap<(String, bool), CachedBlockBbox>,
    step_budget: &mut usize,
) -> Result<(Option<(f64, f64, f64, f64)>, usize, bool), crate::CadError> {
    if check_block_expand(depth, block_name, stack) != BlockExpandGuard::Allow {
        return Ok((None, 0, true));
    }
    let memo_key = (block_name.to_ascii_lowercase(), parent_off);
    if let Some(&cached) = memo.get(&memo_key) {
        if depth.saturating_add(cached.subtree_inserts) < MAX_BLOCK_DEPTH {
            return Ok((cached.bbox, cached.subtree_inserts, false));
        }
    }
    if *step_budget == 0 {
        return Ok((None, 0, true));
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
            let Some(child_off) = block_entity_shown(doc, e, layer_states, parent_off) else {
                continue;
            };
            let bb_opt = match e {
                other if cad_kernel::is_insert(other) => {
                    if let Some(sub) = cad_kernel::as_insert(other) {
                        let (sub_blk_box, sub_ins_depth, sub_inc) = compute_block_bbox_rec(
                            doc,
                            leaf,
                            &sub.block_name,
                            layer_states,
                            xclip_index,
                            depth + 1,
                            child_off,
                            stack,
                            memo,
                            step_budget,
                        )?;
                        max_sub_inserts = max_sub_inserts.max(1 + sub_ins_depth);
                        incomplete |= sub_inc;
                        transform_insert_local_box_rotated_with_layers(
                            doc,
                            sub,
                            sub_blk_box,
                            layer_states,
                            xclip_index,
                            1.0,
                            0.0,
                            false,
                            parent_off,
                            Some(leaf.decode),
                        )
                    } else {
                        None
                    }
                }
                // Block content is placed like an INSERT, so its block joins this walk: the
                // shared stack stops a cycle and the memo serves every other instance.
                other => match crate::entity_geom::leader::placed_block_leader(doc, other) {
                    Some((ml, content)) => {
                        let (sub_blk_box, sub_ins_depth, sub_inc) = compute_block_bbox_rec(
                            doc,
                            leaf,
                            content,
                            layer_states,
                            xclip_index,
                            depth + 1,
                            // A shown leaf hands no OFF layer on: layer "0" of the content
                            // follows the leader.
                            child_off,
                            stack,
                            memo,
                            step_budget,
                        )?;
                        max_sub_inserts = max_sub_inserts.max(1 + sub_ins_depth);
                        incomplete |= sub_inc;
                        crate::entity_geom::leader::multileader_bounds(
                            TextSource { doc, decode: leaf.decode },
                            ml,
                            |_| sub_blk_box,
                            layer_states,
                            &crate::transform::Mat4::IDENTITY,
                            |x, y| (x, y),
                        )
                        .map(Into::into)
                    }
                    None => leaf.member(doc, other)?,
                },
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
    Ok((res, max_sub_inserts, incomplete))
}

const BLOCK_BBOX_STEPS: usize = 65_536;

/// Rendering can defer an unavailable estimate to the visible geometry walk.
/// A CAD split has no such walk: a missing box would discard the entity from
/// every sheet. Recheck only unresolved members of the selected layout and
/// propagate layout errors without failing on empty or unused definitions.
pub fn check_unresolved_cad_bounds(
    doc: &CadDocument,
    unresolved: &[&EntityType],
) -> Result<(), crate::CadError> {
    if unresolved.is_empty() {
        return Ok(());
    }
    let decode = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
    let source = TextSource { doc, decode: &decode };
    let leaf = BlockLeafBounds { decode: &decode, shown: None };
    let layers = HashMap::new();
    let mut memo = HashMap::new();
    let mut stack = Vec::new();
    let mut steps = BLOCK_BBOX_STEPS;
    for &entity in unresolved {
        match entity {
            EntityType::MText(m) => {
                mtext_visual_corners_2d(m, source)?;
            }
            EntityType::Dimension(d) => {
                dimension_bounds_2d(doc, entity, d, |x, y| (x, y))?;
            }
            _ => {
                if let Some(ins) = cad_kernel::as_insert(entity) {
                    // A hidden layer can be switched back on in the exported drawing.
                    let (_, _, incomplete) = compute_block_bbox_rec(
                        doc, &leaf, &ins.block_name, Some(&layers), None, 0, false,
                        &mut stack, &mut memo, &mut steps,
                    )?;
                    if incomplete && steps == 0 {
                        return Err(crate::CadError::resource_limit("CAD split block bounds budget exhausted"));
                    }
                }
            }
        }
    }
    Ok(())
}

pub fn compute_block_bboxes_with_xclip(
    doc: &CadDocument,
    layer_states: &HashMap<String, LayerState>,
    xclip_index: Option<&crate::scene_ir::XClipIndex>,
) -> HashMap<String, (f64, f64, f64, f64)> {
    compute_block_bboxes_with_shown(doc, layer_states, xclip_index, None)
}

/// Block bounds where `shown` measures the leaves whose extent the drawing does not store, such
/// as attached PDF pages, so every insert of the block, at any depth, covers them.
pub fn compute_block_bboxes_with_shown(
    doc: &CadDocument,
    layer_states: &HashMap<String, LayerState>,
    xclip_index: Option<&crate::scene_ir::XClipIndex>,
    shown: Option<ShownBounds<'_>>,
) -> HashMap<String, (f64, f64, f64, f64)> {
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
    compute_block_bboxes_with_decode(doc, layer_states, xclip_index, shown, &decode_ctx)
}

/// Use the same font metrics for block members as for top-level text.
pub fn compute_block_bboxes_with_decode(
    doc: &CadDocument,
    layer_states: &HashMap<String, LayerState>,
    xclip_index: Option<&crate::scene_ir::XClipIndex>,
    shown: Option<ShownBounds<'_>>,
    decode: &crate::decode_ctx::DocDecodeCtx,
) -> HashMap<String, (f64, f64, f64, f64)> {
    let leaf = BlockLeafBounds { decode, shown };
    let mut memo: HashMap<(String, bool), CachedBlockBbox> = HashMap::new();
    let mut stack: Vec<String> = Vec::with_capacity(MAX_BLOCK_DEPTH + 2);
    let mut step_budget = BLOCK_BBOX_STEPS;
    let mut out = HashMap::new();
    for br in doc.block_records.iter() {
        if br.name.starts_with("*Model_Space") || br.name.starts_with("*Paper_Space") {
            continue;
        }
        // This cache also visits unused definitions. Discard the entire failed
        // box, including its ancestors. Only the visible walk may fail the request.
        stack.clear();
        let result = compute_block_bbox_rec(
            doc,
            &leaf,
            &br.name,
            Some(layer_states),
            xclip_index,
            0,
            false,
            &mut stack,
            &mut memo,
            &mut step_budget,
        );
        if let Some(bb) = estimated_bounds(result.map(|(bounds, _, _)| bounds)) {
            out.insert(br.name.clone(), bb);
        }
    }
    out
}

/// Local bounds of `block_name` placed by an `INSERT` that hands an OFF layer to its layer-`"0"`
/// children (`block_child_shown`), so only what it still shows on other layers counts. The
/// shared per-name cache ([`compute_block_bboxes_with_shown`]) measures every block as placed
/// on a shown layer, so the rare OFF placement that misses the exact walk is measured here.
pub fn off_placed_block_bbox(
    doc: &CadDocument,
    decode: &crate::decode_ctx::DocDecodeCtx,
    block_name: &str,
    layer_states: Option<&HashMap<String, LayerState>>,
    xclip_index: Option<&crate::scene_ir::XClipIndex>,
) -> Option<(f64, f64, f64, f64)> {
    let built;
    let layer_states = match layer_states {
        Some(ls) => ls,
        None => {
            built = build_layer_states(doc);
            &built
        }
    };
    let leaf = BlockLeafBounds { decode, shown: None };
    let mut memo: HashMap<(String, bool), CachedBlockBbox> = HashMap::new();
    let mut stack: Vec<String> = Vec::with_capacity(MAX_BLOCK_DEPTH + 2);
    let mut step_budget = BLOCK_BBOX_STEPS;
    estimated_bounds(
        compute_block_bbox_rec(
            doc,
            &leaf,
            block_name,
            Some(layer_states),
            xclip_index,
            0,
            true,
            &mut stack,
            &mut memo,
            &mut step_budget,
        )
        .map(|(bounds, _, _)| bounds),
    )
}

pub fn compute_block_bboxes(
    doc: &CadDocument,
    layer_states: &HashMap<String, LayerState>,
) -> HashMap<String, (f64, f64, f64, f64)> {
    let xclip_index = crate::scene_ir::build_xclip_index(doc);
    compute_block_bboxes_with_xclip(doc, layer_states, Some(&xclip_index))
}

/// Single-source XCLIP WCS AABB adapter backed exclusively by `scene_ir::XClipIndex`.
#[inline]
pub fn insert_xclip_box_wcs(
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

/// Frames a top-level INSERT on an OFF (unfrozen) layer. The kernel `SceneWalker` still expands
/// it (only FROZEN blocks the container) and the renderer draws its members on visible layers,
/// so every frame (inspect and the render `PreparedLayout`) must hold them. Layer-"0" members
/// inherit OFF and stay out, which a cached block box (built for a visible parent) cannot tell
/// apart, so the box is the union of the visible members of every MINSERT cell, cut to the
/// INSERT's XCLIP box. The INSERT itself is not a visible entity.
pub struct OffInsertFrame<'a> {
    doc: &'a CadDocument,
    layer_states: &'a HashMap<String, LayerState>,
    xclip_index: Option<&'a crate::scene_ir::XClipIndex>,
    /// `(cos_a, sin_a, do_rot)` of the layout's UCS rotation.
    rotation: (f64, f64, bool),
    /// The frame's text context; `None` measures text without the render's SHX search path.
    decode: Option<&'a crate::decode_ctx::DocDecodeCtx>,
}

impl<'a> OffInsertFrame<'a> {
    pub fn new(
        doc: &'a CadDocument,
        layer_states: &'a HashMap<String, LayerState>,
        xclip_index: Option<&'a crate::scene_ir::XClipIndex>,
        rotation: (f64, f64, bool),
    ) -> Self {
        Self { doc, layer_states, xclip_index, rotation, decode: None }
    }

    /// Measure member text with the fonts the renderer strokes it with.
    pub fn with_decode(mut self, decode: &'a crate::decode_ctx::DocDecodeCtx) -> Self {
        self.decode = Some(decode);
        self
    }

    /// The frame of `e` when it is an INSERT that is hidden as a leaf (OFF) but does not block
    /// its container (not FROZEN, not invisible), at the active annotation scale; `None` for
    /// anything else or when none of its members shows.
    pub fn of_entity(&self, e: &EntityType, anno_scale: &str) -> Option<(f64, f64, f64, f64)> {
        if entity_is_visible(e, self.layer_states)
            || crate::doc_loader::entity_blocks_container(e, self.layer_states)
        {
            return None;
        }
        let ins = cad_kernel::as_insert(e)?;
        let anno = crate::scene_ir::evaluate_entity_annotative_mat2d(self.doc, e, anno_scale)?;
        self.of_insert(ins, anno)
    }

    /// The frame of the members of `ins` placed through `anno_mat`; `None` when none shows.
    ///
    /// An `INSERT` on a dimensional-constraint system layer frames nothing whether that layer is
    /// ON or OFF: like a visible one ([`block_entity_shown`]), its whole subtree never plots (#1329).
    pub fn of_insert(
        &self,
        ins: &acadrust::entities::Insert,
        anno_mat: cad_kernel::KernelMat2D,
    ) -> Option<(f64, f64, f64, f64)> {
        if cad_kernel::is_dynamic_constraint_layer(&ins.common.layer) {
            return None;
        }
        let (cos_a, sin_a, do_rot) = self.rotation;
        let fallback = std::cell::LazyCell::new(|| crate::decode_ctx::DocDecodeCtx::from_doc(self.doc, None));
        let leaf = BlockLeafBounds { decode: self.decode.unwrap_or_else(|| &**fallback), shown: None };
        let mut members = Vec::new();
        expand_insert_boxes_rec(
            self.doc,
            &leaf,
            ins,
            self.layer_states,
            "",
            anno_mat,
            cos_a,
            sin_a,
            do_rot,
            0,
            &mut Vec::new(),
            &mut members,
        );
        let frame = members
            .into_iter()
            .reduce(|a, b| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)))?;
        let Some((x0, y0, x1, y1)) = insert_xclip_box_wcs(self.doc, self.xclip_index, ins) else {
            return Some(frame);
        };
        let clip = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)].iter().fold(
            (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY),
            |b, &(x, y)| {
                let (wx, wy) = anno_mat.apply(x, y);
                let (x, y) = if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) };
                (b.0.min(x), b.1.min(y), b.2.max(x), b.3.max(y))
            },
        );
        let cut = (frame.0.max(clip.0), frame.1.max(clip.1), frame.2.min(clip.2), frame.3.min(clip.3));
        (cut.0 <= cut.2 && cut.1 <= cut.3).then_some(cut)
    }
}

#[allow(clippy::too_many_arguments)]
pub fn expand_insert_boxes_rec(
    doc: &CadDocument,
    leaf: &BlockLeafBounds<'_>,
    ins: &acadrust::entities::Insert,
    layer_states: &HashMap<String, LayerState>,
    parent_layer: &str,
    parent_mat: cad_kernel::KernelMat2D,
    cos_a: f64,
    sin_a: f64,
    do_rot: bool,
    depth: usize,
    stack: &mut Vec<String>,
    out: &mut Vec<(f64, f64, f64, f64)>,
) {
    let mut walk = InsertBoxWalk {
        layer_states,
        rot: do_rot.then_some((cos_a, sin_a)),
        leaders: LeaderContentBounds::new(doc, *leaf, Some(layer_states), None),
    };
    walk.expand(ins, parent_layer, parent_mat, depth, stack, out);
}

/// One smart-frame expansion of an INSERT: the layer states and rotation every nested level
/// shares, and the block leaders met on the way, whose content reads the same states.
struct InsertBoxWalk<'a> {
    layer_states: &'a HashMap<String, LayerState>,
    rot: Option<(f64, f64)>,
    leaders: LeaderContentBounds<'a>,
}

impl InsertBoxWalk<'_> {
    fn shown(&self, layer: &str) -> bool {
        crate::doc_loader::get_ascii_ci(self.layer_states, layer).is_none_or(|ls| ls.visible)
    }

    /// Whether a block member on `layer` is walked. An OFF (unfrozen) INSERT still shows its
    /// children on other layers; its layer-"0" children inherit `layer` and stay hidden. A member
    /// on a dimensional-constraint system layer never plots and so frames nothing (#1329), as in
    /// [`block_entity_shown`].
    fn member_shown(&self, be: &EntityType, layer: &str) -> bool {
        if cad_kernel::is_dynamic_constraint_layer(layer) {
            return false;
        }
        if !cad_kernel::is_insert(be) {
            return self.shown(layer);
        }
        crate::doc_loader::get_ascii_ci(self.layer_states, layer)
            .is_none_or(|ls| !cad_kernel::expander::layer_blocks_container(ls))
    }

    /// Push the box around `corners` placed by `mat`, then rotated.
    fn push_placed(
        &self,
        corners: [(f64, f64); 4],
        mat: &cad_kernel::KernelMat2D,
        out: &mut Vec<(f64, f64, f64, f64)>,
    ) {
        let mut b = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
        for (cx, cy) in corners {
            let (wx, wy) = mat.apply(cx, cy);
            let (x, y) = match self.rot {
                Some((cos_a, sin_a)) => rot_xy(wx, wy, cos_a, sin_a),
                None => (wx, wy),
            };
            b = (b.0.min(x), b.1.min(y), b.2.max(x), b.3.max(y));
        }
        if is_finite_box(b) {
            out.push(b);
        }
    }

    /// Bounds of a block member that is not an insert, in the coordinates of its block. A
    /// block leader's content reads this walk's (viewport) layer states, as the render walk
    /// draws it, not the document table a bare leaf reads.
    fn member_box(
        &mut self,
        be: &EntityType,
        depth: usize,
        stack: &mut Vec<String>,
    ) -> Option<(f64, f64, f64, f64)> {
        let doc = self.leaders.doc;
        let bounds = match crate::entity_geom::leader::placed_block_leader(doc, be) {
            Some((ml, content)) => {
                self.leaders.measure(ml, content, &crate::transform::Mat4::IDENTITY, depth, stack)
            }
            None => self.leaders.leaf.member(doc, be),
        };
        estimated_bounds(bounds)
    }

    fn expand(
        &mut self,
        ins: &acadrust::entities::Insert,
        parent_layer: &str,
        parent_mat: cad_kernel::KernelMat2D,
        depth: usize,
        stack: &mut Vec<String>,
        out: &mut Vec<(f64, f64, f64, f64)>,
    ) {
        let doc = self.leaders.doc;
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
        let attrib_offsets = cad_kernel::minsert_attrib_offsets_xy(ins, &corner_cells);
        stack.push(ins.block_name.clone());
        for cell in corner_cells {
            let cur = parent_mat.mul(&cell.mat2d());
            for h in &br.entity_handles {
                let Some(be) = doc.get_entity(*h) else {
                    continue;
                };
                if be.common().invisible {
                    continue;
                }
                let be_ly =
                    cad_kernel::effective_child_layer(&be.common().layer, eff_ins_layer, depth + 1);
                if !self.member_shown(be, be_ly) {
                    continue;
                }
                if let Some(sub) = cad_kernel::as_insert(be) {
                    self.expand(sub, eff_ins_layer, cur, depth + 1, stack, out);
                } else if let Some((bx0, by0, bx1, by1)) = self.member_box(be, depth + 1, stack) {
                    self.push_placed([(bx0, by0), (bx1, by0), (bx1, by1), (bx0, by1)], &cur, out);
                }
            }
        }
        // Include visible attached ATTRIB entities (in parent_mat coordinate space, matching scene_ir)
        for att in &ins.attributes {
            if !attrib_display_visible(att, doc.header.attribute_visibility) {
                continue;
            }
            let att_ly =
                cad_kernel::effective_child_layer(&att.common.layer, eff_ins_layer, depth + 1);
            if !self.shown(att_ly) {
                continue;
            }
            let source = TextSource { doc, decode: self.leaders.leaf.decode };
            if let Some(corners) = attribute_corners_2d(att, source) {
                // One box per (corner) cell showing the attribute (#1371).
                for &(dx, dy) in &attrib_offsets {
                    self.push_placed(corners.map(|(cx, cy)| (cx + dx, cy + dy)), &parent_mat, out);
                }
            }
        }
        stack.pop();
    }
}

pub fn expand_insert_boxes_for_smart_bbox(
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
        &BlockLeafBounds { decode: &decode_ctx, shown: None },
        ins,
        layer_states,
        "",
        cad_kernel::KernelMat2D::identity(),
        cos_a,
        sin_a,
        do_rot,
        depth,
        &mut stack,
        out,
    );
}

pub fn entity_bbox_rotated(
    doc: &CadDocument,
    e: &EntityType,
    blk_bboxes: &HashMap<String, (f64, f64, f64, f64)>,
    cos_a: f64,
    sin_a: f64,
    do_rot: bool,
) -> Option<(f64, f64, f64, f64)> {
    entity_bbox_rotated_indexed(doc, e, blk_bboxes, None, cos_a, sin_a, do_rot)
}

/// Required scene visibility context for entity bounding-box queries, ensuring `layer_states`
/// cannot be silently omitted at call sites.
pub struct BboxViewCtx<'a> {
    pub doc: &'a CadDocument,
    pub blk_bboxes: &'a HashMap<String, (f64, f64, f64, f64)>,
    pub layer_states: &'a HashMap<String, LayerState>,
    pub xclip_index: &'a crate::scene_ir::XClipIndex,
}

/// Apply the annotation context in world coordinates, before UCS normalization.
pub fn annotated_entity_bbox(
    view: &BboxViewCtx<'_>,
    e: &EntityType,
    anno: &crate::scene_ir::SceneMat2D,
    rot: (f64, f64, bool),
) -> Result<Option<(f64, f64, f64, f64)>, crate::CadError> {
    annotated_entity_bbox_with_decode(view, e, anno, rot, None)
}

/// Pass a render's text context when available. Callers without one keep the lazy default.
pub fn annotated_entity_bbox_with_decode(
    view: &BboxViewCtx<'_>,
    e: &EntityType,
    anno: &crate::scene_ir::SceneMat2D,
    rot: (f64, f64, bool),
    decode: Option<&crate::decode_ctx::DocDecodeCtx>,
) -> Result<Option<(f64, f64, f64, f64)>, crate::CadError> {
    let (cos_a, sin_a, do_rot) = rot;
    let raw = |rotate| {
        let (c, s) = if rotate { (cos_a, sin_a) } else { (1.0, 0.0) };
        if let EntityType::Dimension(d) = e {
            return dimension_bounds_2d(view.doc, e, d, |x, y| rot_xy(x, y, c, s));
        }
        Ok(entity_bbox_rotated_indexed_with_decode(
            view.doc,
            e,
            view.blk_bboxes,
            Some(view.layer_states),
            Some(view.xclip_index),
            (c, s, rotate),
            decode,
        ))
    };
    if anno.is_identity() && !matches!(e, EntityType::MText(_)) {
        return raw(do_rot);
    }
    let fallback = std::cell::LazyCell::new(|| crate::decode_ctx::DocDecodeCtx::from_doc(view.doc, None));
    let ctx = decode.unwrap_or_else(|| fallback.as_ref());
    if let EntityType::Tolerance(tol) = e {
        let source = TextSource { doc: view.doc, decode: ctx };
        return Ok(tolerance::Layout::new(tol, source).bounds(|x, y| {
            let (wx, wy) = anno.apply(x, y);
            if do_rot { rot_xy(wx, wy, cos_a, sin_a) } else { (wx, wy) }
        }));
    }
    let corners = match e {
        EntityType::Text(t) => {
            text_visual_corners_2d_with_font(t, ctx, doc_style_primary_font(view.doc, &t.style))
        }
        EntityType::MText(m) => {
            let source = TextSource { doc: view.doc, decode: ctx };
            let font = if anno.is_identity() { "" } else { doc_style_primary_font(view.doc, &m.style) };
            mtext_visual_corners_2d_with_font(m, source, font)?
        }
        _ => match attdef_entity_corners(e, TextSource { doc: view.doc, decode: ctx }, false) {
            Some(corners) => corners?,
            None => raw(false)?.map(|(l, b, r, t)| [(l, b), (r, b), (r, t), (l, t)]),
        },
    };
    Ok(visual_corners_aabb_xf(corners, Some(*anno), do_rot, cos_a, sin_a)
        .map(|[l, b, r, t]| (l, b, r, t)))
}

pub fn entity_bbox_rotated_indexed(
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
pub fn entity_bbox_rotated_indexed_with_layers(
    doc: &CadDocument,
    e: &EntityType,
    blk_bboxes: &HashMap<String, (f64, f64, f64, f64)>,
    layer_states: Option<&HashMap<String, LayerState>>,
    xclip_index: Option<&crate::scene_ir::XClipIndex>,
    cos_a: f64,
    sin_a: f64,
    do_rot: bool,
) -> Option<(f64, f64, f64, f64)> {
    entity_bbox_rotated_indexed_with_decode(
        doc,
        e,
        blk_bboxes,
        layer_states,
        xclip_index,
        (cos_a, sin_a, do_rot),
        None,
    )
}

/// [`entity_bbox_rotated_indexed_with_layers`] measuring text (top-level TEXT, ATTRIBs, text
/// inside blocks on the exact INSERT walk) with `decode`, the render's SHX search path. `None`
/// keeps the drawing-only default.
pub fn entity_bbox_rotated_indexed_with_decode(
    doc: &CadDocument,
    e: &EntityType,
    blk_bboxes: &HashMap<String, (f64, f64, f64, f64)>,
    layer_states: Option<&HashMap<String, LayerState>>,
    xclip_index: Option<&crate::scene_ir::XClipIndex>,
    (cos_a, sin_a, do_rot): (f64, f64, bool),
    decode: Option<&crate::decode_ctx::DocDecodeCtx>,
) -> Option<(f64, f64, f64, f64)> {
    let apply_r = |x: f64, y: f64| -> (f64, f64) {
        if do_rot {
            rot_xy(x, y, cos_a, sin_a)
        } else {
            (x, y)
        }
    };
    let fallback = std::cell::LazyCell::new(|| crate::decode_ctx::DocDecodeCtx::from_doc(doc, None));
    let decode_ctx = || decode.unwrap_or_else(|| &**fallback);
    let rot_mat = if do_rot {
        crate::transform::Mat4::from_affine2d([cos_a, -sin_a, sin_a, cos_a, 0.0, 0.0])
    } else {
        crate::transform::Mat4::IDENTITY
    };
    match e {
        EntityType::MultiLeader(ml) => {
            let source = TextSource { doc, decode: decode_ctx() };
            let block_box = |name: &str| blk_bboxes.get(name).copied();
            crate::entity_geom::leader::multileader_bounds(source, ml, block_box, layer_states, &rot_mat, apply_r)
                .map(Into::into)
        }
        EntityType::Dimension(d) => estimated_bounds(dimension_bounds_2d(doc, e, d, apply_r)),
        other if cad_kernel::is_insert(other) => {
            let ins = cad_kernel::as_insert(other)?;
            // Exact 3D Mat4 leaf-level traversal for small/moderate blocks (<= 2048 leaf entities)
            // eliminates cascaded rotated-AABB 41.4% bloat on sheared/rotated circles & geometry (`V6-08`),
            // falling back to cached block AABBs only for giant blocks.
            let mut visited_leaf_budget = 2048usize;
            let mut exact_stack: Vec<String> = Vec::with_capacity(MAX_BLOCK_DEPTH + 2);
            match exact_insert_bbox_mat4_with_clips(
                doc,
                ins,
                &rot_mat,
                layer_states,
                xclip_index,
                &[],
                &mut exact_stack,
                &mut visited_leaf_budget,
                0,
                false,
                decode,
            ) {
                ExactInsertBbox::Computed(opt) => return opt,
                ExactInsertBbox::Fallback => {}
            }
            // `blk_bboxes` measures every block as placed on a shown layer. An INSERT on an OFF
            // (unfrozen) layer hands OFF to its layer-"0" children, so measure what it shows.
            let Some(ins_off) = block_child_shown(doc, &ins.common, true, layer_states, false) else {
                return None;
            };
            let blk_box_opt = if ins_off {
                off_placed_block_bbox(doc, decode_ctx(), &ins.block_name, layer_states, xclip_index)
            } else {
                blk_bboxes
                    .get(&ins.block_name)
                    .or_else(|| {
                        blk_bboxes
                            .iter()
                            .find_map(|(k, v)| k.eq_ignore_ascii_case(&ins.block_name).then_some(v))
                    })
                    .copied()
            };
            transform_insert_local_box_rotated_with_layers(
                doc,
                ins,
                blk_box_opt,
                layer_states,
                xclip_index,
                cos_a,
                sin_a,
                do_rot,
                false,
                decode,
            )
        }
        _ => {
            let source = TextSource { doc, decode: decode_ctx() };
            estimated_bounds(leaf_entity_bbox_mat4_scaled(e, &rot_mat, !do_rot, source, doc.header.dim_scale))
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SmartBBoxResult {
    pub sheet: (f64, f64, f64, f64),
    pub extents: (f64, f64, f64, f64),
    pub outliers_excluded: usize,
    pub excluded_outlier_clusters: usize,
}

#[derive(Clone, Copy)]
struct CompBox {
    seed_count: usize,
    raw_count: usize,
    bb: (f64, f64, f64, f64),
    all_text: bool,
}

#[inline]
fn rect_gap_dist(b: (f64, f64, f64, f64), m: (f64, f64, f64, f64)) -> f64 {
    let dx = (m.0 - b.2).max(0.0).max(b.0 - m.2);
    let dy = (m.1 - b.3).max(0.0).max(b.1 - m.3);
    dx.hypot(dy)
}

#[inline]
fn safe_box_area(bb: (f64, f64, f64, f64)) -> f64 {
    let w = (bb.2 - bb.0).max(0.0);
    let h = (bb.3 - bb.1).max(0.0);
    let diag = w.hypot(h).max(1e-6);
    w.max(diag * 1e-3).max(1e-6) * h.max(diag * 1e-3).max(1e-6)
}

/// Anti-masking cluster-level outlier predicate: identifies small (`< 5%`), remote (`> 3x`
/// main-cluster diagonal) disconnected components that inflate bbox area by `> 10x` relative
/// to the majority cluster (while protecting enclosing outer borders/frames and ultra-dense
/// multi-sheet layouts). Comparing each cluster directly against `main_bb` prevents multiple
/// remote outlier clusters from masking one another.
fn mark_outlier_clusters(
    comps: &std::collections::BTreeMap<usize, CompBox>,
    main_root: usize,
    total_seeds: usize,
) -> std::collections::HashSet<usize> {
    let mut ejected = std::collections::HashSet::new();
    let Some(main_c) = comps.get(&main_root) else {
        return ejected;
    };
    let main_bb = main_c.bb;
    let main_diag = (main_bb.2 - main_bb.0).hypot(main_bb.3 - main_bb.1).max(1e-6);
    let main_area = safe_box_area(main_bb);
    let tol = (main_diag * 1e-6).max(1e-6);

    for (&root, c) in comps {
        if root == main_root {
            continue;
        }
        // Protect non-trivial sub-sheets (> 1/8 of main cluster's spatial cells) and enclosing outer frames.
        if c.raw_count > 2 && c.seed_count * 8 > main_c.seed_count {
            continue;
        }
        let encloses_main = c.bb.0 <= main_bb.0 + tol
            && c.bb.1 <= main_bb.1 + tol
            && c.bb.2 >= main_bb.2 - tol
            && c.bb.3 >= main_bb.3 - tol;
        if encloses_main && !c.all_text {
            continue;
        }
        let dist = rect_gap_dist(c.bb, main_bb);
        let is_extreme_island = c.raw_count <= 2 && dist > 20.0 * main_diag;
        // Protect >= 5% spatial sub-sheets, except 1-2 entity islands far past 20x the main diagonal.
        if !is_extreme_island && c.seed_count * 20 >= total_seeds {
            continue;
        }
        let union_bb = (
            main_bb.0.min(c.bb.0),
            main_bb.1.min(c.bb.1),
            main_bb.2.max(c.bb.2),
            main_bb.3.max(c.bb.3),
        );
        let area_ratio = safe_box_area(union_bb) / main_area;
        let is_remote_inflator = dist > 3.0 * main_diag && area_ratio > 10.0;
        if is_remote_inflator || is_extreme_island {
            ejected.insert(root);
        }
    }
    ejected
}

#[inline]
pub fn is_text_like_entity(e: &EntityType) -> bool {
    matches!(
        e,
        EntityType::Text(_)
            | EntityType::MText(_)
            | EntityType::AttributeDefinition(_)
            | EntityType::AttributeEntity(_)
    )
}

pub fn compute_smart_bbox_rs(boxes: &[(f64, f64, f64, f64)]) -> Option<BBoxDict> {
    compute_smart_bbox_unrounded_rs(boxes)
        .map(|(xmin, ymin, xmax, ymax)| BBoxDict::from_bounds(xmin, ymin, xmax, ymax))
}

pub fn compute_smart_bbox_unrounded_rs(
    boxes: &[(f64, f64, f64, f64)],
) -> Option<(f64, f64, f64, f64)> {
    compute_smart_bbox_with_stats(boxes).map(|r| r.sheet)
}

pub fn compute_smart_bbox_unrounded_with_kinds(
    boxes: &[(f64, f64, f64, f64)],
    text_like: Option<&[bool]>,
) -> Option<(f64, f64, f64, f64)> {
    compute_smart_bbox_with_stats_and_kinds(boxes, text_like).map(|r| r.sheet)
}

pub fn compute_smart_bbox_with_stats(
    boxes: &[(f64, f64, f64, f64)],
) -> Option<SmartBBoxResult> {
    compute_smart_bbox_with_stats_and_kinds(boxes, None)
}

fn estimate_dedup_core_spans(boxes: &[(f64, f64, f64, f64)]) -> (f64, f64, Vec<bool>, usize) {
    let mut raw_diags: Vec<f64> = boxes
        .iter()
        .map(|&(x0, y0, x1, y1)| (x1 - x0).hypot(y1 - y0))
        .filter(|d| d.is_finite() && *d > 1e-9)
        .collect();
    let ref_span = if raw_diags.is_empty() {
        1e-6
    } else {
        raw_diags.sort_by(|a, b| a.total_cmp(b));
        // Trim at most the top 2 extreme diagonals (e.g. a corrupted 1e9 text or unclipped ray),
        // then take the arc-length-weighted median so even 99% micro-crumbs cannot drown out real strokes.
        let slice = if raw_diags.len() > 4 {
            &raw_diags[..raw_diags.len() - 2]
        } else {
            &raw_diags[..]
        };
        let total_len: f64 = slice.iter().copied().sum();
        if total_len > 1e-9 {
            let half = total_len * 0.5;
            let mut acc = 0.0;
            let mut w_med = slice[slice.len() / 2];
            for &d in slice {
                acc += d;
                if acc >= half {
                    w_med = d;
                    break;
                }
            }
            w_med
        } else {
            slice[slice.len() / 2]
        }
    };
    let micro_cell = (ref_span * 0.1).max(1e-6);
    let q_micro = |v: f64| -> i64 { (v / micro_cell).floor().clamp(-1e12, 1e12) as i64 };
    let mut micro_boxes: HashMap<(i64, i64, i64, i64), (f64, f64, f64, f64)> = HashMap::new();
    let mut is_unique_micro = Vec::with_capacity(boxes.len());
    for &(x0, y0, x1, y1) in boxes {
        let k = (q_micro(x0), q_micro(y0), q_micro(x1), q_micro(y1));
        match micro_boxes.entry(k) {
            std::collections::hash_map::Entry::Occupied(mut o) => {
                let bb = o.get_mut();
                bb.0 = bb.0.min(x0);
                bb.1 = bb.1.min(y0);
                bb.2 = bb.2.max(x1);
                bb.3 = bb.3.max(y1);
                is_unique_micro.push(false);
            }
            std::collections::hash_map::Entry::Vacant(v) => {
                v.insert((x0, y0, x1, y1));
                is_unique_micro.push(true);
            }
        }
    }
    let u_len = micro_boxes.len();
    let mut diags: Vec<f64> = Vec::with_capacity(u_len);
    let mut pts_x: Vec<f64> = Vec::with_capacity(u_len * 2);
    let mut pts_y: Vec<f64> = Vec::with_capacity(u_len * 2);
    for &(x0, y0, x1, y1) in micro_boxes.values() {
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
    (median_entity_span, core_diag, is_unique_micro, u_len)
}

pub fn compute_smart_bbox_with_stats_and_kinds(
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
            excluded_outlier_clusters: 0,
        });
    }

    let mut excluded_mask = vec![false; n];
    let mut excluded_outlier_clusters = 0usize;
    let mut fallback_main_bb = extents;

    if n >= 8 {
        // Rotation-invariant isolated far-outlier filter:
        // 1) Measure median entity diagonal span & dense P10..P90 core diagonal.
        // 2) Cluster entities into 2D connected components via R*-Tree.
        // 3) Reject ONLY tiny isolated dots/slivers (`diag < median_entity_span * 0.05`) that lie
        //    `> 8 * main_cluster_diag` outside the main cluster. Any continuous geometry or rotated
        //    frame border (even rotated 35 deg or spanning 85% blank space) is 100% preserved.
        let (median_entity_span, core_diag, is_unique_micro, total_micro) =
            estimate_dedup_core_spans(boxes);

        let cluster_tol = (core_diag * 0.25).max(median_entity_span * 10.0).max(1e-6);
        let cell_sz = (cluster_tol * 0.25).max(1e-6);
        struct SeedAcc {
            count: usize,
            micro_count: usize,
            bb: (f64, f64, f64, f64),
        }
        let mut seed_map: HashMap<(u8, i64, i64, i64, i64), usize> = HashMap::new();
        let mut seeds: Vec<SeedAcc> = Vec::new();
        let mut box_to_seed: Vec<usize> = Vec::with_capacity(n);
        let q_cell = |v: f64| -> i64 { (v / cell_sz).floor().clamp(-1e12, 1e12) as i64 };
        for (bi, &(x0, y0, x1, y1)) in boxes.iter().enumerate() {
            let m_vote = usize::from(is_unique_micro[bi]);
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
                    s.micro_count += m_vote;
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
                        micro_count: m_vote,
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
        let mut comps = std::collections::BTreeMap::<usize, CompBox>::new();
        for (i, s) in seeds.iter().enumerate() {
            let root = labels[i];
            let ent = comps.entry(root).or_insert(CompBox {
                seed_count: 0,
                raw_count: 0,
                bb: s.bb,
                all_text: text_like.is_some(),
            });
            ent.seed_count += s.micro_count;
            ent.raw_count += s.count;
            ent.bb.0 = ent.bb.0.min(s.bb.0);
            ent.bb.1 = ent.bb.1.min(s.bb.1);
            ent.bb.2 = ent.bb.2.max(s.bb.2);
            ent.bb.3 = ent.bb.3.max(s.bb.3);
        }
        if let Some(flags) = text_like {
            for (i, &is_t) in flags.iter().enumerate().take(n) {
                if !is_t {
                    if let Some(c) = comps.get_mut(&labels[box_to_seed[i]]) {
                        c.all_text = false;
                    }
                }
            }
        }

        let Some((&main_root, main_comp)) = comps.iter().max_by(|(_, a), (_, b)| {
            a.seed_count.cmp(&b.seed_count).then_with(|| {
                let aa = (a.bb.2 - a.bb.0) * (a.bb.3 - a.bb.1);
                let ba = (b.bb.2 - b.bb.0) * (b.bb.3 - b.bb.1);
                aa.total_cmp(&ba)
            })
        }) else {
            return Some(SmartBBoxResult {
                sheet: extents,
                extents,
                outliers_excluded: 0,
                excluded_outlier_clusters: 0,
            });
        };
        let main_bb = main_comp.bb;
        fallback_main_bb = main_bb;
        let main_cluster_diag = (main_bb.2 - main_bb.0)
            .hypot(main_bb.3 - main_bb.1)
            .max(core_diag)
            .max(1e-6);

        let ejected_clusters = mark_outlier_clusters(&comps, main_root, total_micro);
        excluded_outlier_clusters = ejected_clusters.len();

        let tiny_diag_thresh = median_entity_span * 0.05;
        let far_dist_thresh = 8.0 * main_cluster_diag;

        for (i, &(x0, y0, x1, y1)) in boxes.iter().enumerate() {
            let root = labels[box_to_seed[i]];
            let d = (x1 - x0).hypot(y1 - y0);
            let is_tiny_far =
                d < tiny_diag_thresh && rect_gap_dist((x0, y0, x1, y1), main_bb) > far_dist_thresh;
            if is_tiny_far || ejected_clusters.contains(&root) {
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
        excluded_outlier_clusters,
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
pub enum ExactInsertBbox {
    /// Traversal completed within budget: `Some(bb)` when at least one entity/ATTRIB survived
    /// visibility & active `XCLIP`s, `None` when genuinely empty / all frozen / all clipped out.
    Computed(Option<(f64, f64, f64, f64)>),
    /// Exceeded leaf/grid/depth budget, hit a cycle/XREF, or encountered complex leaf types
    /// (`TEXT`, `TABLE`, etc.) requiring cached `blk_bboxes` fallback.
    Fallback,
}

/// Boxes of the visible attached `ATTRIB`s of `ins` placed by `parent_mat`, one per displayed
/// grid cell at its MINSERT offset (#1371), so clipping each box matches what each cell shows.
/// Each copy keeps the shared attached/constant attribute rules: the style font of
/// [`checked_attribute_corners_2d`] and the finite-pair rule of [`placed_attribute_bbox`];
/// `ins_off` (`ins` hands an OFF layer to its layer-`"0"` children) hides layer-`"0"` copies
/// ([`block_child_shown`]). `None` when a shown label cannot be laid out (a multiline one past
/// the MTEXT run limit), so the caller falls back instead of shrinking the box.
fn attached_attrib_cell_boxes<'a>(
    ins: &acadrust::entities::Insert,
    parent_mat: &crate::transform::Mat4,
    layer_states: Option<&HashMap<String, LayerState>>,
    ins_off: bool,
    source: impl Fn() -> TextSource<'a>,
) -> Option<Vec<(f64, f64, f64, f64)>> {
    let mut out = Vec::new();
    if ins.attributes.is_empty() {
        return Some(out);
    }
    let (cells, _) = cad_kernel::expand_insert_cells_se3(
        ins,
        acadrust::types::Vector3::ZERO,
        None,
        cad_kernel::MAX_MINSERT_DIM,
    );
    let offsets = cad_kernel::minsert_attrib_offsets_xy(ins, &cells);
    for att in &ins.attributes {
        let src = source();
        if !attrib_display_visible(att, src.doc.header.attribute_visibility)
            || block_child_shown(src.doc, &att.common, false, layer_states, ins_off).is_none()
        {
            continue;
        }
        // A label that cannot be measured (a multiline one past the MTEXT run limit) is
        // `None` for the caller to fall back on; an empty label is skipped.
        let Some(pts) = optional_estimate(checked_attribute_corners_2d(att, src))? else {
            continue;
        };
        for &(dx, dy) in &offsets {
            let shifted = pts.map(|(x, y)| (x + dx, y + dy));
            if let Some(b) = placed_attribute_bbox(shifted, parent_mat) {
                out.push(b);
            }
        }
    }
    Some(out)
}

/// Exact leaf-level 3D `Mat4` bounding-box evaluator for `INSERT` hierarchies within a leaf budget.
/// `parent_off`: the owner of `ins` hands an OFF layer to its layer-`"0"` children
/// (`block_child_shown`); `false` for a top-level `INSERT`, whose own layer still counts.
#[allow(clippy::too_many_arguments)]
pub fn exact_insert_bbox_mat4_with_clips(
    doc: &CadDocument,
    ins: &acadrust::entities::Insert,
    parent_mat: &crate::transform::Mat4,
    layer_states: Option<&HashMap<String, LayerState>>,
    xclip_index: Option<&crate::scene_ir::XClipIndex>,
    clips: &[crate::scene_ir::ActiveClip],
    stack: &mut Vec<String>,
    leaf_budget: &mut usize,
    depth: usize,
    parent_off: bool,
    decode: Option<&crate::decode_ctx::DocDecodeCtx>,
) -> ExactInsertBbox {
    if *leaf_budget == 0 {
        return ExactInsertBbox::Fallback;
    }
    if check_block_expand(depth, &ins.block_name, stack) != BlockExpandGuard::Allow {
        return ExactInsertBbox::Computed(None);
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
    let Some(ins_off) = block_child_shown(doc, &ins.common, true, layer_states, parent_off) else {
        return ExactInsertBbox::Computed(None);
    };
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
    // Nested INSERTs get `decode` as given, so each level builds the fallback only for text.
    let fallback = std::cell::LazyCell::new(|| crate::decode_ctx::DocDecodeCtx::from_doc(doc, None));
    let text_source = || TextSource { doc, decode: decode.unwrap_or_else(|| &**fallback) };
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
            if block_entity_shown(doc, e, layer_states, ins_off).is_none() {
                continue;
            }
            match e {
                EntityType::AttributeDefinition(def) => {
                    if !def.flags.constant || def.flags.invisible {
                        continue;
                    }
                    *leaf_budget = leaf_budget.saturating_sub(1);
                    // An unmeasurable label falls back, like an attached ATTRIB below.
                    let Some(corners) = optional_estimate(attdef_corners(def, text_source(), true)) else {
                        stack.pop();
                        return ExactInsertBbox::Fallback;
                    };
                    if let Some(b) = corners.and_then(|pts| placed_attribute_bbox(pts, &cell_m)) {
                        push_clipped_box!(b, &cell_clips);
                    }
                }
                other if cad_kernel::is_insert(other) => {
                    let Some(sub) = cad_kernel::as_insert(other) else {
                        continue;
                    };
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
                        ins_off,
                        decode,
                    ) {
                        ExactInsertBbox::Computed(Some(sub_bb)) => push_raw_box!(sub_bb),
                        ExactInsertBbox::Computed(None) => {}
                        ExactInsertBbox::Fallback => {
                            stack.pop();
                            return ExactInsertBbox::Fallback;
                        }
                    }
                }
                EntityType::Line(l) => {
                    *leaf_budget = leaf_budget.saturating_sub(1);
                    if cad_kernel::entity_geom::polyline::is_degenerate_origin_line(l, &cell_m) {
                        continue;
                    }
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
                EntityType::Point(p) => {
                    *leaf_budget = leaf_budget.saturating_sub(1);
                    let (wx, wy) = cell_m.apply_xyz_xy(p.location.x, p.location.y, p.location.z);
                    push_clipped_xy!(wx, wy, &cell_clips);
                }
                _ => {
                    if let Some(bb_opt) = exact_insert_leaf_bbox_mat4(e, &cell_m, text_source) {
                        *leaf_budget = leaf_budget.saturating_sub(1);
                        if let Some(b) = bb_opt {
                            push_clipped_box!(b, &cell_clips);
                        }
                    } else {
                        // Fall back cleanly on complex entities (TEXT, TABLE, DIMENSION, 3DSOLID, etc.)
                        // so block_bboxes path handles full visual corners & layer visibility.
                        stack.pop();
                        return ExactInsertBbox::Fallback;
                    }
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
    // Include attached attributes in every cell (in parent space OCS; NOT clipped by local_clip,
    // only ancestor `clips`), inheriting an off insert layer via `ins_off` (#1371, #1452).
    // An unmeasurable one falls back rather than shrinking the box.
    let Some(attrib_boxes) = attached_attrib_cell_boxes(ins, parent_mat, layer_states, ins_off, text_source)
    else {
        return ExactInsertBbox::Fallback;
    };
    for b in attrib_boxes {
        push_clipped_box!(b, clips);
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

/// Significant digits that `inspect`/`render`/`pdf` keep for each bbox axis extent.
const BBOX_SIGNIFICANT_DIGITS: i32 = 4;
/// Coarsest and finest decimal places a serialized bbox coordinate may carry.
const BBOX_MIN_DECIMALS: i32 = 2;
const BBOX_MAX_DECIMALS: i32 = 6;

/// Decimal places for one bbox axis, chosen from **that axis' own extent** (#889).
///
/// Sharing one precision across both axes (derived from the larger span) rounds a thin
/// axis to zero: a 200 x 0.002 ellipse used to serialize as height 0. A degenerate or
/// non-finite extent keeps the finest precision.
fn bbox_axis_decimals(span: f64) -> i32 {
    let span = span.abs();
    if !(span.is_finite() && span > 0.0) {
        return BBOX_MAX_DECIMALS;
    }
    let dec = BBOX_SIGNIFICANT_DIGITS - 1 - span.log10().floor() as i32;
    dec.clamp(BBOX_MIN_DECIMALS, BBOX_MAX_DECIMALS)
}

#[derive(Clone, Copy)]
enum BBoxEdge {
    Lower,
    Upper,
}

/// Round one bbox bound to `dec` decimals **outward** so the serialized box always contains
/// the exact Scene IR box: lower bounds round toward -inf, upper bounds toward +inf.
///
/// The decision is made on the decoded `f64` rather than on `v * 10^dec`, so a value whose
/// nearest decimal already lies on the outer side (including `v` itself, e.g. `297.1`, whose
/// scaled form is `29710.000000000004`) keeps that decimal. When the inward decimal and
/// the input are adjacent floats, preserve the input itself: neither trim a boundary
/// segment nor inflate a rotated block by a whole decimal step.
fn round_bbox_bound(v: f64, dec: i32, edge: BBoxEdge) -> f64 {
    let factor = 10_f64.powi(dec);
    let scaled = v * factor;
    if !scaled.is_finite() {
        return v;
    }
    let outward = |c: f64| match edge {
        BBoxEdge::Lower => c <= v,
        BBoxEdge::Upper => c >= v,
    };
    let nearest = scaled.round() / factor;
    if outward(nearest) {
        // `+ 0.0` folds -0.0 into 0.0 so JSON never carries a signed zero.
        return nearest + 0.0;
    }
    if nearest.next_up() == v || nearest.next_down() == v {
        return v + 0.0;
    }
    let candidate = match edge {
        BBoxEdge::Lower => scaled.floor() / factor,
        BBoxEdge::Upper => scaled.ceil() / factor,
    };
    // At large magnitudes the decimal grid can be finer than a single float.
    if outward(candidate) {
        candidate + 0.0
    } else {
        v + 0.0
    }
}

/// Keep budgeted inspect output compact only when the decimal extent recovers the upper bound.
fn bbox_extent(lo: f64, hi: f64, dec: i32) -> f64 {
    let delta = hi - lo;
    let factor = 10_f64.powi(dec);
    let compact = (delta * factor).round() / factor;
    if compact.is_finite() && lo + compact == hi {
        compact
    } else {
        delta
    }
}

impl BBoxDict {
    /// Serialize an exact Scene IR box for machine consumers (`inspect`, `render`, `pdf`,
    /// `batch_frames`).
    ///
    /// Contract (#889): each axis keeps [`BBOX_SIGNIFICANT_DIGITS`] of its own extent, the
    /// rounded box contains the exact box (outward rounding), and `width`/`height` are derived
    /// from those endpoints. Compact extents must recover the same upper bound.
    /// Feeding the published box back into `measure --bbox` therefore never clips visible
    /// geometry.
    pub fn from_bounds(xmin: f64, ymin: f64, xmax: f64, ymax: f64) -> Self {
        let (xmin, xmax) = (xmin.min(xmax), xmin.max(xmax));
        let (ymin, ymax) = (ymin.min(ymax), ymin.max(ymax));
        let dx = bbox_axis_decimals(xmax - xmin);
        let dy = bbox_axis_decimals(ymax - ymin);
        let (x0, x1) = (
            round_bbox_bound(xmin, dx, BBoxEdge::Lower),
            round_bbox_bound(xmax, dx, BBoxEdge::Upper),
        );
        let (y0, y1) = (
            round_bbox_bound(ymin, dy, BBoxEdge::Lower),
            round_bbox_bound(ymax, dy, BBoxEdge::Upper),
        );
        Self {
            xmin: x0,
            ymin: y0,
            xmax: x1,
            ymax: y1,
            width: bbox_extent(x0, x1, dx),
            height: bbox_extent(y0, y1, dy),
        }
    }
}

pub fn round_bbox4_like_inspect(b: [f64; 4]) -> [f64; 4] {
    let bb = BBoxDict::from_bounds(b[0], b[1], b[2], b[3]);
    [bb.xmin, bb.ymin, bb.xmax, bb.ymax]
}

#[derive(Serialize, Clone)]
pub struct LayoutSummary {
    pub name: String,
    pub raw_name: String,
    pub entities: usize,
    pub annotations: usize,
    /// Visible top-level TEXT/MTEXT entities owned directly by this layout (excludes INSERT/TABLE/DIMENSION/MULTILEADER).
    #[serde(skip)]
    pub direct_texts: usize,
    /// Visible ACAD_TABLE entities owned directly by this layout, before INSERT expansion.
    pub direct_native_tables: usize,
    #[serde(skip)]
    pub block_handle: Handle,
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

pub fn visual_corners_aabb_xf(
    corners: Option<[(f64, f64); 4]>,
    mat: Option<cad_kernel::KernelMat2D>,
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
            m.apply(px, py)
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

#[cfg(test)]
mod leaf_bbox_tests {
    use super::*;
    use acadrust::entities::{Face3D, InvisibleEdgeFlags, Line};
    use acadrust::tables::BlockRecord;
    use acadrust::types::Vector3;

    #[test]
    fn standalone_attdef_extents_follow_the_visible_value() {
        use acadrust::entities::AttributeDefinition;
        let doc = CadDocument::new();
        let boxes = HashMap::new();
        for (default, shown) in [("", "LONGTAGXYZ"), ("  ", "LONGTAGXYZ"), ("AB", "AB")] {
            let mut def = AttributeDefinition::simple("LONGTAGXYZ");
            def.default_value = default.into();
            def.insertion_point = Vector3::new(120., 70., 0.);
            def.height = 2.5;
            let right = 120. + estimate_cad_text_width(shown, 2.5, 1.);
            let e = EntityType::AttributeDefinition(Box::new(def));
            let bounds = Some((120., 70., right, 72.5));
            assert_eq!(entity_raw_bbox_2d(&e), bounds);
            assert_eq!(entity_bbox_rotated(&doc, &e, &boxes, 1., 0., false), bounds);
            assert_eq!(
                entity_bbox_rotated(&doc, &e, &boxes, 0., 1., true),
                Some((-72.5, 120., -70., right))
            );
        }
        let hidden = EntityType::AttributeDefinition(Box::new(AttributeDefinition::invisible("KEY", "AB")));
        assert_eq!(entity_raw_bbox_2d(&hidden), None);
    }

    #[test]
    fn constant_attribute_extents_follow_the_containing_insert() {
        use acadrust::entities::{AttributeDefinition, Insert};
        for (constant, invisible, value, visible) in [
            (true, false, "CONSTVAL", true),
            (false, false, "CONSTVAL", false),
            (false, false, "", false),
            (true, false, "", false),
            (true, true, "CONSTVAL", false),
        ] {
            let mut doc = CadDocument::new();
            let mut def = AttributeDefinition::constant("KEY", value);
            def.insertion_point = Vector3::new(0.0, 10.0, 0.0);
            def.height = 2.5;
            def.flags.constant = constant;
            def.flags.invisible = invisible;
            let mut br = BlockRecord::new("LABEL");
            br.entity_handles.push(doc.add_entity(EntityType::AttributeDefinition(Box::new(def))).unwrap());
            doc.block_records.add(br).unwrap();
            let layers = build_layer_states(&doc);
            let boxes = compute_block_bboxes(&doc, &layers);
            let local = visible.then_some((0.0, 10.0, 12.2, 12.5));
            assert_eq!(boxes.get("LABEL").copied(), local);

            let ins = Insert::new("LABEL", Vector3::new(20.0, 30.0, 0.0));
            let placed = visible.then_some((20.0, 40.0, 32.2, 42.5));
            let mut smart = Vec::new();
            expand_insert_boxes_for_smart_bbox(&doc, &ins, &layers, 1.0, 0.0, false, 0, &mut smart);
            assert_eq!(smart, placed.into_iter().collect::<Vec<_>>());
            let mut budget = 8;
            let exact = exact_insert_bbox_mat4_with_clips(
                &doc, &ins, &crate::transform::Mat4::IDENTITY, Some(&layers), None,
                &[], &mut Vec::new(), &mut budget, 0, false, None,
            );
            assert_eq!(exact, ExactInsertBbox::Computed(placed));
            if visible {
                assert_eq!(budget, 7);
            }
        }
    }

    #[test]
    fn exact_insert_attached_attributes_follow_attmode() {
        use acadrust::entities::{AttributeEntity, Insert};
        // The exact INSERT path measures attached ATTRIBs with the shared corner helper, which no
        // longer reads flags; $ATTMODE must still decide which ones reach the bounds.
        for (mode, hidden, shown) in [
            (1, false, true),
            (1, true, false),
            (0, false, false),
            (2, true, true),
        ] {
            let mut doc = CadDocument::new();
            doc.header.attribute_visibility = mode;
            let line = Line::from_coords(10.0, 10.0, 0.0, 20.0, 20.0, 0.0);
            let line = doc.add_entity(EntityType::Line(line)).unwrap();
            let mut br = BlockRecord::new("STAMP");
            br.entity_handles.push(line);
            doc.block_records.add(br).unwrap();
            let mut ins = Insert::new("STAMP", Vector3::ZERO);
            let mut att = AttributeEntity::new("REF".into(), "C34".into());
            att.insertion_point = Vector3::new(50.0, 50.0, 0.0);
            att.height = 2.5;
            att.flags.invisible = hidden;
            ins.attributes.push(att);
            let layers = build_layer_states(&doc);
            let mut budget = 8;
            let exact = exact_insert_bbox_mat4_with_clips(
                &doc, &ins, &crate::transform::Mat4::IDENTITY, Some(&layers), None,
                &[], &mut Vec::new(), &mut budget, 0, false, None,
            );
            let ExactInsertBbox::Computed(Some((x0, y0, x1, y1))) = exact else {
                panic!("mode={mode} hidden={hidden}: {exact:?}");
            };
            assert_eq!((x0, y0), (10.0, 10.0), "mode={mode} hidden={hidden}");
            if shown {
                assert!(x1 > 50.0 && y1 >= 52.5 - 1e-9, "mode={mode} hidden={hidden}: {x1} {y1}");
            } else {
                assert_eq!((x1, y1), (20.0, 20.0), "mode={mode} hidden={hidden}");
            }
        }
    }

    #[test]
    fn exact_insert_attached_attributes_follow_block_child_layers_1452() {
        use acadrust::entities::{AttributeEntity, Insert};
        use acadrust::tables::Layer;
        // Placed by an owner that hands an off layer down (`parent_off`), a layer-"0" insert and its
        // layer-"0" ATTRIB inherit that layer and drop out, while one on its own visible layer still
        // reaches the bounds.
        for (att_layer, parent_off, shown) in [
            ("0", false, true),
            ("0", true, false),
            ("", true, false),
            ("ON", true, true),
            ("OFF", false, false),
        ] {
            let mut doc = CadDocument::new();
            for name in ["ON", "OFF"] {
                let mut layer = Layer::new(name);
                layer.flags.off = name == "OFF";
                doc.layers.add(layer).unwrap();
            }
            let mut line = Line::from_coords(10.0, 10.0, 0.0, 20.0, 20.0, 0.0);
            line.common.layer = "ON".to_owned();
            let line = doc.add_entity(EntityType::Line(line)).unwrap();
            let mut br = BlockRecord::new("STAMP");
            br.entity_handles.push(line);
            doc.block_records.add(br).unwrap();
            let mut ins = Insert::new("STAMP", Vector3::ZERO);
            let mut att = AttributeEntity::new("REF".into(), "C34".into());
            att.insertion_point = Vector3::new(50.0, 50.0, 0.0);
            att.height = 2.5;
            att.common.layer = att_layer.to_owned();
            ins.attributes.push(att);
            let layers = build_layer_states(&doc);
            let mut budget = 8;
            let exact = exact_insert_bbox_mat4_with_clips(
                &doc, &ins, &crate::transform::Mat4::IDENTITY, Some(&layers), None,
                &[], &mut Vec::new(), &mut budget, 0, parent_off, None,
            );
            let tag = format!("layer={att_layer:?} parent_off={parent_off}");
            let ExactInsertBbox::Computed(Some((x0, y0, x1, y1))) = exact else {
                panic!("{tag}: {exact:?}");
            };
            assert_eq!((x0, y0), (10.0, 10.0), "{tag}");
            if shown {
                assert!(x1 > 50.0 && y1 >= 52.5 - 1e-9, "{tag}: {x1} {y1}");
            } else {
                assert_eq!((x1, y1), (20.0, 20.0), "{tag}");
            }
        }
    }

    #[test]
    fn exact_minsert_bounds_every_cell_attrib_copy_through_attmode() {
        use acadrust::entities::{AttributeEntity, Insert};
        // #1371 + the shared attribute rules from main: each MINSERT cell shows its own ATTRIB
        // copy at the cell offset, and $ATTMODE still decides whether any copy is bounded.
        let exact_of = |mode: i16, cols: u16| {
            let mut doc = CadDocument::new();
            doc.header.attribute_visibility = mode;
            let line = Line::from_coords(0.0, 0.0, 0.0, 1.0, 1.0, 0.0);
            let line = doc.add_entity(EntityType::Line(line)).unwrap();
            let mut br = BlockRecord::new("CELL");
            br.entity_handles.push(line);
            doc.block_records.add(br).unwrap();
            let mut ins = Insert::new("CELL", Vector3::ZERO);
            ins.column_count = cols;
            ins.column_spacing = 10.0;
            let mut att = AttributeEntity::new("REF".into(), "C34".into());
            att.insertion_point = Vector3::new(50.0, 50.0, 0.0);
            att.height = 2.5;
            ins.attributes.push(att);
            let layers = build_layer_states(&doc);
            let mut budget = 16;
            exact_insert_bbox_mat4_with_clips(
                &doc, &ins, &crate::transform::Mat4::IDENTITY, Some(&layers), None,
                &[], &mut Vec::new(), &mut budget, 0, false, None,
            )
        };
        let ExactInsertBbox::Computed(Some(single)) = exact_of(1, 1) else {
            panic!("single cell must be computed");
        };
        assert!(single.2 > 50.0, "{single:?}");
        // Three cells: the last ATTRIB copy sits 20 units right of the stored one.
        let ExactInsertBbox::Computed(Some(grid)) = exact_of(1, 3) else {
            panic!("three cells must be computed");
        };
        assert_eq!((grid.0, grid.1, grid.3), (0.0, 0.0, single.3), "{grid:?}");
        assert!((grid.2 - (single.2 + 20.0)).abs() < 1e-9, "{grid:?} vs {single:?}");
        // $ATTMODE=0 hides every copy, leaving only the three block cells.
        assert_eq!(exact_of(0, 3), ExactInsertBbox::Computed(Some((0.0, 0.0, 21.0, 1.0))));
    }

    #[test]
    fn block_member_layout_limit_survives_constant_attdef_bounds() {
        use acadrust::entities::{AttributeDefinition, Insert, MText};
        let styled = |runs: usize| {
            let value: String = (0..runs)
                .map(|i| if i % 2 == 0 { r"{\C1;A}" } else { r"{\C2;A}" })
                .collect();
            EntityType::MText(Box::new(MText::with_value(value, Vector3::ZERO).with_height(1.)))
        };
        // 8192 runs is the last complete layout; 8193 must stay an error, not a smaller box.
        for (runs, complete) in [(8192, true), (8193, false)] {
            let mut doc = CadDocument::new();
            let mut def = AttributeDefinition::constant("KEY", "CONSTVAL");
            def.insertion_point = Vector3::new(0.0, 10.0, 0.0);
            def.height = 2.5;
            let attdef = doc.add_entity(EntityType::AttributeDefinition(Box::new(def))).unwrap();
            let label = doc.add_entity(styled(runs)).unwrap();
            let mut br = BlockRecord::new("LABEL");
            br.entity_handles.extend([attdef, label]);
            doc.block_records.add(br).unwrap();

            let decode = crate::decode_ctx::DocDecodeCtx::from_doc(&doc, None);
            let leaf = BlockLeafBounds { decode: &decode, shown: None };
            let member = |h| leaf.member(&doc, doc.get_entity(h).unwrap());
            assert_eq!(member(attdef).unwrap(), Some((0.0, 10.0, 12.2, 12.5)));
            assert_eq!(member(label).is_ok(), complete, "runs = {runs}");

            // The cached block box is all-or-nothing: a partial MTEXT discards it entirely.
            let layers = build_layer_states(&doc);
            let cached = compute_block_bboxes(&doc, &layers).get("LABEL").copied();
            assert_eq!(cached.is_some(), complete, "runs = {runs}: {cached:?}");
            if let Some((x0, y0, x1, y1)) = cached {
                assert!(x0 <= 0.0 && y0 <= 10.0 && x1 >= 12.2 && y1 >= 12.5, "{cached:?}");
            }

            // Per-leaf estimates drop only the unavailable MTEXT and keep the constant value.
            let ins = Insert::new("LABEL", Vector3::new(20.0, 30.0, 0.0));
            let mut smart = Vec::new();
            expand_insert_boxes_for_smart_bbox(&doc, &ins, &layers, 1.0, 0.0, false, 0, &mut smart);
            assert!(smart.contains(&(20.0, 40.0, 32.2, 42.5)), "runs = {runs}: {smart:?}");
            assert_eq!(smart.len(), if complete { 2 } else { 1 }, "runs = {runs}: {smart:?}");
        }
    }

    #[test]
    fn shown_leaf_bounds_and_constant_attdef_are_both_block_members() {
        use acadrust::entities::{AttributeDefinition, Insert};
        // A shown extent (an attached PDF page) and a constant ATTDEF must both reach the block
        // box and the per-leaf insert boxes; neither path may drop the other's member.
        let page = (100.0, 200.0, 300.0, 400.0);
        let shown: ShownBounds<'_> = &|e: &EntityType| matches!(e, EntityType::Line(_)).then_some(page);
        for constant in [true, false] {
            let mut doc = CadDocument::new();
            let mut def = AttributeDefinition::constant("KEY", "CONSTVAL");
            def.insertion_point = Vector3::new(0.0, 10.0, 0.0);
            def.height = 2.5;
            def.flags.constant = constant;
            let attdef = doc.add_entity(EntityType::AttributeDefinition(Box::new(def))).unwrap();
            let line = Line::from_coords(1.0, 1.0, 0.0, 2.0, 2.0, 0.0);
            let line = doc.add_entity(EntityType::Line(line)).unwrap();
            let mut br = BlockRecord::new("LABEL");
            br.entity_handles.extend([attdef, line]);
            doc.block_records.add(br).unwrap();
            let layers = build_layer_states(&doc);

            let decode = crate::decode_ctx::DocDecodeCtx::from_doc(&doc, None);
            let leaf = BlockLeafBounds { decode: &decode, shown: Some(shown) };
            let attdef_box = constant.then_some((0.0, 10.0, 12.2, 12.5));
            assert_eq!(leaf.member(&doc, doc.get_entity(attdef).unwrap()).unwrap(), attdef_box);
            assert_eq!(leaf.member(&doc, doc.get_entity(line).unwrap()).unwrap(), Some(page));

            let blk = compute_block_bboxes_with_shown(&doc, &layers, None, Some(shown));
            let want = if constant { (0.0, 10.0, 300.0, 400.0) } else { page };
            assert_eq!(blk.get("LABEL").copied(), Some(want), "constant = {constant}");

            // The per-leaf insert boxes run through the same member rule under the INSERT
            // transform: the shown page and (only when constant) the ATTDEF default.
            let ins = Insert::new("LABEL", Vector3::new(20.0, 30.0, 0.0));
            let mut boxes = Vec::new();
            expand_insert_boxes_rec(
                &doc,
                &leaf,
                &ins,
                &layers,
                "",
                cad_kernel::KernelMat2D::identity(),
                1.0,
                0.0,
                false,
                0,
                &mut Vec::new(),
                &mut boxes,
            );
            let shown_box = (120.0, 230.0, 320.0, 430.0);
            let want = if constant {
                vec![(20.0, 40.0, 32.2, 42.5), shown_box]
            } else {
                vec![shown_box]
            };
            assert_eq!(boxes, want, "constant = {constant}");
        }
    }

    #[test]
    fn unset_dimension_points_do_not_reach_the_origin_373() {
        use acadrust::entities::{Dimension, DimensionArc, DimensionLinear};
        let bounds = |dim: Dimension| {
            let ent = EntityType::Dimension(Box::new(dim.clone()));
            dimension_bounds_2d(&CadDocument::new(), &ent, &dim, |x, y| (x, y))
                .expect("complete dimension graphics")
                .expect("dimension bounds")
        };

        let mut linear = DimensionLinear::new(
            Vector3::new(500.0, 700.0, 0.0),
            Vector3::new(540.0, 700.0, 0.0),
        );
        linear.definition_point = Vector3::new(540.0, 720.0, 0.0);
        // A constraint label is drawn without a block, and so without synthesized lines.
        linear.base.common.layer = "*LayerNameForDynamicConstraint".into();
        assert_eq!(bounds(Dimension::Linear(linear)), (500.0, 700.0, 540.0, 720.0));

        let mut arc = DimensionArc::default();
        arc.base.common.layer = "*ADSK_CONSTRAINTS".into();
        arc.first_extension_point = Vector3::new(510.0, 700.0, 0.0);
        arc.second_extension_point = Vector3::new(500.0, 710.0, 0.0);
        arc.definition_point = Vector3::new(508.0, 708.0, 0.0);
        assert_eq!(bounds(Dimension::Arc(arc.clone())), (500.0, 700.0, 510.0, 710.0));

        arc.has_leader = true;
        arc.first_leader_point = Vector3::new(508.0, 708.0, 0.0);
        arc.second_leader_point = Vector3::new(530.0, 730.0, 0.0);
        assert_eq!(bounds(Dimension::Arc(arc)), (500.0, 700.0, 530.0, 730.0));
    }

    #[test]
    fn degenerate_origin_line_filtered_in_large_coord_block() {
        let degen = EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 0.0, 0.0, 0.0));
        assert!(
            entity_raw_bbox_2d(&degen).is_none(),
            "degenerate (0,0)-(0,0) LINE must be filtered under identity world"
        );

        let non_origin_pt_line =
            EntityType::Line(Line::from_coords(500_000.0, 200_000.0, 0.0, 500_000.0, 200_000.0, 0.0));
        assert_eq!(
            entity_raw_bbox_2d(&non_origin_pt_line),
            Some((500_000.0, 200_000.0, 500_000.0, 200_000.0))
        );

        // Inside a large-coordinate block definition, a stray (0,0)-(0,0) LINE must NOT pull
        // the computed block bbox back to the origin.
        let mut doc = CadDocument::new();
        let mut br = BlockRecord::new("LARGE_COORD_BLK");
        let h_degen = doc
            .add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 0.0, 0.0, 0.0)))
            .expect("add degen line");
        let h_real = doc
            .add_entity(EntityType::Line(Line::from_coords(
                500_000.0, 200_000.0, 0.0, 500_120.0, 200_080.0, 0.0,
            )))
            .expect("add real line");
        br.entity_handles.push(h_degen);
        br.entity_handles.push(h_real);
        doc.block_records.add(br).expect("add block record");

        let layer_states = build_layer_states(&doc);
        let blk_bboxes = compute_block_bboxes(&doc, &layer_states);
        let bb = blk_bboxes
            .get("LARGE_COORD_BLK")
            .copied()
            .expect("block bbox computed");
        assert!((bb.0 - 500_000.0).abs() < 1e-9, "xmin pulled toward origin: {bb:?}");
        assert!((bb.1 - 200_000.0).abs() < 1e-9, "ymin pulled toward origin: {bb:?}");
        assert!((bb.2 - 500_120.0).abs() < 1e-9);
        assert!((bb.3 - 200_080.0).abs() < 1e-9);
    }

    /// Visible PARENT holding an ON line and MARK placed on `inner`; MARK holds a far layer-0
    /// line and an ON line (#1452). An off `inner` hides only what inherits it, a frozen one
    /// hides the whole reference, so every bounds path agrees with the drawn lines.
    fn nested_hidden_insert_doc(inner_frozen: bool, parent_line: bool) -> CadDocument {
        use acadrust::entities::Insert;
        use acadrust::tables::Layer;
        let mut doc = CadDocument::new();
        for name in ["ON", "INNER"] {
            let mut layer = Layer::new(name);
            layer.flags.off = name == "INNER" && !inner_frozen;
            layer.flags.frozen = name == "INNER" && inner_frozen;
            doc.layers.add(layer).expect("add layer");
        }
        let line = |x0: f64, y0: f64, x1: f64, y1: f64, layer: &str| {
            let mut l = Line::from_coords(x0, y0, 0.0, x1, y1, 0.0);
            l.common.layer = layer.to_owned();
            EntityType::Line(l)
        };
        let mut mark = BlockRecord::new("MARK");
        for e in [line(-50_000.0, 0.0, -50_000.0, 100.0, "0"), line(0.0, 0.0, 900.0, 300.0, "ON")] {
            mark.entity_handles.push(doc.add_entity(e).expect("add mark line"));
        }
        doc.block_records.add(mark).expect("add MARK");
        let mut parent = BlockRecord::new("PARENT");
        if parent_line {
            let h = doc.add_entity(line(0.0, 0.0, 1000.0, 1000.0, "ON")).expect("add parent line");
            parent.entity_handles.push(h);
        }
        let mut inner = Insert::new("MARK", Vector3::new(2000.0, 0.0, 0.0));
        inner.common.layer = "INNER".to_owned();
        parent.entity_handles.push(doc.add_entity(EntityType::Insert(Box::new(inner))).expect("add inner insert"));
        doc.block_records.add(parent).expect("add PARENT");
        doc
    }

    #[test]
    fn block_bounds_keep_visible_children_of_inserts_on_off_layers_1452() {
        use acadrust::entities::Insert;
        let cases = [
            (false, true, Some((0.0, 0.0, 2900.0, 1000.0))),
            (false, false, Some((2000.0, 0.0, 2900.0, 300.0))),
            (true, true, Some((0.0, 0.0, 1000.0, 1000.0))),
            (true, false, None),
        ];
        for (frozen, parent_line, expected) in cases {
            let doc = nested_hidden_insert_doc(frozen, parent_line);
            let layer_states = build_layer_states(&doc);
            let label = format!("frozen={frozen} parent_line={parent_line}");
            assert_eq!(compute_block_bboxes(&doc, &layer_states).get("PARENT").copied(), expected, "{label}");

            let mut top = Insert::new("PARENT", Vector3::new(0.0, 0.0, 0.0));
            top.common.layer = "ON".to_owned();
            let exact = exact_insert_bbox_mat4_with_clips(
                &doc,
                &top,
                &crate::transform::Mat4::IDENTITY,
                Some(&layer_states),
                None,
                &[],
                &mut Vec::new(),
                &mut 2048,
                0,
                false,
                None,
            );
            assert_eq!(exact, ExactInsertBbox::Computed(expected), "{label}");

            let mut boxes = Vec::new();
            expand_insert_boxes_for_smart_bbox(&doc, &top, &layer_states, 1.0, 0.0, false, 0, &mut boxes);
            let union = boxes.iter().copied().reduce(|a, b| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)));
            assert_eq!(union, expected, "{label}");
        }
    }

    /// PARENT holds an ON line, a far constraint line, MARK placed on ON and MARK placed on a
    /// constraint layer; MARK holds an ON line and a far constraint line. Constraint members
    /// never plot, so no nested bounds path counts them (#1329).
    #[test]
    fn nested_dimensional_constraints_frame_no_block_bounds_1329() {
        use acadrust::entities::Insert;
        use acadrust::tables::Layer;
        let mut doc = CadDocument::new();
        for name in ["ON", "*ADSK_CONSTRAINTS", "*LayerNameForDynamicConstraint", "*ADSK_CONSTRAINTS_OLD"] {
            let mut layer = Layer::new(name);
            layer.is_plottable = true;
            doc.layers.add(layer).expect("add layer");
        }
        let line = |x0: f64, y0: f64, x1: f64, y1: f64, layer: &str| {
            let mut l = Line::from_coords(x0, y0, 0.0, x1, y1, 0.0);
            l.common.layer = layer.to_owned();
            EntityType::Line(l)
        };
        let mut mark = BlockRecord::new("MARK");
        for e in [
            line(0.0, 0.0, 900.0, 300.0, "ON"),
            line(-50_000.0, 0.0, -50_000.0, 100.0, "*ADSK_CONSTRAINTS"),
        ] {
            mark.entity_handles.push(doc.add_entity(e).expect("add mark line"));
        }
        doc.block_records.add(mark).expect("add MARK");
        let mut parent = BlockRecord::new("PARENT");
        for e in [
            line(0.0, 0.0, 1000.0, 1000.0, "ON"),
            line(5000.0, 5000.0, 6000.0, 6000.0, "*LayerNameForDynamicConstraint"),
        ] {
            parent.entity_handles.push(doc.add_entity(e).expect("add parent line"));
        }
        let mut shown = Insert::new("MARK", Vector3::new(2000.0, 0.0, 0.0));
        shown.common.layer = "ON".to_owned();
        let mut constraint = Insert::new("MARK", Vector3::new(0.0, 90_000.0, 0.0));
        constraint.common.layer = "*ADSK_CONSTRAINTS_1".to_owned();
        for ins in [shown, constraint] {
            parent.entity_handles.push(doc.add_entity(EntityType::Insert(Box::new(ins))).expect("add insert"));
        }
        doc.block_records.add(parent).expect("add PARENT");
        let layer_states = build_layer_states(&doc);
        let expected = Some((0.0, 0.0, 2900.0, 1000.0));

        let cached = compute_block_bboxes(&doc, &layer_states);
        assert_eq!(cached.get("PARENT").copied(), expected);
        assert_eq!(cached.get("MARK").copied(), Some((0.0, 0.0, 900.0, 300.0)));

        let mut top = Insert::new("PARENT", Vector3::new(0.0, 0.0, 0.0));
        top.common.layer = "ON".to_owned();
        let exact = exact_insert_bbox_mat4_with_clips(
            &doc,
            &top,
            &crate::transform::Mat4::IDENTITY,
            Some(&layer_states),
            None,
            &[],
            &mut Vec::new(),
            &mut 2048,
            0,
            false,
            None,
        );
        assert_eq!(exact, ExactInsertBbox::Computed(expected));

        let mut boxes = Vec::new();
        expand_insert_boxes_for_smart_bbox(&doc, &top, &layer_states, 1.0, 0.0, false, 0, &mut boxes);
        let union = boxes.iter().copied().reduce(|a, b| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)));
        assert_eq!(union, expected);

        // An ordinary layer that only starts with a system name still frames.
        let mut doc2 = CadDocument::new();
        let mut br = BlockRecord::new("LOOKALIKE");
        br.entity_handles.push(
            doc2.add_entity(line(0.0, 0.0, 10.0, 10.0, "*ADSK_CONSTRAINTS_OLD")).expect("add line"),
        );
        doc2.block_records.add(br).expect("add LOOKALIKE");
        let ls2 = build_layer_states(&doc2);
        assert_eq!(compute_block_bboxes(&doc2, &ls2).get("LOOKALIKE").copied(), Some((0.0, 0.0, 10.0, 10.0)));
    }

    /// An `INSERT` on an OFF dimensional-constraint layer frames none of its visible members,
    /// unlike one on an ordinary OFF layer: render and inspect both frame OFF inserts through
    /// `OffInsertFrame`, and a constraint subtree never plots (#1329).
    #[test]
    fn off_insert_frame_skips_inserts_on_constraint_layers_1329() {
        use acadrust::entities::Insert;
        use acadrust::tables::Layer;
        let mut doc = CadDocument::new();
        for (name, off) in [("VIS", false), ("HIDDEN", true), ("*ADSK_CONSTRAINTS", true), ("*LayerNameForDynamicConstraint", false)] {
            let mut layer = Layer::new(name);
            layer.flags.off = off;
            doc.layers.add(layer).expect("add layer");
        }
        let mut br = BlockRecord::new("B");
        let mut lv = Line::from_coords(10.0, 20.0, 0.0, 40.0, 60.0, 0.0);
        lv.common.layer = "VIS".into();
        br.entity_handles.push(doc.add_entity(EntityType::Line(lv)).expect("lv"));
        doc.block_records.add(br).expect("B");
        let ls = build_layer_states(&doc);
        let frame = OffInsertFrame::new(&doc, &ls, None, (1.0, 0.0, false));
        let on = |layer: &str| {
            let mut ins = Insert::new("B", Vector3::ZERO);
            ins.common.layer = layer.into();
            ins
        };
        let id = cad_kernel::KernelMat2D::identity();
        assert_eq!(frame.of_insert(&on("HIDDEN"), id), Some((10.0, 20.0, 40.0, 60.0)));
        assert_eq!(frame.of_insert(&on("*ADSK_CONSTRAINTS"), id), None);
        assert_eq!(frame.of_insert(&on("*LayerNameForDynamicConstraint"), id), None);
        assert_eq!(frame.of_entity(&EntityType::Insert(Box::new(on("*ADSK_CONSTRAINTS"))), ""), None);
    }

    /// A host override of an xref layer (`XR|*ADSK_CONSTRAINTS`, `XR|Defpoints`) keeps its
    /// visibility but can never make the xref's never-plotted layer plottable again (#1329).
    #[test]
    fn xref_override_cannot_make_never_plotted_child_layers_plottable_1329() {
        use acadrust::tables::Layer;
        let mut child_doc = CadDocument::new();
        for name in ["*ADSK_CONSTRAINTS", "Defpoints", "WALL"] {
            let mut layer = Layer::new(name);
            layer.is_plottable = true;
            child_doc.layers.add_or_replace(layer);
        }
        let mut host_doc = CadDocument::new();
        for (name, off) in [("XR|*ADSK_CONSTRAINTS", true), ("XR|Defpoints", false), ("XR|WALL", false)] {
            let mut layer = Layer::new(name);
            layer.is_plottable = true;
            layer.flags.off = off;
            host_doc.layers.add(layer).expect("add host override layer");
        }
        let host_states = build_layer_states(&host_doc);
        // The xref-dependent host names are ordinary layers to the predicate.
        assert!(host_states["xr|*adsk_constraints"].plottable);
        let child = crate::fidelity_ext::ResolvedXref {
            block_name: "XR".into(),
            raw_xref_path: "xr.dwg".into(),
            resolved_path: "xr.dwg".into(),
            is_overlay: false,
            decode_ctx: crate::decode_ctx::DocDecodeCtx::from_doc(&child_doc, None),
            layer_states: build_layer_states(&child_doc),
            doc: std::sync::Arc::new(child_doc),
            text_styles: Default::default(),
            children: Vec::new(),
        };
        let merged = effective_xref_layer_states(&host_states, &child);
        assert!(!merged["*adsk_constraints"].plottable);
        assert!(!merged["*adsk_constraints"].visible, "the host OFF override still applies");
        assert!(!merged["defpoints"].plottable);
        assert!(merged["defpoints"].visible);
        assert!(merged["wall"].plottable);
    }

    /// Layer "0" inside a reference on an off layer resolves to that layer, while an explicit
    /// layer keeps its own state; an insert stays expandable unless its layer is frozen.
    #[test]
    fn block_child_shown_follows_autocad_inheritance_1452() {
        let doc = nested_hidden_insert_doc(false, true);
        let ls = build_layer_states(&doc);
        let common = |layer: &str| {
            let mut l = Line::from_coords(0.0, 0.0, 0.0, 1.0, 1.0, 0.0);
            l.common.layer = layer.to_owned();
            l.common
        };
        let effect = |layer: &str, container: bool, parent_off: bool| {
            block_child_shown(&doc, &common(layer), container, Some(&ls), parent_off)
        };
        assert_eq!(effect("ON", false, true), Some(false));
        assert_eq!(effect("0", false, false), Some(false));
        assert_eq!(effect("0", false, true), None);
        assert_eq!(effect("0", true, true), Some(true));
        assert_eq!(effect("INNER", false, false), None);
        assert_eq!(effect("INNER", true, false), Some(true));
        assert_eq!(effect("ON", true, true), Some(false));
        let frozen = nested_hidden_insert_doc(true, true);
        let fls = build_layer_states(&frozen);
        assert_eq!(block_child_shown(&frozen, &common("INNER"), true, Some(&fls), false), None);
        // Without a layer table the document's own layer flags decide the same way.
        assert_eq!(block_child_shown(&doc, &common("INNER"), true, None, false), Some(true));
        assert_eq!(block_child_shown(&frozen, &common("INNER"), true, None, false), None);
    }

    #[test]
    fn annotated_entity_bbox_respects_off_and_frozen_insert_layers() {
        use acadrust::entities::{Insert, Line};
        use acadrust::tables::Layer;
        let mut doc = CadDocument::new();
        let mut off = Layer::new("INS_OFF");
        off.flags.off = true;
        doc.layers.add(off).expect("INS_OFF");
        let mut frz = Layer::new("INS_FRZ");
        frz.flags.frozen = true;
        doc.layers.add(frz).expect("INS_FRZ");
        doc.layers.add(Layer::new("VIS")).expect("VIS");
        let mut br = BlockRecord::new("B");
        let mut l0 = Line::from_coords(0.0, 0.0, 0.0, 500.0, 500.0, 0.0);
        l0.common.layer = "0".into();
        br.entity_handles.push(doc.add_entity(EntityType::Line(l0)).expect("l0"));
        let mut lv = Line::from_coords(10.0, 20.0, 0.0, 40.0, 60.0, 0.0);
        lv.common.layer = "VIS".into();
        br.entity_handles.push(doc.add_entity(EntityType::Line(lv)).expect("lv"));
        doc.block_records.add(br).expect("B");
        let ls = build_layer_states(&doc);
        let blk_bboxes = compute_block_bboxes(&doc, &ls);
        let xclip = crate::scene_ir::XClipIndex::default();
        let view = BboxViewCtx { doc: &doc, blk_bboxes: &blk_bboxes, layer_states: &ls, xclip_index: &xclip };
        let anno = crate::scene_ir::SceneMat2D::identity();
        let mut ins_off = Insert::new("B", Vector3::ZERO);
        ins_off.common.layer = "INS_OFF".into();
        let bb = annotated_entity_bbox(&view, &EntityType::Insert(Box::new(ins_off)), &anno, (1.0, 0.0, false))
            .expect("ok")
            .expect("visible child");
        assert!((bb.0 - 10.0).abs() < 1e-6 && (bb.1 - 20.0).abs() < 1e-6 && (bb.2 - 40.0).abs() < 1e-6 && (bb.3 - 60.0).abs() < 1e-6, "{bb:?}");
        let mut ins_frz = Insert::new("B", Vector3::ZERO);
        ins_frz.common.layer = "INS_FRZ".into();
        let ins_frz_ent = EntityType::Insert(Box::new(ins_frz));
        assert_eq!(annotated_entity_bbox(&view, &ins_frz_ent, &anno, (1.0, 0.0, false)).expect("ok"), None);

        // With `layer_states = None`, `block_child_shown` still reads `doc.layers` directly
        // (`None` strictly means invisible/FROZEN, never "unknown"): FROZEN stays None, OFF keeps VIS.
        let mut ins_off_none = Insert::new("B", Vector3::ZERO);
        ins_off_none.common.layer = "INS_OFF".into();
        let bb_none = entity_bbox_rotated_indexed_with_layers(
            &doc, &EntityType::Insert(Box::new(ins_off_none)), &blk_bboxes, None, None, 1.0, 0.0, false,
        )
        .expect("VIS child with layer_states=None");
        assert!((bb_none.0 - 10.0).abs() < 1e-6 && (bb_none.2 - 40.0).abs() < 1e-6, "{bb_none:?}");
        assert_eq!(
            entity_bbox_rotated_indexed_with_layers(&doc, &ins_frz_ent, &blk_bboxes, None, None, 1.0, 0.0, false),
            None
        );

        // Nested INSERT on layer "0" inside an OFF INSERT still shows inner explicit VIS child.
        let mut outer_br = BlockRecord::new("OUTER_B");
        let mut inner = Insert::new("B", Vector3::ZERO);
        inner.common.layer = "0".into();
        outer_br.entity_handles.push(doc.add_entity(EntityType::Insert(Box::new(inner))).expect("inner"));
        doc.block_records.add(outer_br).expect("OUTER_B");
        let blk_bboxes = compute_block_bboxes(&doc, &ls);
        let view_outer = BboxViewCtx { doc: &doc, blk_bboxes: &blk_bboxes, layer_states: &ls, xclip_index: &xclip };
        let mut outer_ins = Insert::new("OUTER_B", Vector3::ZERO);
        outer_ins.common.layer = "INS_OFF".into();
        let bb_nested = annotated_entity_bbox(&view_outer, &EntityType::Insert(Box::new(outer_ins)), &anno, (1.0, 0.0, false))
            .expect("ok")
            .expect("nested VIS child");
        assert!((bb_nested.0 - 10.0).abs() < 1e-6 && (bb_nested.2 - 40.0).abs() < 1e-6, "{bb_nested:?}");
    }

    /// UCS votes come from the text an insert on an off layer still draws (#1452): its text on a
    /// visible layer votes, its layer-0 text inherits the off layer and does not, and a frozen
    /// layer hides the whole reference.
    #[test]
    fn detect_ucs_counts_visible_text_inside_inserts_on_off_layers_1452() {
        use acadrust::entities::{Insert, Text};
        use acadrust::tables::Layer;
        let ucs = |inner_off: bool, inner_frozen: bool| {
            let mut doc = CadDocument::new();
            let a = 30_f64.to_radians();
            doc.header.model_space_ucs_x_axis = Vector3::new(a.cos(), a.sin(), 0.0);
            for name in ["ON", "INNER"] {
                let mut layer = Layer::new(name);
                layer.flags.off = name == "INNER" && inner_off;
                layer.flags.frozen = name == "INNER" && inner_frozen;
                doc.layers.add(layer).expect("add layer");
            }
            // Three ON texts along the UCS, outvoted by four layer-0 texts at 0 deg when shown.
            let texts = [("ON", a), ("ON", a), ("ON", a), ("0", 0.0), ("0", 0.0), ("0", 0.0), ("0", 0.0)];
            let mut notes = BlockRecord::new("NOTES");
            for (i, (layer, rotation)) in texts.into_iter().enumerate() {
                let mut t = Text::with_value("A", Vector3::new(i as f64 * 10.0, 0.0, 0.0)).with_height(1.0);
                t.rotation = rotation;
                t.common.layer = layer.to_owned();
                notes.entity_handles.push(doc.add_entity(EntityType::Text(Box::new(t))).expect("add text"));
            }
            doc.block_records.add(notes).expect("add NOTES");
            let mut ins = Insert::new("NOTES", Vector3::new(0.0, 0.0, 0.0));
            ins.common.layer = "INNER".to_owned();
            let ins = EntityType::Insert(Box::new(ins));
            detect_ucs_deg(&doc, "Model", &[&ins], &build_layer_states(&doc))
        };
        assert_eq!(ucs(true, false), 30.0, "off: only the ON-layer texts vote");
        assert_eq!(ucs(false, false), 0.0, "visible: the layer-0 texts outvote the UCS");
        assert_eq!(ucs(false, true), 0.0, "frozen: no text votes");
    }

    #[test]
    fn insert_bbox_drops_conics_with_undefined_ocs_normal() {
        use acadrust::entities::{Arc, Circle, Ellipse};
        let insert_bbox = |child: EntityType| {
            let mut doc = CadDocument::new();
            let mut br = BlockRecord::new("BLK");
            br.entity_handles.push(doc.add_entity(child).expect("add child"));
            doc.block_records.add(br).expect("add block record");
            let ins = acadrust::entities::Insert::new("BLK", Vector3::new(10.0, 20.0, 0.0));
            exact_insert_bbox_mat4_with_clips(
                &doc,
                &ins,
                &crate::transform::Mat4::IDENTITY,
                None,
                None,
                &[],
                &mut Vec::new(),
                &mut 16,
                0,
                false,
                None,
            )
        };
        let conics = |n: Vector3| {
            let mut ci = Circle::new();
            ci.normal = n;
            ci.radius = 5.0;
            let mut ar = Arc::new();
            ar.normal = n;
            ar.radius = 5.0;
            ar.end_angle = std::f64::consts::FRAC_PI_2;
            let mut el = Ellipse::new();
            el.normal = n;
            el.major_axis = Vector3::new(10.0, 0.0, 0.0);
            el.minor_axis_ratio = 0.5;
            el.start_parameter = 0.0;
            el.end_parameter = std::f64::consts::TAU;
            [EntityType::Circle(ci), EntityType::Arc(ar), EntityType::Ellipse(Box::new(el))]
        };
        let empty = ExactInsertBbox::Computed(None);
        // The probe and every extractor call these undefined; the INSERT extent must not keep
        // the +Z fallback geometry that nothing draws or measures.
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            for axis in 0..3 {
                let mut c = [0.0, 0.0, 1.0];
                c[axis] = bad;
                for e in conics(Vector3::new(c[0], c[1], c[2])) {
                    assert!(crate::text_decode::entity_has_invalid_coords(&e), "{bad} @{axis}");
                    assert_eq!(insert_bbox(e), empty, "{bad} @{axis}");
                }
            }
        }
        // Defined normals (flipped, huge, zero-length +Z default) keep their exact extent.
        for n in [
            Vector3::new(0.0, 0.0, -1.0),
            Vector3::new(0.0, 0.0, f64::MAX),
            Vector3::new(0.0, 0.0, 0.0),
        ] {
            for e in conics(n) {
                assert!(!crate::text_decode::entity_has_invalid_coords(&e), "{:?}", n.z);
                match insert_bbox(e) {
                    ExactInsertBbox::Computed(Some((x0, _, x1, _))) => {
                        assert!(x1 - x0 > 4.9 && x0.is_finite() && x1.is_finite(), "{x0}..{x1}")
                    }
                    other => panic!("defined conic lost its extent: {other:?}"),
                }
            }
        }
    }

    #[test]
    fn degenerate_origin_line_filtered_under_rotated_world_and_inside_insert() {
        let ctx = crate::decode_ctx::DocDecodeCtx::default_western();
        let doc = CadDocument::new();
        let line = |a: Vector3, b: Vector3| {
            EntityType::Line(Line::from_coords(a.x, a.y, a.z, b.x, b.y, b.z))
        };
        let far = Vector3::new(500_000.0, 200_000.0, 0.0);
        let rot = crate::transform::Mat4::from_affine2d([0.8, -0.6, 0.6, 0.8, 0.0, 0.0]);
        let rotated = |e: &EntityType| leaf_entity_bbox_mat4(e, &rot, false, TextSource { doc: &doc, decode: &ctx });
        assert_eq!(rotated(&line(Vector3::ZERO, Vector3::ZERO)), None);
        assert!(rotated(&line(far, far)).is_some());
        assert!(rotated(&line(Vector3::ZERO, far)).is_some());

        let insert_bbox = |child: EntityType, normal: Vector3| {
            let mut doc = CadDocument::new();
            let mut br = BlockRecord::new("BLK");
            br.entity_handles.push(doc.add_entity(child).expect("add child"));
            doc.block_records.add(br).expect("add block record");
            let mut ins = acadrust::entities::Insert::new("BLK", Vector3::new(10.0, 20.0, 0.0));
            ins.normal = normal;
            exact_insert_bbox_mat4_with_clips(
                &doc,
                &ins,
                &crate::transform::Mat4::IDENTITY,
                None,
                None,
                &[],
                &mut Vec::new(),
                &mut 16,
                0,
                false,
                None,
            )
        };
        let plan = Vector3::new(0.0, 0.0, 1.0);
        let tilted = Vector3::new(1.0, 0.0, 0.0);
        let up = Vector3::new(0.0, 0.0, 100.0);
        let empty = ExactInsertBbox::Computed(None);
        for normal in [plan, tilted] {
            assert_eq!(insert_bbox(line(Vector3::ZERO, Vector3::ZERO), normal), empty);
            assert_ne!(insert_bbox(line(far, far), normal), empty);
        }
        // A vertical LINE at the origin is a placeholder point in plan view only: a tilted
        // INSERT projects its Z extent onto the sheet as a real segment.
        assert_eq!(insert_bbox(line(Vector3::ZERO, up), plan), empty);
        match insert_bbox(line(Vector3::ZERO, up), tilted) {
            ExactInsertBbox::Computed(Some((x0, _, x1, _))) => {
                assert!((x1 - x0 - 100.0).abs() < 1e-9, "Z extent lost: {x0}..{x1}")
            }
            other => panic!("tilted vertical LINE dropped: {other:?}"),
        }
    }

    #[test]
    fn face3d_invisible_edges_preserves_bounding_box_semantics() {
        let mut face = Face3D::new(
            Vector3::new(10.0, 20.0, 0.0),
            Vector3::new(40.0, 20.0, 0.0),
            Vector3::new(40.0, 50.0, 0.0),
            Vector3::new(10.0, 50.0, 0.0),
        );
        face.invisible_edges = InvisibleEdgeFlags::from_bits(0x0F);
        let ent = EntityType::Face3D(Box::new(face));
        let bb = entity_raw_bbox_2d(&ent).expect("3DFACE bbox preserved");
        assert_eq!(bb, (10.0, 20.0, 40.0, 50.0));

        let zero_face = Face3D::new(Vector3::ZERO, Vector3::ZERO, Vector3::ZERO, Vector3::ZERO);
        assert!(entity_raw_bbox_2d(&EntityType::Face3D(Box::new(zero_face))).is_none());
    }

    #[test]
    fn kernel_mat2d_affine_matches_visual_corners_aabb_xf() {
        let corners = [(0.0, 0.0), (10.0, 0.0), (10.0, 4.0), (0.0, 4.0)];
        let theta = 30.0_f64.to_radians();
        let (s, c) = theta.sin_cos();
        let mat = cad_kernel::KernelMat2D {
            a: 2.0 * c,
            b: -2.0 * s,
            c: 2.0 * s,
            d: 2.0 * c,
            tx: 100.0,
            ty: -50.0,
        };
        let got = visual_corners_aabb_xf(Some(corners), Some(mat), false, 1.0, 0.0)
            .expect("transformed aabb");
        let mut ex0 = f64::INFINITY;
        let mut ey0 = f64::INFINITY;
        let mut ex1 = f64::NEG_INFINITY;
        let mut ey1 = f64::NEG_INFINITY;
        for (x, y) in corners {
            let (wx, wy) = mat.apply(x, y);
            ex0 = ex0.min(wx);
            ey0 = ey0.min(wy);
            ex1 = ex1.max(wx);
            ey1 = ey1.max(wy);
        }
        assert!((got[0] - ex0).abs() < 1e-12);
        assert!((got[1] - ey0).abs() < 1e-12);
        assert!((got[2] - ex1).abs() < 1e-12);
        assert!((got[3] - ey1).abs() < 1e-12);

        // Cross-check leaf_entity_bbox_mat4 on a rotated LINE against analytic Mat4 projection.
        let ln = EntityType::Line(Line::from_coords(10.0, 20.0, 0.0, 30.0, 50.0, 0.0));
        let m4 = mat.embedded();
        let ctx = crate::decode_ctx::DocDecodeCtx::default_western();
        let doc = CadDocument::new();
        let bb = leaf_entity_bbox_mat4(&ln, &m4, false, TextSource { doc: &doc, decode: &ctx }).expect("line bbox");
        let (p0x, p0y) = mat.apply(10.0, 20.0);
        let (p1x, p1y) = mat.apply(30.0, 50.0);
        assert!((bb.0 - p0x.min(p1x)).abs() < 1e-12);
        assert!((bb.1 - p0y.min(p1y)).abs() < 1e-12);
        assert!((bb.2 - p0x.max(p1x)).abs() < 1e-12);
        assert!((bb.3 - p0y.max(p1y)).abs() < 1e-12);
    }

    #[test]
    fn anti_masking_ejects_remote_ten_text_outlier_cluster_and_preserves_frames() {
        let mut boxes = Vec::new();
        let mut is_text = Vec::new();
        // Main dense cluster: 200 small entities inside [2_424_487..2_483_887, 229_208..418_786].
        for k in 0..200 {
            let x = 2_425_000.0 + ((k % 20) as f64) * 2_800.0;
            let y = 230_000.0 + ((k / 20) as f64) * 18_000.0;
            boxes.push((x, y, x + 2_000.0, y + 10_000.0));
            is_text.push(false);
        }
        // Enclosing outer sheet frame around main cluster (must NEVER be ejected).
        boxes.push((2_424_487.0, 229_208.0, 2_483_887.0, 418_786.0));
        is_text.push(false);
        // Remote 10-text outlier cluster mirroring real substation HVAC drawing.
        for k in 0..10 {
            let x = 1_169_089.0 + (k as f64) * 2_000.0;
            boxes.push((x, 160_383.0, x + 1_500.0, 166_596.0));
            is_text.push(true);
        }
        let res = compute_smart_bbox_with_stats_and_kinds(&boxes, Some(&is_text))
            .expect("smart bbox");
        assert_eq!(res.excluded_outlier_clusters, 1);
        assert_eq!(res.outliers_excluded, 10);
        assert!((res.sheet.0 - 2_424_487.0).abs() < 1e-6);
        assert!((res.sheet.2 - 2_483_887.0).abs() < 1e-6);
        // Raw extents_bbox MUST remain completely untouched.
        assert!((res.extents.0 - 1_169_089.0).abs() < 1e-6);
    }

    #[test]
    fn extreme_two_entity_island_is_ejected_even_at_five_percent_boundary() {
        // Mirrors real 40-entity sheet with 2 remote DIMENSION outliers at > 20x diagonal.
        let mut boxes = Vec::new();
        for k in 0..38 {
            let x = 79_025_662.0 + ((k % 8) as f64) * 3_500.0;
            let y = 89_523_118.0 + ((k / 8) as f64) * 3_500.0;
            boxes.push((x, y, x + 2_000.0, y + 2_000.0));
        }
        boxes.push((157_984_871.0, 89_032_657.0, 157_986_121.0, 89_036_297.0));
        boxes.push((157_984_566.0, 89_030_833.0, 157_985_621.0, 89_032_661.0));
        let res = compute_smart_bbox_with_stats_and_kinds(&boxes, None).expect("smart bbox");
        assert_eq!(res.excluded_outlier_clusters, 1);
        assert_eq!(res.outliers_excluded, 2);
        assert!(res.sheet.2 - res.sheet.0 < 100_000.0);

        // Tiny 5-entity drawing (3 main + 2 far): > 1/8 main-cluster guard must protect both.
        let tiny = vec![
            (0.0, 0.0, 10.0, 10.0),
            (1.0, 1.0, 11.0, 11.0),
            (2.0, 2.0, 12.0, 12.0),
            (5000.0, 0.0, 5010.0, 10.0),
            (5001.0, 0.0, 5011.0, 10.0),
        ];
        let res_tiny = compute_smart_bbox_with_stats_and_kinds(&tiny, None).expect("tiny bbox");
        assert_eq!(res_tiny.excluded_outlier_clusters, 0);
    }

    // #1124: an MTEXT whose style name is empty is on Standard, so it measures
    // with the file's Standard width factor and font, exactly like one on
    // "Standard" (any case), instead of the no-style fallback.
    #[test]
    fn mtext_with_an_empty_style_name_measures_with_the_files_standard() {
        let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_code_page("ANSI_1252");
        let corners = |doc: &CadDocument, style: &str| {
            let mut m = acadrust::entities::MText::new();
            m.value = "ABCDEFGH".to_string();
            m.height = 5.0;
            m.style = style.to_string();
            let font = doc_style_primary_font(doc, &m.style);
            mtext_visual_corners_2d_with_font(&m, TextSource { doc, decode: &decode_ctx }, font)
                .expect("complete layout")
                .expect("corners")
        };
        let mut doc = CadDocument::new();
        {
            let st = doc.text_styles.get_mut("Standard").expect("Standard");
            st.font_file = "tssdeng.shx".to_string();
            st.width_factor = 0.7;
        }
        let on_standard = corners(&doc, "Standard");
        for style in ["", " ", "STANDARD", "standard"] {
            assert_eq!(corners(&doc, style), on_standard, "style {style:?}");
        }
        assert_eq!(doc_style_primary_font(&doc, ""), "tssdeng.shx");
        assert_eq!(doc_style_primary_font(&doc, "  "), "tssdeng.shx");

        // Control: the width factor really is applied, so the cases above are
        // not equal only because the style is ignored.
        let wide = corners(&CadDocument::new(), "");
        let width = |c: [(f64, f64); 4]| c[1].0 - c[0].0;
        assert!(width(on_standard) < width(wide), "standard={on_standard:?} default={wide:?}");

        // An unknown, non-empty style is not read as Standard.
        assert_eq!(doc_style_primary_font(&doc, "NO_SUCH_STYLE"), "");
        assert!(width(corners(&doc, "NO_SUCH_STYLE")) > width(on_standard));
    }

    #[test]
    fn mirrored_text_keeps_its_ocs_anchor_and_baseline_extent() {
        use acadrust::types::Vector3;
        use TextHorizontalAlignment::{Aligned, Center, Fit, Left, Middle, Right};

        let decode = crate::decode_ctx::DocDecodeCtx::from_code_page("ANSI_1252");
        let mut text = acadrust::entities::Text::new();
        text.value = "ABC123".into();
        text.height = 2.;
        text.insertion_point = Vector3::new(50., 10., 0.);
        for angle in [0., std::f64::consts::FRAC_PI_6] {
            text.rotation = angle;
            text.alignment_point = Some(Vector3::new(50. + 12. * angle.cos(), 10. + 12. * angle.sin(), 0.));
            for align in [Left, Center, Middle, Right, Fit, Aligned] {
                text.horizontal_alignment = align;
                text.normal = Vector3::new(0., 0., 1.);
                let forward = text_visual_corners_2d(&text, &decode).unwrap();
                text.normal.z = -1.;
                let reflected = text_visual_corners_2d(&text, &decode).unwrap();
                // Reflection swaps the two ends of each readable baseline.
                for (i, (x, y)) in forward.into_iter().enumerate() {
                    let (rx, ry) = reflected[i ^ 1];
                    let tolerance = 32. * f64::EPSILON * x.hypot(y);
                    assert!((rx + x).hypot(ry - y) <= tolerance, "{align:?} {angle}: {reflected:?}");
                }
            }
        }
    }

    #[test]
    fn text_visual_corners_with_rebar_font_does_not_inflate_undecodable_percent_codes() {
        let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_code_page("ANSI_936");
        let mut t = acadrust::entities::Text::new();
        t.value = "%%13012@150".to_string();
        t.height = 300.0;
        t.width_factor = 0.8;
        assert!(text_visual_corners_2d(&t, &decode_ctx).is_some());
        assert!(text_visual_corners_2d_with_font(&t, &decode_ctx, "tssdeng.shx").is_some());
        assert_eq!(decode_ctx.snapshot_telemetry().0, 0);

        let mut m = acadrust::entities::MText::new();
        m.value = "%%13216@200".to_string();
        m.height = 300.0;
        let doc = CadDocument::new();
        let source = TextSource { doc: &doc, decode: &decode_ctx };
        assert!(mtext_visual_corners_2d(&m, source).expect("complete layout").is_some());
        let with_font = mtext_visual_corners_2d_with_font(&m, source, "tssdeng.shx");
        assert!(with_font.expect("complete layout").is_some());
        assert_eq!(decode_ctx.snapshot_telemetry().0, 0);

        let mut att = acadrust::entities::AttributeEntity::default();
        att.value = "%%1308".to_string();
        att.height = 300.0;
        att.width_factor = 0.8;
        assert!(attrib_visual_corners_2d(&att, &decode_ctx).is_some());
        assert!(attrib_visual_corners_2d_with_font(&att, &decode_ctx, "tssdeng.shx").is_some());
        assert_eq!(decode_ctx.snapshot_telemetry().0, 0);
    }

    /// `count` alternating colour runs; each `{\Cn;A}` group is one styled run.
    fn styled_runs(count: usize) -> acadrust::entities::MText {
        let value: String = (0..count).map(|i| if i % 2 == 0 { r"{\C1;A}" } else { r"{\C2;A}" }).collect();
        acadrust::entities::MText::with_value(value, Vector3::ZERO).with_height(1.0)
    }

    fn assert_run_limit(result: Result<impl std::fmt::Debug, crate::CadError>, what: &str) {
        let error = result.expect_err(what);
        assert_eq!(error.code(), crate::error_classify::CadErrorCode::ResourceLimit, "{what}: {error}");
        assert!(error.to_string().contains("MTEXT"), "{what}: {error}");
    }

    /// A multiline ATTDEF is laid out like the ATTRIB it makes, so one run past
    /// `MAX_RUNS` is a resource limit on every ATTDEF bounds path rather than a
    /// missing box, and the exact INSERT walk falls back instead of shrinking.
    #[test]
    fn multiline_attdef_bounds_report_the_run_limit() {
        use crate::mtext_layout::MAX_RUNS;
        use acadrust::entities::{AttributeDefinition, Insert};
        let identity = crate::transform::Mat4::IDENTITY;
        for (runs, complete) in [(MAX_RUNS, true), (MAX_RUNS + 1, false)] {
            let label = styled_runs(runs);
            let mut def = AttributeDefinition::constant("KEY", label.value.as_str());
            def.insertion_point = Vector3::new(0.0, 10.0, 0.0);
            def.height = 1.0;
            def.is_multiline = true;
            def.embedded_mtext = Some(Box::new(label));
            let mut doc = CadDocument::new();
            let h = doc.add_entity(EntityType::AttributeDefinition(def)).unwrap();
            let mut br = BlockRecord::new("LABEL");
            br.entity_handles.push(h);
            doc.block_records.add(br).unwrap();
            let decode = crate::decode_ctx::DocDecodeCtx::from_doc(&doc, None);
            let source = TextSource { doc: &doc, decode: &decode };
            let e = doc.get_entity(h).unwrap();
            let case = format!("runs = {runs}");

            let standalone = leaf_entity_bbox_mat4_scaled(e, &identity, true, source, 1.0);
            let member = BlockLeafBounds { decode: &decode, shown: None }.member(&doc, e);
            let layers = build_layer_states(&doc);
            let ins = Insert::new("LABEL", Vector3::new(20.0, 30.0, 0.0));
            let mut budget = 8;
            let exact = exact_insert_bbox_mat4_with_clips(
                &doc, &ins, &identity, Some(&layers), None, &[], &mut Vec::new(), &mut budget, 0,
            );
            if !complete {
                assert_run_limit(standalone, &case);
                assert_run_limit(member, &case);
                assert_eq!(exact, ExactInsertBbox::Fallback, "{case}");
                continue;
            }
            let local = standalone.expect(&case).expect(&case);
            assert_eq!(member.expect(&case), Some(local), "{case}");
            let ExactInsertBbox::Computed(Some(placed)) = exact else {
                panic!("{case}: {exact:?}");
            };
            let want = (local.0 + 20.0, local.1 + 30.0, local.2 + 20.0, local.3 + 30.0);
            let close = |a: f64, b: f64| (a - b).abs() <= 1e-9 * (1.0 + b.abs());
            assert!(
                close(placed.0, want.0) && close(placed.1, want.1) && close(placed.2, want.2) && close(placed.3, want.3),
                "{case}: {placed:?} vs {want:?}"
            );
        }
    }

    #[test]
    fn mtext_corners_report_an_exhausted_run_budget_instead_of_a_prefix_extent() {
        use crate::mtext_layout::MAX_RUNS;
        let doc = CadDocument::new();
        let decode = crate::decode_ctx::DocDecodeCtx::default_western();
        let source = TextSource { doc: &doc, decode: &decode };

        let empty = acadrust::entities::MText::with_value("", Vector3::ZERO).with_height(1.0);
        assert_eq!(mtext_visual_corners_2d(&empty, source).expect("empty label is complete"), None);

        // Exactly at the budget the layout is complete and has a real extent.
        let at_limit = styled_runs(MAX_RUNS);
        let corners = mtext_visual_corners_2d(&at_limit, source)
            .expect("MAX_RUNS runs is a complete layout")
            .expect("non-empty label has corners");
        assert!(corners[1].0 > corners[0].0, "{corners:?}");
        let entity = EntityType::MText(Box::new(at_limit));
        assert!(entity_raw_bbox_2d_in_doc(&entity, source).expect("complete").is_some());

        for count in [MAX_RUNS + 1, MAX_RUNS + MAX_RUNS / 2] {
            let over = styled_runs(count);
            assert_run_limit(mtext_visual_corners_2d(&over, source), "corners past the budget");
            assert_run_limit(
                mtext_visual_corners_2d_with_font(&over, source, "tssdeng.shx"),
                "font-aware corners past the budget",
            );
            let entity = EntityType::MText(Box::new(over));
            assert_run_limit(entity_raw_bbox_2d_in_doc(&entity, source), "leaf box past the budget");
            // The estimate has no error channel: it must withhold the box, never shrink it.
            let identity = crate::transform::Mat4::IDENTITY;
            assert_eq!(leaf_entity_bbox_mat4(&entity, &identity, true, source), None, "{count} runs");
        }
    }

    /// A multiline ATTRIB is measured as if shown; only bounds apply `$ATTMODE`.
    /// With `MAX_RUNS` runs its label is complete, one run more is a resource
    /// limit wherever the label is measured, but a label `$ATTMODE` hides is
    /// never laid out, so it cannot fail its owner's bounds.
    #[test]
    fn multiline_attrib_measurement_ignores_display_and_bounds_apply_attmode() {
        use crate::mtext_layout::MAX_RUNS;
        let label = |runs: &acadrust::entities::MText, hidden: bool| {
            let mut att = acadrust::entities::AttributeEntity::simple("NOTE", "A");
            att.flags.invisible = hidden;
            att.embedded_mtext = Some(Box::new(runs.clone()));
            att
        };
        let decode = crate::decode_ctx::DocDecodeCtx::default_western();
        let identity = crate::transform::Mat4::IDENTITY;
        let mut doc = CadDocument::new();
        let at_limit = styled_runs(MAX_RUNS);
        let over = styled_runs(MAX_RUNS + 1);
        for mode in 0..=2_i16 {
            doc.header.attribute_visibility = mode;
            let source = TextSource { doc: &doc, decode: &decode };
            for runs in [&at_limit, &over] {
                let complete = runs.value == at_limit.value;
                for hidden in [false, true] {
                    let att = label(runs, hidden);
                    let shown = mode == 2 || (mode == 1 && !hidden);
                    let measured = checked_attribute_corners_2d(&att, source);
                    let bounds = leaf_entity_bbox_mat4_scaled(
                        &EntityType::AttributeEntity(att.clone()),
                        &identity,
                        true,
                        source,
                        1.0,
                    );
                    let case = format!("mode {mode}, hidden {hidden}, complete {complete}");
                    if !complete {
                        assert_run_limit(measured, &case);
                        if shown {
                            assert_run_limit(bounds, &case);
                        } else {
                            assert_eq!(bounds.expect(&case), None, "{case}");
                        }
                        continue;
                    }
                    let corners = measured.expect(&case).expect("non-empty label");
                    let font = doc_style_primary_font(&doc, &runs.style);
                    let mtext = mtext_visual_corners_2d_with_font(runs, source, font)
                        .expect(&case)
                        .expect(&case);
                    assert_eq!(corners, mtext, "{case}");
                    assert_eq!(attribute_corners_2d(&att, source), Some(corners), "{case}");
                    // Identity world: the leaf box is the plain AABB of the label corners.
                    let expected = shown.then(|| aabb_of_4(&corners).expect("finite label"));
                    assert_eq!(bounds.expect(&case), expected, "{case}");
                }
            }
        }
    }

    /// A flag-only multiline ATTRIB (no embedded MTEXT) keeps the box of the
    /// single-line ATTRIB it stands for: one line, the same baseline and height
    /// band, and the anchor at the same fraction of its width, rotated or not,
    /// in a mirroring OCS too (readable baseline, Left and Right swapped).
    #[test]
    fn flag_only_multiline_attrib_measures_like_its_single_line_text() {
        use acadrust::entities::{HorizontalAlignment as H, VerticalAlignment as V};
        use acadrust::types::Vector3;
        let doc = CadDocument::new();
        let decode = crate::decode_ctx::DocDecodeCtx::default_western();
        let source = TextSource { doc: &doc, decode: &decode };
        // Positions along and across the baseline, relative to the anchor.
        let frame = |corners: [(f64, f64); 4], (ax, ay): (f64, f64), angle: f64| {
            let (s, c) = angle.sin_cos();
            let along = corners.map(|(x, y)| (x - ax) * c + (y - ay) * s);
            let across = corners.map(|(x, y)| (y - ay) * c - (x - ax) * s);
            let span = |v: [f64; 4]| (v.iter().copied().fold(f64::INFINITY, f64::min), v.iter().copied().fold(f64::NEG_INFINITY, f64::max));
            (span(along), span(across))
        };
        for normal in [Vector3::new(0., 0., 1.), Vector3::new(0., 0., -1.)] {
            for angle in [0., std::f64::consts::FRAC_PI_6] {
                for (h, v) in [
                    (H::Left, V::Baseline),
                    (H::Center, V::Baseline),
                    (H::Right, V::Baseline),
                    (H::Middle, V::Baseline),
                    (H::Center, V::Top),
                    (H::Right, V::Middle),
                    (H::Left, V::Top),
                ] {
                    let mut att = acadrust::entities::AttributeEntity::simple("NOTE", "A LONG ATTRIBUTE VALUE WIDER THAN TEN UNITS");
                    att.height = 2.5;
                    att.normal = normal;
                    att.rotation = angle;
                    att.insertion_point = Vector3::new(3., 4., 0.);
                    att.alignment_point = Vector3::new(40., 9., 0.);
                    att.horizontal_alignment = h;
                    att.vertical_alignment = v;
                    let anchor = attrib_anchor_xy(&att);
                    let baseline = cad_kernel::ReadableTextBaseline::of_ocs(normal, angle);
                    let fx = baseline.align_x(attrib_justification(h, v).align_x);
                    let single = checked_attribute_corners_2d(&att, source).unwrap().unwrap();
                    att.is_multiline = true;
                    let multi = checked_attribute_corners_2d(&att, source).unwrap().unwrap();
                    let case = format!("{h:?}/{v:?} at {angle} normal {normal:?}");
                    let readable = baseline.rotation_rad();
                    let ((s0, s1), s_across) = frame(single, anchor, readable);
                    let ((m0, m1), m_across) = frame(multi, anchor, readable);
                    let tol = 1e-9 * (1. + s1.abs().max(m1.abs()));
                    assert!((s_across.0 - m_across.0).abs() < tol, "{case}: baseline {s_across:?} vs {m_across:?}");
                    assert!((s_across.1 - m_across.1).abs() < tol, "{case}: top {s_across:?} vs {m_across:?}");
                    assert!((s0 + fx * (s1 - s0)).abs() < tol, "{case}: single {s0}..{s1}");
                    assert!((m0 + fx * (m1 - m0)).abs() < tol, "{case}: multi {m0}..{m1}");
                    // Far wider than the 10-unit box `MText::new` starts with.
                    assert!(m1 - m0 > 10., "{case}: wrapped to {}", m1 - m0);

                    // The ATTRIB's own width factor narrows the rows about the same
                    // anchor fraction; without it they keep the MTEXT fallback width.
                    att.width_factor = 0.7;
                    let narrow = checked_attribute_corners_2d(&att, source).unwrap().unwrap();
                    let ((n0, n1), n_across) = frame(narrow, anchor, readable);
                    let ratio = (n1 - n0) / (m1 - m0);
                    let expected = 0.7 / crate::mtext_layout::MTEXT_DEFAULT_WIDTH;
                    assert!((ratio - expected).abs() < 1e-6, "{case}: width ratio {ratio} vs {expected}");
                    assert!((n0 + fx * (n1 - n0)).abs() < tol, "{case}: narrow {n0}..{n1}");
                    assert!((n_across.0 - m_across.0).abs() < tol && (n_across.1 - m_across.1).abs() < tol, "{case}");
                }
            }
        }
    }

    /// AutoCAD has no Aligned/Fit multiline attribute: a flag-only record with one
    /// keeps the single-line box stretched between its insertion and alignment points.
    #[test]
    fn flag_only_multiline_attrib_keeps_the_aligned_and_fit_span() {
        use acadrust::entities::HorizontalAlignment as H;
        use acadrust::types::Vector3;
        let doc = CadDocument::new();
        let decode = crate::decode_ctx::DocDecodeCtx::default_western();
        let source = TextSource { doc: &doc, decode: &decode };
        for normal in [Vector3::new(0., 0., 1.), Vector3::new(0., 0., -1.)] {
            for h in [H::Aligned, H::Fit] {
                let mut att = acadrust::entities::AttributeEntity::simple("NOTE", "AB");
                att.height = 2.5;
                att.normal = normal;
                att.insertion_point = Vector3::new(3., 4., 0.);
                att.alignment_point = Vector3::new(40., 4., 0.);
                att.horizontal_alignment = h;
                let single = checked_attribute_corners_2d(&att, source).unwrap().unwrap();
                att.is_multiline = true;
                assert!(decode.attrib_mtext(&doc, &att, "").is_none(), "{h:?}");
                let multi = checked_attribute_corners_2d(&att, source).unwrap().unwrap();
                assert_eq!(multi, single, "{h:?} normal {normal:?}");
                let (x0, x1) = (multi[0].0.min(multi[1].0), multi[0].0.max(multi[1].0));
                assert!((x1 - x0 - 37.).abs() < 1e-9, "{h:?}: spans {x0}..{x1}");
            }
        }
    }

    #[test]
    fn dimension_graphics_past_the_child_limit_cannot_certify_an_extent() {
        let handles: Vec<Handle> = (1..=MAX_DIMENSION_GRAPHICS_CHILDREN as u64 + 1).map(Handle::new).collect();
        let at_limit = checked_dimension_children(&handles[..MAX_DIMENSION_GRAPHICS_CHILDREN])
            .expect("the limit itself is accepted");
        assert_eq!(at_limit.len(), MAX_DIMENSION_GRAPHICS_CHILDREN);
        assert!(checked_dimension_children(&[]).expect("no children").is_empty());
        let error = checked_dimension_children(&handles).expect_err("one child past the limit");
        assert_eq!(error.code(), crate::error_classify::CadErrorCode::ResourceLimit, "{error}");
        assert!(error.to_string().contains("DIMENSION"), "{error}");
    }

    #[test]
    fn block_cache_drops_a_run_limited_definition_and_its_ancestors_only() {
        use crate::mtext_layout::MAX_RUNS;
        let mut doc = CadDocument::new();
        let add_block = |doc: &mut CadDocument, name: &str, children: Vec<EntityType>| {
            let mut br = BlockRecord::new(name);
            for child in children {
                br.entity_handles.push(doc.add_entity(child).expect("add child"));
            }
            doc.block_records.add(br).expect("add block record");
        };
        let line = EntityType::Line(Line::from_coords(10.0, 20.0, 0.0, 30.0, 40.0, 0.0));
        add_block(&mut doc, "GOOD", vec![line.clone()]);
        add_block(&mut doc, "AT_LIMIT", vec![EntityType::MText(Box::new(styled_runs(MAX_RUNS)))]);
        add_block(&mut doc, "BAD", vec![line, EntityType::MText(Box::new(styled_runs(MAX_RUNS + 1)))]);
        let insert = acadrust::entities::Insert::new("BAD", Vector3::new(100.0, 0.0, 0.0));
        add_block(&mut doc, "OUTER", vec![EntityType::Insert(Box::new(insert))]);

        let layer_states = build_layer_states(&doc);
        let boxes = compute_block_bboxes(&doc, &layer_states);
        assert_eq!(boxes.get("GOOD").copied(), Some((10.0, 20.0, 30.0, 40.0)));
        assert!(boxes.contains_key("AT_LIMIT"), "{boxes:?}");
        // Neither the partial definition nor a block placing it may publish the LINE-only prefix.
        assert!(!boxes.contains_key("BAD"), "{boxes:?}");
        assert!(!boxes.contains_key("OUTER"), "{boxes:?}");
    }

    #[test]
    fn resolve_active_layout_aliases_page_1_only_for_multipage_pdf_layout_sets() {
        let mut pdf_doc = CadDocument::new();
        pdf_doc
            .add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0)))
            .unwrap();
        pdf_doc.add_layout("Page 2").unwrap();
        let (raw, _, _, _, _) =
            resolve_active_layout_with_reason(&pdf_doc, "Page 1", &HashMap::new())
                .expect("Page 1 aliases Model when Page 2 exists");
        assert!(raw.eq_ignore_ascii_case("Model"));

        let mut dwg_doc = CadDocument::new();
        dwg_doc
            .add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0)))
            .unwrap();
        assert!(
            resolve_active_layout_with_reason(&dwg_doc, "Page 1", &HashMap::new()).is_err(),
            "ordinary drawing without Page 2 must not silently alias Page 1"
        );
    }

    fn layout_block_record(doc: &CadDocument, layout_h: Handle) -> Handle {
        match doc.objects.get(&layout_h) {
            Some(acadrust::objects::ObjectType::Layout(l)) => l.block_record,
            _ => panic!("missing layout object for {layout_h:?}"),
        }
    }

    #[test]
    fn paperspace_named_auto_resolves_only_via_exact_raw_without_breaking_selector() {
        let mut doc = CadDocument::new();
        doc.header.show_model_space = true;
        let model_line = Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
        doc.add_entity(EntityType::Line(model_line)).unwrap();
        let auto_layout_h = doc.add_layout("auto").unwrap();
        let auto_br = layout_block_record(&doc, auto_layout_h);
        let paper_line = Line::from_coords(100.0, 0.0, 0.0, 120.0, 0.0, 0.0);
        doc.add_entity_to_layout(EntityType::Line(paper_line), "auto")
            .unwrap();
        let ls = HashMap::new();

        // Selector syntax keeps auto-selection semantics (#1551).
        let (sel_raw, _, _, _, sel_reason) =
            resolve_active_layout_with_reason(&doc, "auto", &ls).expect("auto selector");
        assert!(sel_raw.eq_ignore_ascii_case("Model"), "{sel_raw}");
        assert_eq!(sel_reason, "tilemode_1_model");

        // Exact raw lookup hits the literal `auto` paper tab (#1551).
        let (exact_raw, exact_h, _, _, exact_reason) =
            resolve_layout_with_selector(&doc, LayoutSelector::ExactRaw("auto"), &ls)
                .expect("exact raw auto");
        assert_eq!(exact_raw, "auto");
        assert_eq!(exact_h, auto_br);
        assert_eq!(exact_reason, "explicit_arg");
    }

    #[test]
    fn explicit_raw_layout_name_beats_earlier_decoded_display_name() {
        let mut doc = CadDocument::new();
        let model_line = Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
        doc.add_entity(EntityType::Line(model_line)).unwrap();
        // `Tab%%065` decodes to `TabA` and appears before the literal `TabA` tab (#1568).
        let first_h = doc.add_layout("Tab%%065").unwrap();
        let first_br = layout_block_record(&doc, first_h);
        let second_h = doc.add_layout("TabA").unwrap();
        let second_br = layout_block_record(&doc, second_h);
        let ls = HashMap::new();

        let (raw_second, h_second, _, _, _) =
            resolve_active_layout_with_reason(&doc, "TabA", &ls).expect("raw TabA");
        assert_eq!(raw_second, "TabA");
        assert_eq!(h_second, second_br);

        let (raw_first, h_first, _, _, _) =
            resolve_active_layout_with_reason(&doc, "Tab%%065", &ls).expect("raw Tab%%065");
        assert_eq!(raw_first, "Tab%%065");
        assert_eq!(h_first, first_br);
    }

    #[test]
    fn ambiguous_decoded_layout_name_returns_explicit_error() {
        let mut doc = CadDocument::new();
        // Both `%%65` and `%%065` are valid 1-3 digit AutoCAD decimal escapes for `'A'`.
        doc.add_layout("Sheet%%65").unwrap();
        doc.add_layout("Sheet%%065").unwrap();
        let err = resolve_active_layout_with_reason(&doc, "SheetA", &HashMap::new())
            .err()
            .expect("ambiguous decoded name must fail loudly");
        assert!(err.contains("ambiguous"), "{err}");
    }
}

#[cfg(test)]
mod bbox_dict_contract_tests {
    //! #889: the published bbox keeps each axis' own precision, contains the exact box, and
    //! derives width/height from the published bounds.
    use super::{round_bbox4_like_inspect, BBoxDict};

    fn exact(b: &BBoxDict) -> [f64; 6] {
        [b.xmin, b.ymin, b.xmax, b.ymax, b.width, b.height]
    }

    fn assert_contains(raw: [f64; 4], b: &BBoxDict) {
        assert!(
            b.xmin <= raw[0] && b.ymin <= raw[1] && b.xmax >= raw[2] && b.ymax >= raw[3],
            "published {:?} must contain exact {raw:?}",
            exact(b)
        );
    }

    #[test]
    fn thin_ellipse_keeps_minor_axis_889() {
        let b = BBoxDict::from_bounds(-100.0, -0.001, 100.0, 0.001);
        assert_eq!(exact(&b), [-100.0, -0.001, 100.0, 0.001, 200.0, 0.002]);
        assert_eq!(
            round_bbox4_like_inspect([-100.0, -0.001, 100.0, 0.001]),
            [-100.0, -0.001, 100.0, 0.001],
            "render/pdf/svg metadata share the inspect contract"
        );
    }

    #[test]
    fn swapped_axes_are_symmetric_889() {
        let b = BBoxDict::from_bounds(-0.001, -100.0, 0.001, 100.0);
        assert_eq!(exact(&b), [-0.001, -100.0, 0.001, 100.0, 0.002, 200.0]);
    }

    #[test]
    fn translated_narrow_boxes_never_collapse_889() {
        // Narrow rectangle far from the origin, both orientations, plus an ellipse-like box
        // whose extremes are irrational.
        let r = (2.0_f64).sqrt() * 1e-3;
        let cases = [
            [5000.0, 7000.0, 5000.0004, 7300.0],
            [7000.0, 5000.0, 7300.0, 5000.0004],
            [123.456 - 50.0, 987.654 - r, 123.456 + 50.0, 987.654 + r],
            [987.654 - r, 123.456 - 50.0, 987.654 + r, 123.456 + 50.0],
        ];
        for raw in cases {
            let b = BBoxDict::from_bounds(raw[0], raw[1], raw[2], raw[3]);
            assert_contains(raw, &b);
            assert!(b.width > 0.0 && b.height > 0.0, "{raw:?} -> {:?}", exact(&b));
            // The published extent stays within one grid step per side of the exact extent.
            for (got, want) in [(b.width, raw[2] - raw[0]), (b.height, raw[3] - raw[1])] {
                assert!(got >= want && got <= want * 2.0 + 2e-6, "{raw:?} -> {:?}", exact(&b));
            }
        }
    }

    #[test]
    fn outward_rounding_contains_and_extents_match_bounds() {
        // Deterministic LCG sweep over magnitudes from 1e-4 to 1e6.
        let mut state: u64 = 0x2545_F491_4F6C_DD1D;
        let mut next = || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 11) as f64 / (1_u64 << 53) as f64
        };
        for _ in 0..2_000 {
            let cx = (next() - 0.5) * 2e6;
            let cy = (next() - 0.5) * 2e6;
            let w = 10_f64.powf(next() * 10.0 - 4.0);
            let h = 10_f64.powf(next() * 10.0 - 4.0);
            let raw = [cx - w, cy - h, cx + w, cy + h];
            let b = BBoxDict::from_bounds(raw[0], raw[1], raw[2], raw[3]);
            assert_contains(raw, &b);
            assert!(b.width > 0.0 && b.height > 0.0, "{raw:?} -> {:?}", exact(&b));
            // Re-publishing a published box is a fixed point (inspect -> render -> pdf).
            let again = BBoxDict::from_bounds(b.xmin, b.ymin, b.xmax, b.ymax);
            assert_eq!(exact(&again)[..4], exact(&b)[..4], "{raw:?}");
        }
    }

    #[test]
    fn grid_values_are_not_inflated() {
        let text = BBoxDict::from_bounds(20.0, 0.0, 24.245, 595.75);
        assert_eq!(text.width, 4.245);
        assert_eq!(text.xmin + text.width, text.xmax);
        // Control group: ordinary sheet sizes and decimal inputs keep their exact decimals;
        // `297.1 * 100` is 29710.000000000004 in f64 and must not become 297.11.
        let b = BBoxDict::from_bounds(0.0, 0.0, 420.0, 297.1);
        assert_eq!(exact(&b), [0.0, 0.0, 420.0, 297.1, 420.0, 297.1]);
        let b = BBoxDict::from_bounds(0.0, 0.0, 841.0, 594.0);
        assert_eq!(exact(&b), [0.0, 0.0, 841.0, 594.0, 841.0, 594.0]);
        let b = BBoxDict::from_bounds(0.1 + 0.2, 0.0, 1000.0, 10.0);
        assert_eq!(b.xmin, 0.3, "0.3 <= 0.30000000000000004 already lies outward");
    }

    #[test]
    fn transform_noise_does_not_add_a_grid_step_895() {
        // #895 CI: a MULTILEADER inside a block inserted at 270 deg. `cos(270 deg)` is not 0,
        // so the block corner at x = 102.5 arrives one ulp above it and used to publish 102.51.
        let (s, c) = 270_f64.to_radians().sin_cos();
        let rotated = 70.0 + c * -40.0 - s * 32.5;
        assert!((rotated - 102.5).abs() < 1e-12, "the input really is 102.5 plus noise: {rotated}");
        for raw in [
            [70.0, 21.3, rotated, 90.0],
            [70_f64.next_down(), 21.3_f64.next_down(), 102.5_f64.next_up(), 90_f64.next_up()],
            [0.0, 0.0, 0.1 + 0.2, 10.0],
            [-100.0, (-0.001_f64).next_down(), 100.0, 0.001_f64.next_up()],
        ] {
            let [x0, y0, x1, y1] = raw;
            let b = BBoxDict::from_bounds(x0, y0, x1, y1);
            assert_contains(raw, &b);
            assert_eq!(exact(&b), [x0, y0, x1, y1, x1 - x0, y1 - y0]);
        }
    }

    #[test]
    fn real_geometry_past_a_grid_value_still_rounds_outward_895() {
        // Control group: geometry that genuinely crosses a grid value by more than noise must
        // still widen the box, or `measure --bbox` would clip it (#889 stays fixed).
        let raw = [70.0 - 1e-6, 21.3 - 1e-6, 102.5 + 1e-6, 90.0 + 1e-6];
        let b = BBoxDict::from_bounds(raw[0], raw[1], raw[2], raw[3]);
        assert_contains(raw, &b);
        assert_eq!(exact(&b)[..4], [69.99, 21.29, 102.51, 90.01]);
        // A non-adjacent value still rounds outward at six decimals.
        let raw = [-100.0, -0.001 - 1e-9, 100.0, 0.001 + 1e-9];
        let b = BBoxDict::from_bounds(raw[0], raw[1], raw[2], raw[3]);
        assert_contains(raw, &b);
        assert_eq!([b.ymin, b.ymax], [-0.001001, 0.001001]);
    }

    #[test]
    fn large_extents_keep_two_decimals_and_round_outward() {
        let b = BBoxDict::from_bounds(-95.536_02, -1.414_21, 100.0, 3.141_59);
        assert_eq!(exact(&b), [-95.54, -1.415, 100.0, 3.142, 100.0 + 95.54, 3.142 + 1.415]);
    }

    #[test]
    fn degenerate_axis_and_signed_zero() {
        let b = BBoxDict::from_bounds(12_345.678, 0.0, 12_345.678, 1.0);
        assert_eq!(exact(&b), [12_345.678, 0.0, 12_345.678, 1.0, 0.0, 1.0]);
        let b = BBoxDict::from_bounds(-0.0, -0.0, 10.0, 10.0);
        assert_eq!(b.xmin.to_bits(), 0.0_f64.to_bits(), "no signed zero in JSON");
        assert_eq!(b.ymin.to_bits(), 0.0_f64.to_bits(), "no signed zero in JSON");
    }
}

#[cfg(test)]
mod attrib_fit_tests {
    //! #1165: Aligned/Fit ATTRIBs start at the insertion point and span to the alignment point,
    //! exactly like TEXT, instead of growing an estimated width past the alignment point.
    use super::*;
    use acadrust::entities::{
        AttributeEntity, HorizontalAlignment as H, Text, TextHorizontalAlignment as TH,
    };
    use acadrust::types::Vector3;

    fn x_range(c: [(f64, f64); 4]) -> (f64, f64) {
        c.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), &(x, _)| (lo.min(x), hi.max(x)))
    }

    fn close(a: (f64, f64), b: (f64, f64)) -> bool {
        (a.0 - b.0).abs() < 1e-9 && (a.1 - b.1).abs() < 1e-9
    }

    fn attrib(h: H, ins: Vector3, ap: Vector3, nz: f64) -> AttributeEntity {
        let mut att = AttributeEntity::default();
        att.value = "ABC".to_string();
        att.height = 2.5;
        att.width_factor = 1.0;
        att.horizontal_alignment = h;
        att.insertion_point = ins;
        att.alignment_point = ap;
        att.normal = Vector3::new(0.0, 0.0, nz);
        att
    }

    #[test]
    fn aligned_and_fit_box_matches_text_and_spans_the_baseline() {
        let decode = crate::decode_ctx::DocDecodeCtx::default_western();
        let (p0, p1) = (Vector3::new(0.0, 0.0, 0.0), Vector3::new(100.0, 0.0, 0.0));
        for (h, th) in [(H::Fit, TH::Fit), (H::Aligned, TH::Aligned)] {
            for nz in [1.0, -1.0] {
                let att = attrib(h, p0, p1, nz);
                let mut t = Text::new();
                t.value = att.value.clone();
                t.height = att.height;
                t.width_factor = 1.0;
                t.horizontal_alignment = th;
                t.insertion_point = p0;
                t.alignment_point = Some(p1);
                t.normal = att.normal;
                let a = attrib_visual_corners_2d(&att, &decode).expect("attrib box");
                let b = text_visual_corners_2d(&t, &decode).expect("text box");
                for (pa, pb) in a.iter().zip(b.iter()) {
                    assert!(close(*pa, *pb), "nz={nz}: ATTRIB {a:?} != TEXT {b:?}");
                }
                assert!(close(attrib_anchor_xy(&att), crate::text_decode::text_anchor_ocs(&t)));
                let span = x_range(a);
                assert!(((span.1 - span.0) - 100.0).abs() < 1e-9, "nz={nz}: {span:?}");
                assert!(close(attrib_anchor_xy(&att), (0.0, 0.0)));
                // -Z mirrors the OCS X axis, so the baseline runs to -100 (#1086 convention).
                let want = if nz > 0.0 { (0.0, 100.0) } else { (-100.0, 0.0) };
                assert!(close(span, want), "nz={nz}: {span:?}");
            }
        }
    }

    #[test]
    fn unset_or_degenerate_span_falls_back_to_the_estimate_at_the_insertion_point() {
        let decode = crate::decode_ctx::DocDecodeCtx::default_western();
        let ins = Vector3::new(10.0, 5.0, 0.0);
        for ap in [Vector3::new(0.0, 0.0, 0.0), ins] {
            let att = attrib(H::Fit, ins, ap, 1.0);
            assert_eq!(attrib_fit_span(att.horizontal_alignment, ins, ap), Some(0.0));
            assert!(close(attrib_anchor_xy(&att), (10.0, 5.0)));
            let (x0, x1) = x_range(attrib_visual_corners_2d(&att, &decode).expect("box"));
            assert!((x0 - 10.0).abs() < 1e-9 && x1 > x0 && x1 - x0 < 100.0, "{x0} {x1}");
        }
        // Both points at the origin is a real (zero) span, not an unset point.
        let o = Vector3::new(0.0, 0.0, 0.0);
        assert_eq!(attrib_fit_span(H::Aligned, o, o), Some(0.0));
    }

    #[test]
    fn an_explicit_origin_alignment_point_is_the_anchor_1233() {
        use acadrust::entities::VerticalAlignment as V;
        let decode = crate::decode_ctx::DocDecodeCtx::default_western();
        let (ins, o) = (Vector3::new(-1000.0, 0.0, 0.0), Vector3::new(0.0, 0.0, 0.0));
        for nz in [1.0, -1.0] {
            for (h, v) in [(H::Center, V::Baseline), (H::Right, V::Baseline), (H::Middle, V::Middle), (H::Left, V::Top)] {
                let mut att = attrib(h, ins, o, nz);
                att.vertical_alignment = v;
                assert_eq!(attribute_anchor_ocs_point(h, v, ins, o), o, "{h:?}/{v:?}");
                assert!(close(attrib_anchor_xy(&att), (0.0, 0.0)), "nz={nz} {h:?}/{v:?}");
                let (x0, x1) = x_range(attrib_visual_corners_2d(&att, &decode).expect("box"));
                assert!(x0 <= 1e-9 && x1 >= -1e-9 && x1 - x0 < 100.0, "nz={nz} {h:?}: {x0} {x1}");
            }
        }
        // Left/baseline has no alignment point, and a non-finite one (in x, y, or z) has no defined anchor.
        assert_eq!(attribute_anchor_ocs_point(H::Left, V::Baseline, ins, o), ins);
        for bad in [
            Vector3::new(f64::NAN, 0.0, 0.0),
            Vector3::new(0.0, 0.0, f64::NAN),
        ] {
            assert_eq!(attribute_anchor_ocs_point(H::Center, V::Baseline, ins, bad), ins, "{bad:?}");
        }
        let mut tilted = attrib(H::Center, ins, Vector3::new(0.0, 0.0, f64::NAN), 1.0);
        tilted.normal = Vector3::new(0.0, 1.0, 0.0);
        assert_eq!(
            attrib_anchor_xy(&tilted),
            cad_kernel::transform::ocs_to_wcs_2d(tilted.normal, ins.x, ins.y, ins.z)
        );
        // Aligned/Fit keep starting at the insertion point (#1165).
        assert_eq!(attribute_anchor_ocs_point(H::Fit, V::Baseline, ins, o), ins);
        assert_eq!(attribute_anchor_ocs_point(H::Aligned, V::Baseline, ins, o), ins);
    }

    #[test]
    fn left_center_and_right_keep_their_anchors() {
        let decode = crate::decode_ctx::DocDecodeCtx::default_western();
        let (ins, ap) = (Vector3::new(0.0, 0.0, 0.0), Vector3::new(100.0, 0.0, 0.0));
        for h in [H::Left, H::Center, H::Right, H::Middle] {
            assert_eq!(attrib_fit_span(h, ins, ap), None);
        }
        let left = attrib(H::Left, ins, ap, 1.0);
        assert!(close(attrib_anchor_xy(&left), (0.0, 0.0)));
        let (l0, _) = x_range(attrib_visual_corners_2d(&left, &decode).expect("left"));
        assert!(l0.abs() < 1e-9);
        let center = attrib(H::Center, ins, ap, 1.0);
        assert!(close(attrib_anchor_xy(&center), (100.0, 0.0)));
        let (c0, c1) = x_range(attrib_visual_corners_2d(&center, &decode).expect("center"));
        assert!(((c0 + c1) / 2.0 - 100.0).abs() < 1e-9 && c1 - c0 < 100.0);
        let right = attrib(H::Right, ins, ap, 1.0);
        let (_, r1) = x_range(attrib_visual_corners_2d(&right, &decode).expect("right"));
        assert!((r1 - 100.0).abs() < 1e-9);
    }

    #[test]
    fn middle_centers_the_height_but_center_keeps_the_baseline() {
        let decode = crate::decode_ctx::DocDecodeCtx::default_western();
        let ins = Vector3::new(10.0, 5.0, 0.0);
        let ap = Vector3::new(3000.0, 1000.0, 0.0);
        for (align, expected) in [(H::Middle, (950.0, 1050.0)), (H::Center, (1000.0, 1100.0))] {
            let mut att = attrib(align, ins, ap, 1.0);
            att.height = 100.0;
            let [(_, bottom), _, (_, top), _] = attrib_visual_corners_2d(&att, &decode).expect("box");
            assert!(close((bottom, top), expected), "{align:?}: {bottom}..{top}");
        }
    }

    #[test]
    fn every_alignment_matches_text_under_a_mirrored_ocs() {
        let decode = crate::decode_ctx::DocDecodeCtx::default_western();
        let (ins, ap) = (Vector3::new(10.0, 5.0, 0.0), Vector3::new(40.0, 5.0, 0.0));
        let pairs = [
            (H::Left, TH::Left),
            (H::Center, TH::Center),
            (H::Middle, TH::Middle),
            (H::Right, TH::Right),
            (H::Fit, TH::Fit),
            (H::Aligned, TH::Aligned),
        ];
        let turn = std::f64::consts::FRAC_PI_3;
        for (i, (h, th)) in pairs.into_iter().enumerate() {
            for (nz, rotation) in [(1.0, 0.0), (-1.0, 0.0), (1.0, turn), (-1.0, turn)] {
                let mut att = attrib(h, ins, ap, nz);
                att.rotation = rotation;
                let mut t = Text::new();
                t.rotation = rotation;
                t.value = att.value.clone();
                t.height = att.height;
                t.width_factor = 1.0;
                t.horizontal_alignment = th;
                t.insertion_point = ins;
                t.alignment_point = Some(ap);
                t.normal = att.normal;
                let a = attrib_visual_corners_2d(&att, &decode).expect("attrib box");
                let b = text_visual_corners_2d(&t, &decode).expect("text box");
                for (pa, pb) in a.iter().zip(b.iter()) {
                    assert!(close(*pa, *pb), "pair {i} nz={nz}: ATTRIB {a:?} != TEXT {b:?}");
                }
            }
        }
    }
}
