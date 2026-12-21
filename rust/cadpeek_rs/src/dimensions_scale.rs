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
    transform,
};

use crate::{
    build_layer_states, check_block_expand, detect_declared_unit_vote_from_texts,
    ensure_domain_hooks_registered, parse_dimpost_unit_to_m, BlockExpandGuard, DeclaredUnitVote,
    LayerState, BUILD_GIT_HEAD, BUILD_ID, BUILD_SRC_HASH, CORE_VERSION, MAX_BLOCK_DEPTH,
};
use crate::text_decode::*;
use crate::doc_loader::*;
use crate::geometry_core::*;
use crate::inspect_engine::*;
use crate::titleblock_tables::*;
use crate::measure_search::*;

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

/// Single source of truth for DIMENSION measurement, DIMLFAC/DIMPOST/DIMLUNIT style overrides,
/// and rendered display text across `inspect`, `query`, `audit`, `diff`, and `render`.
#[derive(Clone, Debug)]
pub(crate) struct EffectiveDim {
    pub measured_cad: f64,
    pub dimlfac_eff: f64,
    pub dimpost_eff: String,
    pub dimpost_from_header: bool,
    pub shown_numeric: f64,
    pub shown_text: String,
    pub blk_shown: String,
    pub override_raw: String,
    pub override_clean: String,
    pub angular: bool,
    pub is_explicit_override: bool,
}

pub(crate) fn resolve_dim_style_overrides(
    doc: &CadDocument,
    d: &acadrust::entities::Dimension,
) -> (Option<f64>, String, i16) {
    cad_kernel::entity_geom::dimension::resolve_dim_style_overrides(doc, d)
}

pub(crate) fn resolve_dim_style_overrides_with_source(
    doc: &CadDocument,
    d: &acadrust::entities::Dimension,
) -> (Option<f64>, String, i16, bool) {
    cad_kernel::entity_geom::dimension::resolve_dim_style_overrides_with_source(doc, d)
}

#[allow(dead_code)]
pub(crate) fn resolve_dimlfac_rs(doc: &CadDocument, d: &acadrust::entities::Dimension) -> Option<f64> {
    cad_kernel::entity_geom::dimension::resolve_dimlfac(doc, d)
}

/// Extract raw finite CAD measurement from a [`acadrust::entities::Dimension`], returning
/// `f64::NAN` ("empty measurement") when defpoints are non-finite or when DXF group 42 carries
/// AutoCAD's negative unmeasured sentinel (`actual_measurement < 0.0`) with zero defpoint span.
fn raw_dimension_measurement(d: &acadrust::entities::Dimension) -> f64 {
    use acadrust::entities::Dimension;
    let base = d.base();
    if !base.actual_measurement.is_finite() {
        return f64::NAN;
    }
    if let Dimension::Linear(dl) = d {
        if !(dl.first_point.x.is_finite()
            && dl.first_point.y.is_finite()
            && dl.first_point.z.is_finite()
            && dl.second_point.x.is_finite()
            && dl.second_point.y.is_finite()
            && dl.second_point.z.is_finite()
            && dl.rotation.is_finite())
        {
            return f64::NAN;
        }
    }
    let m = d.measurement();
    if !m.is_finite() || (base.actual_measurement < 0.0 && m == 0.0) {
        f64::NAN
    } else {
        m
    }
}

/// Canonical numeric formatter for dimension measurements (`#48`):
/// rounds to 4 decimal places with trailing-zero / decimal-point stripping, snaps near-integers,
/// normalizes `-0`, and returns `""` for non-finite (empty) measurements.
pub(crate) fn format_dimension_number(value: f64) -> String {
    if !value.is_finite() {
        return String::new();
    }
    let r = (value * 10_000.0).round() / 10_000.0;
    let r = if r.abs() < 1e-12 { 0.0 } else { r };
    if (r - r.round()).abs() < 1e-9 && r.abs() < 1e15 {
        format!("{}", r.round() as i64)
    } else {
        let s = format!("{:.4}", r);
        let trimmed = s.trim_end_matches('0').trim_end_matches('.');
        if trimmed == "-0" || trimmed.is_empty() {
            "0".to_string()
        } else {
            trimmed.to_string()
        }
    }
}

/// Canonical `<>` placeholder and `DIMPOST` interpolation (`#48`).
///
/// Empty/non-finite measurements produce `""` for `base_num` and replace every `<>` token with
/// `""` (never leaving literal `"<>"` or `"NaN"` in output).
pub(crate) fn resolve_dimension_override_text(
    override_clean: &str,
    shown_numeric: f64,
    dimpost_eff: &str,
) -> String {
    let base_num = format_dimension_number(shown_numeric);
    let post_clean = dimpost_eff.trim();
    let with_post = if !post_clean.is_empty() && post_clean != "." && !base_num.is_empty() {
        if post_clean.contains("<>") {
            post_clean.replace("<>", &base_num)
        } else {
            format!("{base_num}{post_clean}")
        }
    } else {
        base_num
    };
    if override_clean.is_empty() {
        with_post
    } else if override_clean.contains("<>") {
        override_clean.replace("<>", &with_post)
    } else {
        override_clean.to_string()
    }
}

/// Single canonical dimension display-text resolver (`#48`):
/// owns measurement computation × `insert_scale` × linear `DIMLFAC` (angular dimensions never
/// multiply linear `DIMLFAC`), precision/rounding, `DIMPOST`, and `<>` substitution including
/// empty-measurement `""` semantics.
#[cfg(test)]
pub(crate) fn resolve_dimension_text(
    doc: &CadDocument,
    d: &acadrust::entities::Dimension,
    insert_scale: f64,
) -> String {
    effective_dim(doc, d, insert_scale).shown_text
}

pub(crate) fn effective_dim(
    doc: &CadDocument,
    d: &acadrust::entities::Dimension,
    insert_scale: f64,
) -> EffectiveDim {
    let base = d.base();
    let angular = base.is_angular();
    let sc = insert_scale.abs().max(1e-12);
    // Note: acadrust `Dimension::measurement()` ALREADY returns degrees for angular dimensions.
    let raw_meas = raw_dimension_measurement(d);
    let measured_cad = if angular {
        raw_meas
    } else if raw_meas.is_finite() {
        raw_meas * sc
    } else {
        raw_meas
    };

    let (dimlfac_opt, dimpost_eff, _dimlunit_eff, dimpost_from_header) =
        resolve_dim_style_overrides_with_source(doc, d);
    let dimlfac_eff = if angular {
        1.0
    } else {
        dimlfac_opt.unwrap_or(1.0)
    };
    let shown_numeric = if angular {
        measured_cad
    } else {
        measured_cad * dimlfac_eff
    };

    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
    let override_raw = decode_ctx.decode_text(&base.text, "").trim().to_string();
    let override_clean = decode_ctx.strip_mtext(&base.text, "").trim().to_string();
    let has_assoc = override_raw.contains("<>") || override_clean.contains("<>");
    let is_explicit_override = !override_clean.is_empty() && !has_assoc;

    let mut blk_shown = String::new();
    let bname = base.block_name.trim();
    if !bname.is_empty() {
        if let Some(dbr) = cad_kernel::resolve_block_record(doc, bname) {
            for &dh in &dbr.entity_handles {
                if let Some(de) = doc.get_entity(dh) {
                    match de {
                        EntityType::MText(m) => {
                            let s = decode_ctx.strip_mtext(&m.value, "");
                            if !s.is_empty() {
                                blk_shown = s;
                                break;
                            }
                        }
                        EntityType::Text(t) => {
                            let s = decode_ctx.decode_text(&t.value, "").trim().to_string();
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

    let formatted_from_formula =
        resolve_dimension_override_text(&override_clean, shown_numeric, &dimpost_eff);

    let shown_text = if is_explicit_override {
        override_clean.clone()
    } else if !blk_shown.is_empty() && !blk_shown.contains("<>") {
        blk_shown.clone()
    } else if blk_shown.contains("<>") {
        resolve_dimension_override_text(&blk_shown, shown_numeric, &dimpost_eff)
    } else {
        formatted_from_formula
    };

    EffectiveDim {
        measured_cad,
        dimlfac_eff,
        dimpost_eff,
        dimpost_from_header,
        shown_numeric,
        shown_text,
        blk_shown,
        override_raw,
        override_clean,
        angular,
        is_explicit_override,
    }
}

/// Round a floating-point output metric to 12 significant digits (scale-invariant,
/// preserving micro/meter-scale precision such as `0.00010016` instead of truncating via `r3()`).
#[inline]
pub(crate) fn round_sig12(v: f64) -> f64 {
    cad_kernel::ScaleContext::round_sig12(v)
}

/// Parse an explicit physical length string that MUST carry an explicit unit suffix
/// (`10'-0"`, `1/2"`, `2000mm`, `12.5m`, `50cm`) into `(numeric_value, meters_per_unit)`.
/// Never guesses from unitless text or "first positive number" (eliminating `2X <>` bugs).
pub(crate) fn parse_explicit_dim_value_and_unit_m(raw: &str) -> Option<(f64, f64)> {
    let mut s = raw.trim();
    if s.is_empty() || s.contains('°') || s.to_ascii_lowercase().contains("%%d") {
        return None;
    }
    // Strip optional parametric constraint prefix (`bldDEPTH=50'-0"`)
    if let Some((lhs, rhs)) = s.split_once('=') {
        let lhs_t = lhs.trim();
        if !lhs_t.is_empty()
            && lhs_t
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ' '))
            && lhs_t.chars().any(|c| c.is_ascii_alphabetic())
        {
            s = rhs.trim();
        }
    }
    // 1. Imperial feet/inches (`10'-0"`, `10'-6"`, `1/2"`, `6"`)
    if let Some(inches) = crate::cad_protocol::parse_imperial_feet_inches_to_inches(s) {
        if inches.is_finite() && inches > 0.0 {
            return Some((inches, 0.0254));
        }
    }
    // 2. Metric length with explicit unit suffix (`2000mm`, `50cm`, `12.5m`, `1.2km`)
    if let Some(mm) = crate::cad_protocol::parse_metric_length_to_mm(s) {
        if mm.is_finite() && mm > 0.0 {
            return Some((mm, 0.001));
        }
    }
    None
}


/// Check whether a non-unity `DIMLFAC` matches a standard unit-conversion multiplier
/// (`10^k`, `25.4^{±1}`, `304.8^{±1}`, `12^{±1}`, `2.54^{±1}`), which is physically ambiguous
/// between drawing scale and display-unit conversion unless corroborated by independent evidence.
pub(crate) fn is_standard_unit_conversion_factor(f: f64) -> bool {
    if !f.is_finite() || f <= 0.0 || (f - 1.0).abs() <= 1e-3 {
        return false;
    }
    const FACTORS: &[f64] = &[
        1e-6,
        1e-3,
        1e-2,
        1e-1,
        10.0,
        100.0,
        1000.0,
        1e6,
        12.0,
        1.0 / 12.0,
        25.4,
        1.0 / 25.4,
        2.54,
        1.0 / 2.54,
        0.0254,
        1.0 / 0.0254,
        304.8,
        1.0 / 304.8,
        0.3048,
        1.0 / 0.3048,
    ];
    FACTORS
        .iter()
        .any(|&cand| (f - cand).abs() / cand <= 1e-3)
}

/// Protocol-derived dimension scale sample for dimensional-homogeneity `m_per_cad` resolution.
#[derive(Clone, Debug)]
pub struct DimScaleSample {
    pub bbox: [f64; 4],
    pub dimlfac: f64,
    pub dimpost_unit_to_m: Option<f64>,
    pub explicit_m_per_cad: Option<f64>,
}

pub(crate) fn extract_dim_scale_sample(
    doc: &CadDocument,
    d: &acadrust::entities::Dimension,
    bbox: [f64; 4],
    scale_est: f64,
) -> Option<DimScaleSample> {
    let eff = effective_dim(doc, d, scale_est);
    if eff.angular || !eff.measured_cad.is_finite() || eff.measured_cad.abs() <= 1e-12 {
        return None;
    }
    let meas = eff.measured_cad.abs();
    let dimpost_unit_to_m = if eff.dimpost_from_header {
        None
    } else {
        parse_dimpost_unit_to_m(&eff.dimpost_eff)
    };
    if eff.is_explicit_override {
        // Explicit full-string override (no `<>`): only accept if it specifies BOTH value & explicit unit.
        let (val, u_m) = parse_explicit_dim_value_and_unit_m(&eff.override_clean)?;
        let em = (val * u_m) / meas;
        return (em.is_finite() && em > 1e-9 && em < 1e6).then_some(DimScaleSample {
            bbox,
            dimlfac: eff.dimlfac_eff,
            dimpost_unit_to_m,
            explicit_m_per_cad: Some(em),
        });
    }
    // Standard associative dimension (empty or contains `<>`): read protocol `DIMLFAC` directly,
    // NEVER reverse-engineer ratios from "first positive number" in text like `2X <>`.
    // Only treat `*D` block text as independent explicit-unit evidence when it was NOT simply
    // rendered from `DIMPOST` itself (otherwise `DIMPOST` would self-corroborate to `confidence="high"`).
    let explicit_m_per_cad = (dimpost_unit_to_m.is_none() && !eff.blk_shown.is_empty())
        .then(|| parse_explicit_dim_value_and_unit_m(&eff.blk_shown))
        .flatten()
        .map(|(val, u_m)| (val * u_m) / meas)
        .filter(|&em| em.is_finite() && em > 1e-9 && em < 1e6);
    if !eff.dimlfac_eff.is_finite() || eff.dimlfac_eff <= 1e-6 || eff.dimlfac_eff >= 1e7 {
        return None;
    }
    Some(DimScaleSample {
        bbox,
        dimlfac: eff.dimlfac_eff,
        dimpost_unit_to_m,
        explicit_m_per_cad,
    })
}

#[allow(dead_code)]
pub(crate) fn dim_calibration_ratio(
    doc: &CadDocument,
    d: &acadrust::entities::Dimension,
    scale_est: f64,
) -> Option<f64> {
    extract_dim_scale_sample(doc, d, [0.0; 4], scale_est).map(|s| s.dimlfac)
}

pub(crate) fn build_dim_item_rs(
    doc: &CadDocument,
    d: &acadrust::entities::Dimension,
    parent_mat: cad_kernel::KernelMat2D,
    sc: f64,
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
    ly: String,
    aci: u16,
    handle: Option<String>,
) -> Option<DimItem> {
    let eff = effective_dim(doc, d, sc);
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
            let pts: Vec<[f64; 2]> = p2
                .vertices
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
    let (sw, sh) = bbox.map(|b| (b.width, b.height)).unwrap_or((1.0, 1.0));
    let hs: Vec<f64> = texts.iter().map(|t| t.height.abs()).collect();
    let sctx = cad_kernel::ScaleContext::new(sw, sh, &hs, 0, None);
    let snap_tol = (sctx.sheet_diag * 0.0025)
        .max(sctx.median_text_h * 0.25)
        .max(sctx.snap_tol());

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
pub struct CalibratedScale {
    pub value: f64,
    pub n_dims: usize,
    pub spread: f64,
    pub confidence: &'static str,
}

#[derive(Serialize, Clone, Debug)]
pub struct OtherLayoutHint {
    pub name: String,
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

/// Clamp a CAD text style / entity `width_factor` into a safe positive drafting range (`#46`).
#[inline]
pub(crate) fn clamp_cad_width_factor(width_factor: f64) -> f64 {
    cad_kernel::mtext::clamp_cad_width_factor(width_factor)
}

/// Script- and glyph-class normalized em-advance for a single Unicode character (`#46`).
#[inline]
pub(crate) fn cad_char_em_advance(ch: char) -> f64 {
    cad_kernel::mtext::cad_char_em_advance(ch)
}

/// Estimate multi-line CAD text width in drawing units, optionally using a pre-measured font
/// em-advance (`font_em_advance`) when glyph metrics are available (`#46`).
pub(crate) fn estimate_cad_text_width_with_metrics(
    text: &str,
    height: f64,
    width_factor: f64,
    font_em_advance: Option<f64>,
) -> f64 {
    cad_kernel::mtext::estimate_cad_text_width_with_metrics(text, height, width_factor, font_em_advance)
}

/// Canonical 3-parameter CAD text width estimator shared across `inspect`, `scene_ir`, `render`,
/// `batch_frames`, `titleblock_tables`, `hatch_table`, `topology`, `tiles`, and domain packs (`#46`).
pub(crate) fn estimate_cad_text_width(text: &str, height: f64, width_factor: f64) -> f64 {
    estimate_cad_text_width_with_metrics(text, height, width_factor, None)
}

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

/// Only plain, unbreakable tokens may overflow a stale reference width
/// without adding lines. Keep the existing estimator for all other layouts.
fn plain_mtext_tokens(m: &acadrust::entities::MText, txt: &str) -> bool {
    m.drawing_direction == acadrust::entities::mtext::DrawingDirection::LeftToRight
        && !m.is_annotative
        && m.common.xdictionary_handle.is_none()
        && m.column_data.column_type == 0
        && txt.lines().all(|line| {
            !line.is_empty()
                && line.bytes().all(|b| b.is_ascii_graphic() && !matches!(b, b'\\' | b'{' | b'}'))
        })
        && m.value.split("\\P").eq(txt.lines())
}

pub(crate) fn mtext_entity_visual_center_wcs(
    m: &acadrust::entities::MText,
    txt: &str,
    text_styles: &HashMap<String, (f64, f64)>,
) -> (f64, f64) {
    let (base_wf, base_h) = resolve_style_wf_h(text_styles, &m.style, None, m.height, 0.78);
    let (h, eff_wf) = parse_mtext_leading_hw(&m.value, base_h, base_wf);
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
    let raw_w = estimate_cad_text_width(txt, h, eff_wf);
    let vis_w = if m.rectangle_width.is_finite() && m.rectangle_width > h * 0.5 {
        raw_w.min(m.rectangle_width)
    } else {
        raw_w
    };
    // An oversized single token (e.g. a date) does not wrap character by
    // character. Inventing rows here moves the center into another cell (#55).
    let explicit_lines = txt.lines().count().max(1);
    let n_lines = if m.rectangle_width.is_finite()
        && m.rectangle_width > h * 0.5
        && raw_w > m.rectangle_width
        && !plain_mtext_tokens(m, txt)
    {
        ((raw_w / m.rectangle_width).ceil() as usize).max(explicit_lines)
    } else {
        explicit_lines
    };
    let total_h = (n_lines as f64) * h * 1.25;
    let dx = (0.5 - align_x) * vis_w;
    let dy = (0.5 - align_y) * total_h;
    let cr = m.rotation.cos();
    let sr = m.rotation.sin();
    (
        m.insertion_point.x + dx * cr - dy * sr,
        m.insertion_point.y + dx * sr + dy * cr,
    )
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

#[derive(Serialize, Clone, Debug)]
pub struct UnitMismatchWarning {
    pub header_insunits: i16,
    pub header_unit: String,
    pub declared_unit: String,
    pub header_scale_to_m: f64,
    pub declared_scale_to_m: f64,
    pub suggested_length_scale_to_m: f64,
    pub suggested_area_scale_to_m2: f64,
    pub area_ratio_vs_header: f64,
    pub evidence: String,
    pub message: String,
}

// DeclaredUnitVote lives in `cad_kernel::format_units` (re-exported at crate root).


/// Extract an explicit drawing-level unit declaration from text notes, regardless of `$INSUNITS`.
/// Returns `(insunits_code, unit_name, len_to_m, area_to_m2, evidence_snippet)`.
pub(crate) fn detect_declared_unit_from_texts<'a>(
    texts: impl IntoIterator<Item = &'a str>,
) -> Option<(i16, &'static str, f64, f64, String)> {
    match detect_declared_unit_vote_from_texts(texts, true) {
        DeclaredUnitVote::Verified {
            code,
            name,
            len_to_m,
            area_to_m2,
            evidence,
        } => Some((code, name, len_to_m, area_to_m2, evidence)),
        _ => None,
    }
}

pub fn detect_unit_mismatch_from_texts<'a>(
    header_insunits: i16,
    texts: impl IntoIterator<Item = &'a str>,
) -> Option<UnitMismatchWarning> {
    let (decl_code, decl_name, decl_len_m, decl_area_m2, evidence) =
        detect_declared_unit_from_texts(texts)?;
    if decl_code == header_insunits {
        return None;
    }
    // A missing physical unit cannot contradict a declaration or define an area ratio.
    let (hdr_name, _, hdr_to_m) = cad_plugin_api::rule_pack::insertion_unit(header_insunits)?;
    let hdr_name = hdr_name.to_ascii_lowercase();
    let hdr_area_m2 = hdr_to_m * hdr_to_m;
    let ratio = decl_area_m2 / hdr_area_m2;
    let message = format!(
        "Drawing notes declare unit '{decl_name}', conflicting with header $INSUNITS={header_insunits} ({hdr_name}). Reported m² values using $INSUNITS differ by {ratio:.4}x; multiply length by {decl_len_m} and area by {decl_area_m2} for true meters/m²."
    );
    Some(UnitMismatchWarning {
        header_insunits,
        header_unit: hdr_name.to_string(),
        declared_unit: decl_name.to_string(),
        header_scale_to_m: hdr_to_m,
        declared_scale_to_m: decl_len_m,
        suggested_length_scale_to_m: decl_len_m,
        suggested_area_scale_to_m2: decl_area_m2,
        area_ratio_vs_header: ratio,
        evidence,
        message,
    })
}

/// Compute protocol `DIMLFAC` summary `{value, n_dims, spread, confidence}` from linear samples.
/// Note: multiple dimensions sharing the same `DIMLFAC` are NOT independent corroborating sources;
/// `confidence` starts at `"medium"` and is promoted to `"high"` ONLY when corroborated by ≥2
/// independent sources (`$INSUNITS`, `DIMPOST`, explicit unit note, or unit-bearing dimension text).
pub(crate) fn compute_calibrated_scale_from_ratios(raw_ratios: &[f64]) -> Option<CalibratedScale> {
    let mut ratios: Vec<f64> = raw_ratios
        .iter()
        .copied()
        .filter(|&r| r.is_finite() && r > 1e-6 && r < 1e7)
        .collect();
    if ratios.is_empty() {
        return None;
    }
    ratios.sort_by(f64::total_cmp);
    let n = ratios.len();
    let median = if n % 2 == 1 {
        ratios[n / 2]
    } else {
        0.5 * (ratios[n / 2 - 1] + ratios[n / 2])
    };
    if !median.is_finite() || median <= 1e-12 {
        return None;
    }
    let mut rel_devs: Vec<f64> = ratios
        .iter()
        .map(|&r| (r - median).abs() / median)
        .collect();
    rel_devs.sort_by(f64::total_cmp);
    // Strict worst-case deviation across ALL protocol DIMLFAC samples (`V6-03`):
    // never use `p80_idx` to hide a minority cluster of enlarged/reduced detail dims!
    let spread = rel_devs[n - 1];
    let confidence = if spread <= 0.05 { "medium" } else { "low" };
    Some(CalibratedScale {
        value: round_sig12(median),
        n_dims: n,
        spread: round_sig12(spread),
        confidence,
    })
}

/// Per-zone scale partition emitted when ModelSpace mixes multiple `DIMLFAC` clusters (`V6-03`).
#[derive(Debug, Clone, Serialize)]
pub struct ScaleZoneRow {
    pub cluster_id: usize,
    pub bbox: [f64; 4],
    pub dimlfac: f64,
    pub dim_count: usize,
    pub net_area_cad: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_area_m2: Option<f64>,
}

/// Count distinct relative scale modes (5% clustering gap) in `ratios`.
pub(crate) fn count_distinct_scale_modes(ratios: &[f64]) -> usize {
    let mut vals: Vec<f64> = ratios
        .iter()
        .copied()
        .filter(|&r| r.is_finite() && r > 1e-6 && r < 1e7)
        .collect();
    if vals.is_empty() {
        return 0;
    }
    vals.sort_by(f64::total_cmp);
    let mut modes = 1usize;
    let mut prev = vals[0];
    for &v in vals.iter().skip(1) {
        if (v - prev) / prev.max(1e-12) > 0.05 {
            modes += 1;
            prev = v;
        }
    }
    modes
}

/// Partition multi-scale ModelSpace closed loops into `ScaleZoneRow`s by nearest `DIMLFAC` cluster.
pub(crate) fn compute_scale_zones_for_loops(
    samples: &[DimScaleSample],
    rows: &[crate::scene_ir::ClosedLoopRow],
    header_insunits: i16,
    header_to_m: Option<f64>,
    declared_unit_vote: &DeclaredUnitVote,
    area_scale: f64,
) -> Vec<ScaleZoneRow> {
    if samples.len() < 2 {
        return Vec::new();
    }
    let mut sorted_idx: Vec<usize> = (0..samples.len())
        .filter(|&i| samples[i].dimlfac.is_finite() && samples[i].dimlfac > 1e-6)
        .collect();
    sorted_idx.sort_by(|&a, &b| samples[a].dimlfac.total_cmp(&samples[b].dimlfac));
    if sorted_idx.is_empty() {
        return Vec::new();
    }
    // Group samples into distinct `dimlfac` modes (5% gap)
    let mut clusters: Vec<Vec<usize>> = Vec::new();
    let mut current: Vec<usize> = vec![sorted_idx[0]];
    let mut prev_val = samples[sorted_idx[0]].dimlfac;
    for &idx in sorted_idx.iter().skip(1) {
        let cur_val = samples[idx].dimlfac;
        if (cur_val - prev_val) / prev_val.max(1e-12) > 0.05 {
            clusters.push(std::mem::replace(&mut current, vec![idx]));
        } else {
            current.push(idx);
        }
        prev_val = cur_val;
    }
    clusters.push(current);
    if clusters.len() < 2 {
        return Vec::new();
    }
    struct ClusterMeta<'a> {
        dimlfac: f64,
        dim_count: usize,
        /// Immutable anchor extent computed strictly from calibrating dimensions in this cluster (`P0-5`).
        dim_bbox: [f64; 4],
        /// Display extent expanded by assigned non-border loops for output reporting only.
        display_bbox: [f64; 4],
        assigned_rows: Vec<&'a crate::scene_ir::ClosedLoopRow>,
    }
    let mut metas: Vec<ClusterMeta<'_>> = clusters
        .into_iter()
        .map(|idxs| {
            let mid = samples[idxs[idxs.len() / 2]].dimlfac;
            let mut bb = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
            for &i in &idxs {
                let sb = samples[i].bbox;
                bb[0] = bb[0].min(sb[0]);
                bb[1] = bb[1].min(sb[1]);
                bb[2] = bb[2].max(sb[2]);
                bb[3] = bb[3].max(sb[3]);
            }
            ClusterMeta {
                dimlfac: mid,
                dim_count: idxs.len(),
                dim_bbox: bb,
                display_bbox: bb,
                assigned_rows: Vec::new(),
            }
        })
        .collect();
    // Deterministic spatial ordering (left-to-right, bottom-to-top, largest dim_count tie-break).
    metas.sort_by(|a, b| {
        a.dim_bbox[0]
            .total_cmp(&b.dim_bbox[0])
            .then_with(|| a.dim_bbox[1].total_cmp(&b.dim_bbox[1]))
            .then_with(|| b.dim_count.cmp(&a.dim_count))
    });
    let box_dist = |a: [f64; 4], b: [f64; 4]| -> f64 {
        let dx = (a[0] - b[2]).max(b[0] - a[2]).max(0.0);
        let dy = (a[1] - b[3]).max(b[1] - a[3]).max(0.0);
        dx.hypot(dy)
    };
    let box_contains_center = |outer: [f64; 4], inner: [f64; 4]| -> bool {
        let cx = 0.5 * (inner[0] + inner[2]);
        let cy = 0.5 * (inner[1] + inner[3]);
        cx >= outer[0] && cx <= outer[2] && cy >= outer[1] && cy <= outer[3]
    };
    for row in rows {
        if !row.area.is_finite() || row.area <= 0.0 {
            continue;
        }
        // Exclude full-sheet outer borders that enclose >= 2 distinct scale clusters (`P0-5`).
        let enclosed_clusters = metas
            .iter()
            .filter(|cm| box_contains_center(row.bbox, cm.dim_bbox))
            .count();
        if enclosed_clusters >= 2 {
            continue;
        }
        let mut best_c = 0usize;
        let mut best_d = f64::INFINITY;
        for (ci, cm) in metas.iter().enumerate() {
            // Always compare against IMMUTABLE `cm.dim_bbox` so earlier loops never swallow adjacent zones.
            let d = box_dist(row.bbox, cm.dim_bbox);
            if d < best_d {
                best_d = d;
                best_c = ci;
            }
        }
        metas[best_c].assigned_rows.push(row);
        metas[best_c].display_bbox[0] = metas[best_c].display_bbox[0].min(row.bbox[0]);
        metas[best_c].display_bbox[1] = metas[best_c].display_bbox[1].min(row.bbox[1]);
        metas[best_c].display_bbox[2] = metas[best_c].display_bbox[2].max(row.bbox[2]);
        metas[best_c].display_bbox[3] = metas[best_c].display_bbox[3].max(row.bbox[3]);
    }
    let base_to_m = match declared_unit_vote {
        DeclaredUnitVote::Conflicting(_) => None,
        DeclaredUnitVote::Verified { len_to_m, .. } => Some(*len_to_m),
        DeclaredUnitVote::Unspecified => {
            if header_insunits != 0 {
                header_to_m
            } else {
                None
            }
        }
    };
    metas
        .into_iter()
        .enumerate()
        .map(|(cid, cm)| {
            // Compute true Even-Odd nested net area per cluster (holes subtracted, never summed, `P0-5`).
            let net_cad = crate::scene_ir::compute_net_area_for_closed_loop_rows(&cm.assigned_rows)
                .map(|area| area * area_scale);
            let m2 = base_to_m.zip(net_cad).map(|(bm, net_cad)| {
                let eff_m = bm * cm.dimlfac;
                round_sig12(net_cad * eff_m * eff_m)
            });
            ScaleZoneRow {
                cluster_id: cid,
                bbox: [
                    round_sig12(cm.display_bbox[0]),
                    round_sig12(cm.display_bbox[1]),
                    round_sig12(cm.display_bbox[2]),
                    round_sig12(cm.display_bbox[3]),
                ],
                dimlfac: round_sig12(cm.dimlfac),
                dim_count: cm.dim_count,
                net_area_cad: net_cad.map(round_sig12),
                net_area_m2: m2,
            }
        })
        .collect()
}

pub(crate) fn compute_calibrated_scale_from_dims(dims: &[DimItem]) -> Option<CalibratedScale> {
    let mut ratios = Vec::new();
    for d in dims {
        if d.dim_type
            .as_deref()
            .is_some_and(|dt| dt.to_ascii_lowercase().contains("angular"))
        {
            continue;
        }
        if d.shown.contains('°') || d.shown.to_ascii_lowercase().contains("%%d") {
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

pub(crate) fn median_f64(vals: &[f64]) -> Option<f64> {
    let mut v: Vec<f64> = vals.iter().copied().filter(|x| x.is_finite() && *x > 0.0).collect();
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    let n = v.len();
    Some(if n % 2 == 1 {
        v[n / 2]
    } else {
        0.5 * (v[n / 2 - 1] + v[n / 2])
    })
}

/// Single authoritative `m_per_cad` resolver used by `measure`, `measure --loops`, and `audit`.
///
/// Parameter bundle for [`resolve_m_per_cad`].
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct UnitResolveInput<'a> {
    pub explicit_to_m: Option<f64>,
    pub scale_arg: Option<f64>,
    pub header_insunits: i16,
    pub header_to_m: Option<f64>,
    pub raw_unit_mismatch: Option<&'a UnitMismatchWarning>,
    pub declared_note_to_m: Option<f64>,
    pub samples: &'a [DimScaleSample],
    pub fallback_calibrated: Option<&'a CalibratedScale>,
}

/// Physical law: `L_meters = L_cad * m_per_cad`, `A_m2 = A_cad * m_per_cad^2`.
/// Returns `(m_per_cad, refined_calibrated_scale, scale_source, unavailable_reason, emit_unit_warn)`.
pub(crate) fn resolve_m_per_cad(
    input: &UnitResolveInput<'_>,
) -> (
    Option<f64>,
    Option<CalibratedScale>,
    String,
    Option<String>,
    bool,
) {
    let vote = match input.declared_note_to_m {
        Some(len_to_m) => DeclaredUnitVote::Verified {
            code: 0,
            name: "note",
            len_to_m,
            area_to_m2: len_to_m * len_to_m,
            evidence: String::new(),
        },
        None => DeclaredUnitVote::Unspecified,
    };
    resolve_m_per_cad_with_vote(
        input.explicit_to_m,
        input.scale_arg,
        input.header_insunits,
        input.header_to_m,
        input.raw_unit_mismatch,
        &vote,
        input.samples,
        input.fallback_calibrated,
    )
}

/// Scope at which a degradation event applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DegradedScope {
    Document,
    Scene,
    Viewport,
}

/// Structured machine-readable classification of degradation causes.
/// Legacy string tags in `degraded_reasons` are formatted/classified solely through this enum so
/// downstream consumers never depend on ad-hoc `starts_with`/`contains` checks scattered across files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DegradedReasonKind {
    MissingXrefs,
    XrefBlockedBySandbox,
    XrefCycleTruncated,
    DwgSkippedUnknownObjects,
    UnresolvedBlockRecords,
    MemoryBudgetExceeded,
    DegradedSplineGeometry,
    SceneTruncated,
    LoopNodingBudgetExceeded,
    LoopCycleStepLimitReached,
    ConicOverlayPointBudget,
    UnresolvedCurveContainment,
    NonPlanViewport,
    PerspectiveViewport,
    Other,
}

impl DegradedReasonKind {
    pub(crate) fn classify(raw: &str) -> Self {
        if raw.starts_with("missing_xrefs(") {
            Self::MissingXrefs
        } else if raw.starts_with("xref_blocked_by_sandbox(") {
            Self::XrefBlockedBySandbox
        } else if raw.starts_with("xref_cycle_truncated(") {
            Self::XrefCycleTruncated
        } else if raw.starts_with("dwg_skipped_unknown_objects(") {
            Self::DwgSkippedUnknownObjects
        } else if raw.starts_with("unresolved_block_records(") {
            Self::UnresolvedBlockRecords
        } else if raw.contains("ResourceLimitExceeded") {
            Self::MemoryBudgetExceeded
        } else if raw.contains("spline") {
            Self::DegradedSplineGeometry
        } else if raw.contains("scene_entity_limit_truncated")
            || raw.contains("block_depth_truncated")
            || raw.starts_with("block_cycle_refs(")
            || raw.starts_with("minsert_grid_clamped(")
        {
            Self::SceneTruncated
        } else if raw.contains("unresolved_curve_containment") {
            Self::UnresolvedCurveContainment
        } else if raw.contains("conic_overlay_point_budget") {
            Self::ConicOverlayPointBudget
        } else if raw.contains("loop_noding_budget_exceeded")
            || raw.contains("viewport_model_loops_incomplete")
        {
            Self::LoopNodingBudgetExceeded
        } else if raw.contains("loop_cycle") {
            Self::LoopCycleStepLimitReached
        } else if raw == "non_plan_viewport" {
            Self::NonPlanViewport
        } else if raw == "perspective_viewport" {
            Self::PerspectiveViewport
        } else {
            Self::Other
        }
    }

    #[inline]
    #[allow(dead_code)]
    pub(crate) fn scope(self) -> DegradedScope {
        match self {
            Self::MissingXrefs
            | Self::XrefBlockedBySandbox
            | Self::XrefCycleTruncated
            | Self::DwgSkippedUnknownObjects
            | Self::UnresolvedBlockRecords => {
                DegradedScope::Document
            }
            Self::NonPlanViewport | Self::PerspectiveViewport => DegradedScope::Viewport,
            Self::MemoryBudgetExceeded
            | Self::DegradedSplineGeometry
            | Self::SceneTruncated
            | Self::LoopNodingBudgetExceeded
            | Self::LoopCycleStepLimitReached
            | Self::ConicOverlayPointBudget
            | Self::UnresolvedCurveContainment
            | Self::Other => DegradedScope::Scene,
        }
    }

    #[inline]
    pub(crate) fn is_doc_completeness(self) -> bool {
        matches!(
            self,
            Self::MissingXrefs
                | Self::XrefBlockedBySandbox
                | Self::XrefCycleTruncated
                | Self::DwgSkippedUnknownObjects
                | Self::UnresolvedBlockRecords
        )
    }

    #[inline]
    pub(crate) fn m2_unavailable_code(self) -> Option<&'static str> {
        match self {
            Self::MissingXrefs => Some("missing_xrefs"),
            Self::XrefBlockedBySandbox => Some("xref_blocked_by_sandbox"),
            Self::XrefCycleTruncated => Some("xref_cycle_truncated"),
            Self::DwgSkippedUnknownObjects => Some("dwg_skipped_unknown_objects"),
            Self::UnresolvedBlockRecords => Some("unresolved_block_records"),
            Self::MemoryBudgetExceeded => Some("memory_budget_exceeded"),
            Self::DegradedSplineGeometry => Some("degraded_spline_geometry"),
            Self::SceneTruncated => Some("scene_truncated"),
            Self::LoopNodingBudgetExceeded => Some("loop_noding_budget_exceeded"),
            Self::LoopCycleStepLimitReached => Some("loop_cycle_step_limit_reached"),
            Self::ConicOverlayPointBudget => Some("conic_overlay_point_budget"),
            Self::UnresolvedCurveContainment => Some("unresolved_curve_containment"),
            Self::NonPlanViewport | Self::PerspectiveViewport | Self::Other => None,
        }
    }

    #[inline]
    pub(crate) fn m2_priority(self) -> u8 {
        match self {
            Self::MissingXrefs => 0,
            Self::XrefBlockedBySandbox => 1,
            Self::XrefCycleTruncated => 1,
            Self::DwgSkippedUnknownObjects | Self::UnresolvedBlockRecords => 2,
            Self::MemoryBudgetExceeded => 3,
            Self::DegradedSplineGeometry => 4,
            Self::SceneTruncated => 5,
            Self::LoopNodingBudgetExceeded => 6,
            Self::LoopCycleStepLimitReached => 7,
            Self::ConicOverlayPointBudget => 8,
            Self::UnresolvedCurveContainment => 9,
            Self::NonPlanViewport | Self::PerspectiveViewport | Self::Other => 255,
        }
    }

    pub(crate) fn format_with_count(self, count: usize) -> String {
        match self {
            Self::MissingXrefs => format!("missing_xrefs({count})"),
            Self::XrefBlockedBySandbox => format!("xref_blocked_by_sandbox({count})"),
            Self::XrefCycleTruncated => format!("xref_cycle_truncated({count})"),
            Self::DwgSkippedUnknownObjects => format!("dwg_skipped_unknown_objects({count})"),
            Self::UnresolvedBlockRecords => format!("unresolved_block_records({count})"),
            Self::SceneTruncated => format!("block_depth_truncated({count})"),
            Self::NonPlanViewport => "non_plan_viewport".to_string(),
            Self::PerspectiveViewport => "perspective_viewport".to_string(),
            Self::LoopNodingBudgetExceeded => "loop_noding_budget_exceeded".to_string(),
            Self::LoopCycleStepLimitReached => "loop_cycle_step_limit_reached".to_string(),
            Self::ConicOverlayPointBudget => "conic_overlay_point_budget".to_string(),
            Self::UnresolvedCurveContainment => "unresolved_curve_containment".to_string(),
            Self::MemoryBudgetExceeded => "ResourceLimitExceeded".to_string(),
            Self::DegradedSplineGeometry => "degraded_spline_geometry".to_string(),
            Self::Other => "degraded".to_string(),
        }
    }
}

/// Append canonical DWG failsafe-recovery and XREF sandbox-block degradation reasons (`P1-12`).
pub(crate) fn append_doc_degraded_reasons(
    reasons: &mut Vec<String>,
    probe: &ProbeInfo,
    xref_status: &[fidelity_ext::XrefStatusItem],
) {
    let skipped_total = probe.skipped_records + probe.recovered_errors;
    if skipped_total > 0 {
        let tag = DegradedReasonKind::DwgSkippedUnknownObjects.format_with_count(skipped_total);
        if !reasons.iter().any(|r| r == &tag) {
            reasons.push(tag);
        }
    }
    let blocked_xrefs = xref_status.iter().filter(|x| x.blocked_by_sandbox).count();
    if blocked_xrefs > 0 {
        let tag = DegradedReasonKind::XrefBlockedBySandbox.format_with_count(blocked_xrefs);
        if !reasons.iter().any(|r| r == &tag) {
            reasons.push(tag);
        }
    }
    if probe.minsert_clamped_count > 0 {
        let tag = format!("minsert_grid_clamped({})", probe.minsert_clamped_count);
        if !reasons.iter().any(|r| r == &tag) {
            reasons.push(tag);
        }
    }
    let unresolved_br = probe.unresolved_block_records();
    if unresolved_br > 0 {
        let tag = DegradedReasonKind::UnresolvedBlockRecords.format_with_count(unresolved_br);
        if !reasons.iter().any(|r| r == &tag) {
            reasons.push(tag);
        }
    }
    append_pdf_degraded_reasons(reasons, probe);
}

pub(crate) fn append_pdf_degraded_reasons(reasons: &mut Vec<String>, probe: &ProbeInfo) {
    if probe.pdf_page_count == 0 {
        return;
    }
    let mut push_unique = |tag: String| {
        if !reasons.iter().any(|r| r == &tag) {
            reasons.push(tag);
        }
    };
    if probe.pdf_is_raster_only {
        push_unique(format!("raster_only_pdf({})", probe.pdf_raster_images));
    } else if probe.pdf_is_nts {
        push_unique("pdf_nts_abstained".to_string());
    } else {
        if probe.pdf_stroked_text_suspected {
            push_unique("pdf_stroked_text_no_text_layer".to_string());
        }
        if probe.pdf_scale_ratio.is_none() {
            push_unique("pdf_uncalibrated_scale".to_string());
        }
    }
    if probe.pdf_truncated_pages {
        push_unique(format!("pdf_pages_truncated({})", probe.pdf_page_count));
    }
    if probe.pdf_truncated_entities {
        push_unique("pdf_entities_truncated".to_string());
    }
}

/// Append full document & render-fidelity degradation reasons shared across `render`, `pdf`, and `svg`
/// so render verbs report the same missing SHX fonts, invalid coordinates, and block-expansion
/// limits as `inspect` (#7.7).
pub(crate) fn append_render_doc_degraded_reasons(
    reasons: &mut Vec<String>,
    doc: &CadDocument,
    probe: &ProbeInfo,
    xref_status: &[fidelity_ext::XrefStatusItem],
    shx_dir: Option<&str>,
    cycle_refs_count: usize,
    depth_truncated_count: usize,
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
        push_unique(format!("invalid_coordinates({})", probe.invalid_entities));
    }
    let degen_dropped = probe.degenerate_entities_dropped();
    if degen_dropped > 0 {
        push_unique(format!("degenerate_entities_dropped({degen_dropped})"));
    }
    if cycle_refs_count > 0 {
        push_unique(format!("block_cycle_refs({cycle_refs_count})"));
    }
    if depth_truncated_count > 0 {
        push_unique(format!("block_depth_truncated({depth_truncated_count})"));
    }
    let shx_reg = crate::render::cached_shx_registry(
        shx_dir.filter(|s| !s.trim().is_empty()).map(std::path::Path::new),
    );
    let missing_shx = crate::shx_font::find_missing_shx_fonts_with_registry(doc, &shx_reg);
    if !missing_shx.is_empty() {
        push_unique(format!("missing_shx_fonts({})", missing_shx.len()));
    }
}

/// Append document-level DWG failsafe-recovery and **active-scene** XREF sandbox-block
/// degradation reasons. Uninserted orphan XREF definitions in `BLOCK_RECORD` that are never
/// referenced by the active layout do NOT degrade area calculations for that layout.
pub(crate) fn append_scene_doc_degraded_reasons(
    reasons: &mut Vec<String>,
    probe: &ProbeInfo,
    blocked_active: usize,
    model_space: bool,
) {
    // The preserved view metadata does not change the stored model geometry.
    // Paper views and write-back retain the full recovery warning.
    let recovered = if model_space && probe.preserved_auxiliary_records == Some(probe.recovered_errors) {
        0
    } else {
        probe.recovered_errors
    };
    let skipped_total = probe.skipped_records + recovered;
    if skipped_total > 0 {
        let tag = DegradedReasonKind::DwgSkippedUnknownObjects.format_with_count(skipped_total);
        if !reasons.iter().any(|r| r == &tag) {
            reasons.push(tag);
        }
    }
    if blocked_active > 0 {
        let tag = DegradedReasonKind::XrefBlockedBySandbox.format_with_count(blocked_active);
        if !reasons.iter().any(|r| r == &tag) {
            reasons.push(tag);
        }
    }
    if probe.minsert_clamped_count > 0 {
        let tag = format!("minsert_grid_clamped({})", probe.minsert_clamped_count);
        if !reasons.iter().any(|r| r == &tag) {
            reasons.push(tag);
        }
    }
    let unresolved_br = probe.unresolved_block_records();
    if unresolved_br > 0 {
        let tag = DegradedReasonKind::UnresolvedBlockRecords.format_with_count(unresolved_br);
        if !reasons.iter().any(|r| r == &tag) {
            reasons.push(tag);
        }
    }
    let degen_dropped = probe.degenerate_entities_dropped();
    if degen_dropped > 0 {
        let tag = format!("degenerate_entities_dropped({degen_dropped})");
        if !reasons.iter().any(|r| r == &tag) {
            reasons.push(tag);
        }
    }
    append_pdf_degraded_reasons(reasons, probe);
}

/// True when `reasons` contains a document/input completeness defect (skipped DWG records,
/// active sandbox-blocked XREFs, or active missing XREFs) that prevents certifying closed-loop
/// net areas as `exact` or `approximate`.
pub(crate) fn has_doc_completeness_degradation(reasons: &[String]) -> bool {
    reasons
        .iter()
        .any(|r| DegradedReasonKind::classify(r).is_doc_completeness())
}

/// Derive a truthful `area_m2_unavailable_reason` from structured `DegradedReasonKind` when
/// `total_net_area` is `None`. Never infers `"loop_noding_budget_exceeded"` merely from `None`.
pub(crate) fn derive_area_m2_unavailable_reason(
    degraded_reasons: &[String],
    existing_reason: Option<String>,
) -> String {
    degraded_reasons
        .iter()
        .map(|r| DegradedReasonKind::classify(r))
        .filter_map(|k| k.m2_unavailable_code().map(|code| (k.m2_priority(), code)))
        .min_by_key(|&(prio, _)| prio)
        .map(|(_, code)| code.to_string())
        .or(existing_reason)
        .unwrap_or_else(|| "net_area_unavailable".to_string())
}

/// Unified `area_m2_confidence` label shared across `measure` and `measure --loops`.
#[inline]
pub(crate) fn area_m2_confidence_label(
    total_net_area_m2: Option<f64>,
    header_insunits_area_m2: Option<f64>,
) -> String {
    if total_net_area_m2.is_some() {
        "verified".to_string()
    } else if header_insunits_area_m2.is_some() {
        "header_declared_unverified".to_string()
    } else {
        "unavailable".to_string()
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_m_per_cad_with_vote(
    explicit_to_m: Option<f64>,
    scale_arg: Option<f64>,
    header_insunits: i16,
    header_to_m: Option<f64>,
    raw_unit_mismatch: Option<&UnitMismatchWarning>,
    declared_unit_vote: &DeclaredUnitVote,
    samples: &[DimScaleSample],
    fallback_calibrated: Option<&CalibratedScale>,
) -> (
    Option<f64>,
    Option<CalibratedScale>,
    String,
    Option<String>,
    bool,
) {
    let dimlfac_vals: Vec<f64> = samples.iter().map(|s| s.dimlfac).collect();
    let mut cal_opt = if !dimlfac_vals.is_empty() {
        compute_calibrated_scale_from_ratios(&dimlfac_vals)
    } else {
        fallback_calibrated.cloned()
    };

    if explicit_to_m.is_some() || scale_arg.is_some() {
        let m = explicit_to_m.or(header_to_m);
        let reason = if m.is_none() {
            Some("unitless_header_requires_explicit_unit".to_string())
        } else {
            None
        };
        return (m, cal_opt, "explicit_override".to_string(), reason, false);
    }

    // Fail-closed on conflicting/mixed unit notes EVEN WHEN `$INSUNITS != 0` (`P0-6`, `BOMB-7`).
    if let Some(conflict_reason) = declared_unit_vote.conflict_reason() {
        if let Some(ref mut cal) = cal_opt {
            cal.confidence = "low";
        }
        cad_trace!(
            "scale.calibration",
            "status" => "rejected",
            "reason" => conflict_reason,
            "insunits" => header_insunits
        );
        return (
            None,
            cal_opt,
            "uncalibrated".to_string(),
            Some(conflict_reason.to_string()),
            true,
        );
    }

    let declared_to_m = raw_unit_mismatch.map(|w| w.declared_scale_to_m);
    let note_m = declared_unit_vote.verified_len_to_m().or(declared_to_m);
    let hdr_valid_to_m = if header_insunits != 0 { header_to_m } else { None };
    // Unit suffixes are discrete declarations. Averaging mm and inches
    // would manufacture a conversion factor present in neither dimension.
    let mut suffixes = samples.iter().filter_map(|s| s.dimpost_unit_to_m);
    let dimpost_m = suffixes.next();
    if suffixes.any(|m| Some(m) != dimpost_m) {
        if let Some(cal) = &mut cal_opt {
            cal.confidence = "low";
        }
        return (None, cal_opt, "conflict".into(), Some("mixed_dimpost_units".into()), true);
    }
    let explicit_em = median_f64(
        &samples
            .iter()
            .filter_map(|s| s.explicit_m_per_cad)
            .collect::<Vec<_>>(),
    );

    let Some(ref mut cal) = cal_opt else {
        return (
            None,
            None,
            "uncalibrated".to_string(),
            Some("no_calibrating_dimensions".to_string()),
            false,
        );
    };

    if cal.n_dims >= 2 && cal.spread > 0.05 {
        let spread_pct = cal.spread * 100.0;
        let n_modes = count_distinct_scale_modes(&dimlfac_vals);
        cal.confidence = "low";
        let warn = raw_unit_mismatch.is_some();
        let reason = if n_modes >= 2 {
            "multi_scale_modelspace".to_string()
        } else if cal.spread > 0.10 {
            format!("dim_scale_spread_gt_10pct({:.1}%)", spread_pct)
        } else {
            format!("dim_scale_spread_gt_5pct({:.1}%)", spread_pct)
        };
        cad_trace!("scale.calibration", "status" => "rejected", "reason" => &reason, "n_modes" => n_modes, "spread" => cal.spread);
        return (None, cal_opt, "uncalibrated".to_string(), Some(reason), warn);
    }

    let dimlfac = cal.value;
    let dimlfac_is_unity = (dimlfac - 1.0).abs() <= 0.01;

    // Case A: Valid $INSUNITS + DIMLFAC_eff ≈ 1
    if let Some(hm) = hdr_valid_to_m {
        if dimlfac_is_unity {
            if let Some(pm) = dimpost_m {
                // Guardrail 1: DIMPOST contradicts $INSUNITS
                if (pm - hm).abs() / hm > 0.02 {
                    cal.confidence = "low";
                    return (
                        None,
                        cal_opt,
                        "uncalibrated".to_string(),
                        Some("dimpost_conflicts_with_insunits".to_string()),
                        true,
                    );
                }
                // Guardrail 3: Unit note contradicts DIMPOST
                if let Some(nm) = note_m {
                    if (nm - pm).abs() / pm > 0.02 {
                        cal.confidence = "low";
                        return (
                            None,
                            cal_opt,
                            "uncalibrated".to_string(),
                            Some("dimpost_conflicts_with_unit_note".to_string()),
                            true,
                        );
                    }
                }
                if let Some(em) = explicit_em {
                    if (em - pm).abs() / pm > 0.02 {
                        cal.confidence = "low";
                        return (
                            None,
                            cal_opt,
                            "uncalibrated".to_string(),
                            Some("dim_unit_conflicts_with_insunits".to_string()),
                            true,
                        );
                    }
                }
                cal.confidence = "high";
                cad_trace!("scale.calibration", "status" => "verified", "source" => "insunits", "m_per_cad" => hm);
                return (Some(hm), cal_opt, "insunits".to_string(), None, false);
            }
            // Check independent corroboration (unit note, explicit unit-bearing dim text)
            if let Some(nm) = note_m {
                if (nm - hm).abs() / hm <= 0.02 {
                    if let Some(em) = explicit_em {
                        if (em - hm).abs() / hm > 0.02 {
                            cal.confidence = "low";
                            return (
                                None,
                                cal_opt,
                                "uncalibrated".to_string(),
                                Some("dim_unit_conflicts_with_insunits".to_string()),
                                true,
                            );
                        }
                    }
                    cal.confidence = "high";
                    cad_trace!("scale.calibration", "status" => "verified", "source" => "insunits", "m_per_cad" => hm);
                    return (Some(hm), cal_opt, "insunits".to_string(), None, false);
                }
                // Explicit drawing unit note overrides template default $INSUNITS unless unit-bearing dims contradict the note
                if let Some(em) = explicit_em {
                    if (em - nm).abs() / nm <= 0.02 {
                        cal.confidence = "high";
                        cad_trace!("scale.calibration", "status" => "verified", "source" => "note", "m_per_cad" => nm);
                        return (Some(nm), cal_opt, "note".to_string(), None, false);
                    }
                    cal.confidence = "low";
                    return (
                        None,
                        cal_opt,
                        "uncalibrated".to_string(),
                        Some("dim_unit_conflicts_with_unit_note".to_string()),
                        true,
                    );
                }
                cal.confidence = "medium";
                cad_trace!("scale.calibration", "status" => "verified", "source" => "note", "m_per_cad" => nm);
                return (Some(nm), cal_opt, "note".to_string(), None, false);
            }
            if let Some(em) = explicit_em {
                if (em - hm).abs() / hm <= 0.02 {
                    cal.confidence = "high";
                    cad_trace!("scale.calibration", "status" => "verified", "source" => "insunits", "m_per_cad" => hm);
                    return (Some(hm), cal_opt, "insunits".to_string(), None, false);
                }
                cal.confidence = "low";
                return (
                    None,
                    cal_opt,
                    "uncalibrated".to_string(),
                    Some("dim_unit_conflicts_with_insunits".to_string()),
                    true,
                );
            }
            // Single source ($INSUNITS + DIMLFAC=1 without second independent corroborating source)
            cal.confidence = "medium";
            cad_trace!("scale.calibration", "status" => "verified", "source" => "insunits", "m_per_cad" => hm);
            return (Some(hm), cal_opt, "insunits".to_string(), None, false);
        }

        // Case B: Valid $INSUNITS + DIMLFAC_eff != 1 and DIMLFAC is a standard unit-conversion factor.
        // Per v5 §6 & §10: ONLY protocol `DIMPOST` (or explicit unit-bearing dim text) may resolve
        // ambiguous unit-conversion DIMLFAC; unit-note text alone NEVER decides and can only corroborate
        // or veto. All three conflict guardrails return `None` + `confidence = "low"`.
        if is_standard_unit_conversion_factor(dimlfac) {
            if let Some(pm) = dimpost_m {
                let m = dimlfac * pm;
                // Guardrail 1: DIMPOST × DIMLFAC contradicts $INSUNITS
                if (m - hm).abs() / hm > 0.02 {
                    cal.confidence = "low";
                    return (
                        None,
                        cal_opt,
                        "uncalibrated".to_string(),
                        Some("dimpost_conflicts_with_insunits".to_string()),
                        true,
                    );
                }
                // Guardrail 3: Unit note contradicts DIMPOST display unit
                let note_corroborates = if let Some(nm) = note_m {
                    if (nm - pm).abs() / pm > 0.02 {
                        cal.confidence = "low";
                        return (
                            None,
                            cal_opt,
                            "uncalibrated".to_string(),
                            Some("dimpost_conflicts_with_unit_note".to_string()),
                            true,
                        );
                    }
                    true
                } else {
                    false
                };
                // Check explicit unit-bearing dimension text agreement/conflict
                let explicit_corroborates = if let Some(em) = explicit_em {
                    if (em - m).abs() / m > 0.02 {
                        cal.confidence = "low";
                        return (
                            None,
                            cal_opt,
                            "uncalibrated".to_string(),
                            Some("dim_unit_conflicts_with_dimpost".to_string()),
                            true,
                        );
                    }
                    true
                } else {
                    false
                };
                cal.confidence = if note_corroborates || explicit_corroborates {
                    "high"
                } else {
                    "medium"
                };
                return (Some(m), cal_opt, "dimpost".to_string(), None, false);
            }
            if let Some(em) = explicit_em {
                if (em - hm).abs() / hm > 0.02 {
                    cal.confidence = "low";
                    return (
                        None,
                        cal_opt,
                        "uncalibrated".to_string(),
                        Some("dim_unit_conflicts_with_insunits".to_string()),
                        true,
                    );
                }
                let note_corroborates = if let Some(nm) = note_m {
                    let expected_disp = em / dimlfac;
                    if (nm - expected_disp).abs() / expected_disp > 0.02 {
                        cal.confidence = "low";
                        return (
                            None,
                            cal_opt,
                            "uncalibrated".to_string(),
                            Some("dim_unit_conflicts_with_unit_note".to_string()),
                            true,
                        );
                    }
                    true
                } else {
                    false
                };
                cal.confidence = if note_corroborates { "high" } else { "medium" };
                return (
                    Some(hm),
                    cal_opt,
                    "insunits+dimlfac_evidence".to_string(),
                    None,
                    false,
                );
            }
            // Unit note text alone NEVER decides ambiguous unit-conversion DIMLFAC.
            cal.confidence = "low";
            return (
                None,
                cal_opt,
                "uncalibrated".to_string(),
                Some("dimlfac_scale_or_unit_ambiguous".to_string()),
                false,
            );
        }

        // Case C: Valid $INSUNITS + non-unit-conversion DIMLFAC (e.g. 0.2 enlarged 5:1 detail, 0.5, 2.0)
        if let Some(pm) = dimpost_m {
            if (pm - hm).abs() / hm > 0.02 {
                cal.confidence = "low";
                return (
                    None,
                    cal_opt,
                    "uncalibrated".to_string(),
                    Some("dimpost_conflicts_with_insunits".to_string()),
                    true,
                );
            }
            if let Some(nm) = note_m {
                if (nm - pm).abs() / pm > 0.02 {
                    cal.confidence = "low";
                    return (
                        None,
                        cal_opt,
                        "uncalibrated".to_string(),
                        Some("dimpost_conflicts_with_unit_note".to_string()),
                        true,
                    );
                }
            }
        }
        if let Some(nm) = dimpost_m.or(note_m) {
            if let Some(em) = explicit_em {
                let denom = (dimlfac * nm).max(1e-12);
                if (em - dimlfac * nm).abs() / denom > 0.02 {
                    cal.confidence = "low";
                    return (
                        None,
                        cal_opt,
                        "conflict".to_string(),
                        Some("dim_unit_conflicts_with_unit_note".to_string()),
                        true,
                    );
                }
            }
        } else if let Some(em) = explicit_em {
            let denom = (dimlfac * hm).max(1e-12);
            if (em - dimlfac * hm).abs() / denom > 0.02 {
                cal.confidence = "low";
                return (
                    None,
                    cal_opt,
                    "conflict".to_string(),
                    Some("dim_unit_conflicts_with_insunits".to_string()),
                    true,
                );
            }
        }
        let (base_m, scale_source, confidence) = if let Some(pm) = dimpost_m {
            // dimpost_m already verified consistent with hm (and note_m/explicit_em when present).
            (pm, "insunits×dimlfac_local".to_string(), "high")
        } else if let Some(nm) = note_m {
            if (nm - hm).abs() / hm <= 0.02 {
                (hm, "insunits×dimlfac_local".to_string(), "high")
            } else {
                // Note overrides conflicting $INSUNITS: mirror Case A (medium unless corroborated
                // by explicit unit-bearing dimension text) and report the true note source.
                let conf = if explicit_em.is_some() { "high" } else { "medium" };
                (nm, "note×dimlfac_local".to_string(), conf)
            }
        } else if explicit_em.is_some() {
            (hm, "insunits×dimlfac_local".to_string(), "high")
        } else {
            (hm, "insunits×dimlfac_local".to_string(), "medium")
        };
        cal.confidence = confidence;
        return (
            Some(base_m * dimlfac),
            cal_opt,
            scale_source,
            None,
            false,
        );
    }

    // Case D: $INSUNITS == 0 (unitless header) — resolve via protocol DIMPOST (or explicit note at DIMLFAC=1)
    if let Some(pm) = dimpost_m {
        let m = dimlfac * pm;
        let note_corroborates = if let Some(nm) = note_m {
            if (nm - pm).abs() / pm > 0.02 {
                cal.confidence = "low";
                return (
                    None,
                    cal_opt,
                    "uncalibrated".to_string(),
                    Some("dimpost_conflicts_with_unit_note".to_string()),
                    true,
                );
            }
            true
        } else {
            false
        };
        let explicit_corroborates = if let Some(em) = explicit_em {
            if (em - m).abs() / m > 0.02 {
                cal.confidence = "low";
                return (
                    None,
                    cal_opt,
                    "uncalibrated".to_string(),
                    Some("dim_unit_conflicts_with_dimpost".to_string()),
                    true,
                );
            }
            true
        } else {
            false
        };
        cal.confidence = if note_corroborates || explicit_corroborates {
            "high"
        } else {
            "medium"
        };
        return (Some(m), cal_opt, "dimpost".to_string(), None, false);
    }
    if is_standard_unit_conversion_factor(dimlfac) && explicit_em.is_none() {
        cal.confidence = "low";
        return (
            None,
            cal_opt,
            "uncalibrated".to_string(),
            Some("dimlfac_scale_or_unit_ambiguous".to_string()),
            false,
        );
    }
    if let Some(nm) = note_m {
        if let Some(em) = explicit_em {
            let denom = (dimlfac * nm).max(1e-12);
            if (em - dimlfac * nm).abs() / denom > 0.02 {
                cal.confidence = "low";
                return (
                    None,
                    cal_opt,
                    "conflict".to_string(),
                    Some("dim_unit_conflicts_with_unit_note".to_string()),
                    true,
                );
            }
            cal.confidence = "high";
        } else {
            cal.confidence = "medium";
        }
        return (Some(dimlfac * nm), cal_opt, "note".to_string(), None, false);
    }
    if explicit_em.is_some() {
        // Both *D graphics and overrides can contain rounded display text.
        // Their ratio to geometry can corroborate a unit, never define one.
        cal.confidence = "low";
        return (None, cal_opt, "uncalibrated".into(),
                Some("dimension_text_requires_explicit_unit".into()), false);
    }
    cal.confidence = "low";
    (
        None,
        cal_opt,
        "uncalibrated".to_string(),
        Some("unitless_header_and_no_unit_note".to_string()),
        false,
    )
}

/// Backward-compatible wrapper delegating directly to `resolve_m_per_cad`.
pub(crate) fn resolve_area_m2_calibration(
    explicit_to_m: Option<f64>,
    scale_arg: Option<f64>,
    header_insunits: i16,
    header_to_m: Option<f64>,
    raw_unit_mismatch: Option<&UnitMismatchWarning>,
    calibrated: Option<&CalibratedScale>,
) -> (Option<f64>, String, Option<String>, bool) {
    let (m, _cal, src, rsn, warn) = resolve_m_per_cad(&UnitResolveInput {
        explicit_to_m,
        scale_arg,
        header_insunits,
        header_to_m,
        raw_unit_mismatch,
        declared_note_to_m: raw_unit_mismatch.map(|w| w.declared_scale_to_m),
        samples: &[],
        fallback_calibrated: calibrated,
    });
    (m, src, rsn, warn)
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
            let n = p2.vertices.len();
            if n >= 2 && max_poly_verts.is_none_or(|cap| n <= cap) {
                let count = if p2.flags.is_closed() { n } else { n - 1 };
                for i in 0..count {
                    let va = &p2.vertices[i];
                    let vb = &p2.vertices[(i + 1) % n];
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

#[derive(Serialize, Clone, Debug)]
pub struct DynamicFieldItem {
    pub handle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_handle: Option<String>,
    pub evaluator_id: String,
    pub code: String,
    pub format: String,
    pub value: String,
    #[serde(default)]
    pub referenced_handles: Vec<String>,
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
    pub layouts: Vec<LayoutSummary>,
    pub rich_other_layouts: Vec<LayoutSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub other_layouts: Vec<OtherLayoutHint>,
    pub entity_types: BTreeMap<String, usize>,
    pub layers_counts: BTreeMap<String, usize>,
    pub aci_counts: BTreeMap<u16, usize>,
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
    #[serde(default)]
    pub depth_truncated_count: usize,
    #[serde(default)]
    pub cycle_refs_count: usize,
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
                        self.push_sample(&mat, m.insertion_point.x, m.insertion_point.y, m.rotation, &s);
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
    fn inspect_mtext_center_preserves_explicit_paragraphs() {
        let styles = HashMap::new();
        for (raw, lines) in [("31-10-2026", 1), (r"31-10-2026\P1:1000", 2)] {
            let mut m = acadrust::entities::MText::new();
            m.value = raw.to_owned();
            m.height = 2.63;
            m.rectangle_width = 1.8;
            let txt = strip_mtext_formatting(raw);
            let (x, y) = mtext_entity_visual_center_wcs(&m, &txt, &styles);
            assert_eq!(x, 0.9, "keep the existing horizontal estimate");
            assert!((y + 0.5 * lines as f64 * m.height * 1.25).abs() < 1e-9);
        }
    }

    #[test]
    fn inspect_mtext_center_keeps_other_layouts_on_original_path() {
        use acadrust::entities::mtext::DrawingDirection;
        let mut m = acadrust::entities::MText::new();
        m.height = 4.0;
        m.rectangle_width = 5.0;
        let check_wrapped = |m: &acadrust::entities::MText| {
            let txt = strip_mtext_formatting(&m.value);
            let (_, y) = mtext_entity_visual_center_wcs(m, &txt, &HashMap::new());
            assert!(y < -0.5 * m.height * 1.25, "unexpected single line: {}", m.value);
        };
        for raw in ["WW WW WW", "标题文字", r"{\C1;31-10-2026}"] {
            m.value = raw.into();
            check_wrapped(&m);
        }
        m.value = "31-10-2026".into();
        m.drawing_direction = DrawingDirection::TopToBottom;
        check_wrapped(&m);
        m.drawing_direction = DrawingDirection::LeftToRight;
        m.column_data.column_type = 1;
        check_wrapped(&m);
        m.column_data.column_type = 0;
        m.is_annotative = true;
        check_wrapped(&m);
    }

    #[test]
    fn resolve_dimension_text_handles_placeholder_dimlfac_empty_and_angular() {
        let mut doc = CadDocument::new();
        let mut ds = DimStyle::new("SCALE_2_5".to_string());
        ds.dimlfac = 2.5;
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
}
