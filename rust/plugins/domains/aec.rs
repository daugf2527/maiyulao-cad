//! Pluggable AEC (Architecture / Engineering / Construction / MEP) semantic engine.
//!
//! Consumes the zero-domain `RichSceneIR` and `InspectOutput` to provide:
//! 1. **Axis Grid Recognition & Coordinate Locator** (`extract_axis_grid_rs`):
//!    Detects vertical/horizontal structural grid lines & axis bubbles (`1..99`, `A..Z`, `1/A`),
//!    and formats any CAD `(x, y)` into human-readable engineering grid coordinates
//!    (e.g. `"3-4轴交B-C轴 (距3轴 +1200, 距B轴 +600)"`).
//! 2. **Schedule-vs-Plan Automatic Reconciliation** (`cross_check_schedule_rs`):
//!    Parses Door/Window/Equipment/Material schedules from native & line-grid tables,
//!    counts plan instances outside all schedule bboxes (TEXT + INSERT/ATTRIB + TCH_OPENING),
//!    and reports `match` / `plan_missing` / `plan_extra` discrepancies with axis locations.
//! 3. **Multi-Discipline Axis-Aligned Overlay Check** (`overlay_check_rs`):
//!    Aligns `2..N` discipline drawings (e.g., Arch + Struct + MEP) via shared `(X, Y)` axis
//!    intersections using 4-parameter Helmert similarity least squares and detects cross-drawing
//!    spatial overlaps/clashes in a unified R*-Tree.

pub use crate::domains::aec_rooms::{
    extract_virtual_rooms_from_doc, extract_virtual_rooms_rs, VirtualRoom, VirtualRoomsReport,
};
use crate::domains::tarch::{decode_tarch_entities, TarchEntityKind};
use crate::doc_loader::load_cached_doc;
use crate::rich_ir::{
    build_rich_scene_ir_prepared, PreparedLayout, RichBuildOptions, RichPrimitive, RichSceneIR,
};
use crate::scene_ir::{list_block_instances_with_opts, BlockInstanceQueryOpts};
use crate::{inspect_impl, rot_xy};
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::Path;

// ============================================================================
// 0. AEC Rebar SHX Font Code-Point Decoding (Glyph-First, Narrow Fallback)
// ============================================================================

/// Result of classifying whether a font encodes Chinese structural rebar symbols at `130..=134`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RebarFontClassification {
    pub is_rebar: bool,
    /// `true` ONLY when no `.shx` file was found on disk and classification fell back to the
    /// narrowed known-rebar filename whitelist.
    pub inferred_by_name: bool,
}

/// Narrowed fallback filename whitelist used ONLY when the `.shx` file is unavailable on disk.
/// Deliberately excludes general national-standard GB text fonts (`gbenor`, `gbcbig`, `hztxt`,
/// `china`, `khz`) so generic GB drawings never misinterpret `%%130..134`.
fn is_confirmed_rebar_font_name(font_name: &str) -> bool {
    let fl = font_name.trim().to_ascii_lowercase();
    if fl.is_empty() {
        return false;
    }
    let stem = fl
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(&fl)
        .strip_suffix(".shx")
        .unwrap_or(&fl);
    stem.starts_with("tssd")
        || stem.starts_with("sjqy")
        || stem.starts_with("fsdb")
        || stem.contains("rebar")
        || stem.contains("钢筋")
}

/// Classify a font using glyph geometry first (when the `.shx` file is available via
/// `shx_registry`), falling back to the narrowed rebar-only filename whitelist otherwise.
pub fn classify_rebar_shx_font(
    font_name: &str,
    shx_registry: Option<&crate::shx_font::ShxFontRegistry>,
) -> RebarFontClassification {
    let trimmed = font_name.trim();
    if trimmed.is_empty() {
        return RebarFontClassification {
            is_rebar: false,
            inferred_by_name: false,
        };
    }
    if let Some(reg) = shx_registry {
        if let Some(font) = reg.get(trimmed) {
            return RebarFontClassification {
                is_rebar: font.is_rebar_font_by_glyph_geometry(),
                inferred_by_name: false,
            };
        }
    }
    if is_confirmed_rebar_font_name(trimmed) {
        RebarFontClassification {
            is_rebar: true,
            inferred_by_name: true,
        }
    } else {
        RebarFontClassification {
            is_rebar: false,
            inferred_by_name: false,
        }
    }
}

/// Returns `true` when `font_name` is a Chinese structural rebar SHX font (checking actual loaded
/// `.shx` glyph geometry first via `ShxFontRegistry::global_snapshot()`, then narrowed whitelist).
pub fn is_rebar_shx_font(font_name: &str) -> bool {
    let reg = crate::shx_font::ShxFontRegistry::global_snapshot();
    classify_rebar_shx_font(font_name, Some(&reg)).is_rebar
}

/// Returns `true` if `raw` contains any rebar private code escapes (`%%130..134` or `0x82..0x86`).
pub fn has_rebar_private_codes(raw: &str) -> bool {
    raw.contains("%%130")
        || raw.contains("%%131")
        || raw.contains("%%132")
        || raw.contains("%%133")
        || raw.contains("%%134")
        || raw.chars().any(|c| ('\u{0082}'..='\u{0086}').contains(&c))
}

/// Domain-specific AEC rebar SHX escape translation (`%%130..%%134` and raw `0x82..0x86`).
/// Activated ONLY when `is_rebar_shx_font(font_name)` holds; standard fonts pass through untouched
/// so the core kernel decodes `%%nnn` strictly via `$DWGCODEPAGE`.
pub fn decode_rebar_shx_codes(raw: &str, font_name: &str) -> String {
    if !is_rebar_shx_font(font_name) {
        return raw.to_string();
    }
    replace_rebar_private_codes(raw)
}

pub fn replace_rebar_private_codes(raw: &str) -> String {
    raw.replace("%%130", "Φ(Ⅰ)")
        .replace("%%131", "Φ(Ⅱ)")
        .replace("%%132", "Φ(Ⅲ)")
        .replace("%%133", "Φ(Ⅳ)")
        .replace("%%134", "Φ(R)")
        .replace('\u{0082}', "Φ(Ⅰ)")
        .replace('\u{0083}', "Φ(Ⅱ)")
        .replace('\u{0084}', "Φ(Ⅲ)")
        .replace('\u{0085}', "Φ(Ⅳ)")
        .replace('\u{0086}', "Φ(R)")
}

/// Hook registered into `decode_ctx::register_private_pua_decoder` so the core text decoder
/// stays strictly zero-import from `domains::aec`.
pub fn decode_rebar_private_codes_hook(
    raw: &str,
    font_name: &str,
    shx_registry: Option<&crate::shx_font::ShxFontRegistry>,
) -> Option<(String, bool)> {
    if !has_rebar_private_codes(raw) {
        return None;
    }
    let cls = classify_rebar_shx_font(font_name, shx_registry);
    if cls.is_rebar {
        crate::rule_telemetry::record_hit("aec.rebar_pua_decode");
        Some((replace_rebar_private_codes(raw), cls.inferred_by_name))
    } else {
        None
    }
}

/// Domain predicate for Chinese structural seismic-grade design notes (`v7_bridge` elicitation).
pub fn is_seismic_grade_note(raw: &str) -> bool {
    let hit = raw.contains("抗震等级") || raw.contains("抗震设防");
    if hit {
        crate::rule_telemetry::record_hit("aec.seismic_grade_note");
    }
    hit
}

// ============================================================================
// 1. Axis Grid Topology & Coordinate Locator
// ============================================================================

#[derive(Debug, Clone, Serialize)]
pub struct AxisLine {
    pub label: String,
    /// `"vertical"` (constant X, typically numbered 1..N) or `"horizontal"` (constant Y, typically A..Z)
    pub orientation: &'static str,
    /// Constant X (for vertical) or constant Y (for horizontal) in CAD units
    pub coord: f64,
    /// Span `[min, max]` along the perpendicular axis
    pub span: [f64; 2],
    pub layer: String,
    pub bubble_centers: Vec<[f64; 2]>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AxisIntersection {
    pub x_label: String,
    pub y_label: String,
    pub xy: [f64; 2],
}

#[derive(Debug, Clone, Serialize)]
pub struct AxisLocation {
    pub x_interval: String,
    pub x_ref: String,
    pub x_offset: f64,
    pub y_interval: String,
    pub y_ref: String,
    pub y_offset: f64,
    pub description: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ObliqueAxisLine {
    pub label: String,
    pub angle_deg: f64,
    pub p0: [f64; 2],
    pub p1: [f64; 2],
    pub layer: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ArcAxisLine {
    pub label: String,
    pub center: [f64; 2],
    pub radius: f64,
    pub start_angle_deg: f64,
    pub end_angle_deg: f64,
    pub layer: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AxisGrid {
    pub ok: bool,
    pub layout: String,
    pub x_axes: Vec<AxisLine>,
    pub y_axes: Vec<AxisLine>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub oblique_axes: Vec<ObliqueAxisLine>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arc_axes: Vec<ArcAxisLine>,
    pub intersections: Vec<AxisIntersection>,
    pub span_bbox: Option<[f64; 4]>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inferred_from_bubbles: bool,
    #[serde(flatten)]
    pub degradation: cad_kernel::DegradationMeta,
}

/// Floating-point noise floor for [`AxisGrid::locate_1d`]'s snap test, in ULPs of the compared
/// magnitude: enough to absorb a few roundings from clustering/averaging axis coords, far below
/// any drawing precision.
const LOCATE_NOISE_ULPS: f64 = 16.0;

/// The signed distance reported for an unsnapped axis location. Normally `r2`, but a non-zero
/// distance that `r2` would print as 0 keeps two significant digits instead, so an unsnapped
/// `<1` / `>1` / `1-2` location always carries a visible non-zero distance with its real sign.
fn reported_offset(d: f64) -> f64 {
    let rounded = r2(d);
    if rounded != 0.0 || d == 0.0 || !d.is_finite() {
        return rounded;
    }
    // Round through the decimal text so the result is the f64 nearest to e.g. `4.9e-3`.
    format!("{d:.1e}").parse().unwrap_or(d)
}

fn r2(v: f64) -> f64 {
    // Past ~1.8e306 `v * 100` overflows to ±inf although `v` is finite. Such a value is already
    // far coarser than 0.01 (its ulp is astronomically larger), so it is its own rounding:
    // finite in -> finite out, and NaN/±inf pass through unchanged as before.
    let scaled = v * 100.0;
    if scaled.is_finite() {
        scaled.round() / 100.0
    } else {
        v
    }
}

/// Normalize circled numbers (`①`..`⑳`) and whitespace into canonical uppercase axis tokens.
pub fn normalize_axis_label(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(trimmed.len());
    for ch in trimmed.chars() {
        match ch {
            '\u{2460}'..='\u{2473}' => {
                let n = (ch as u32) - 0x2460 + 1;
                out.push_str(&n.to_string());
            }
            'Ａ'..='Ｚ' => {
                let c = char::from_u32((ch as u32) - 0xFF21 + b'A' as u32).unwrap_or(ch);
                out.push(c);
            }
            'ａ'..='ｚ' => {
                let c = char::from_u32((ch as u32) - 0xFF41 + b'A' as u32).unwrap_or(ch);
                out.push(c);
            }
            '０'..='９' => {
                let c = char::from_u32((ch as u32) - 0xFF10 + b'0' as u32).unwrap_or(ch);
                out.push(c);
            }
            c if c.is_whitespace() => {}
            c => out.push(c.to_ascii_uppercase()),
        }
    }
    out
}

/// Returns true if a short string looks like an architectural/structural axis bubble label:
/// `1..999`, `A..ZZ`, `1/A`, `1/1`, `A/1`, `0A`, `01`.
fn is_valid_axis_label(norm: &str) -> bool {
    if norm.is_empty() || norm.len() > 7 {
        return false;
    }
    // Reject obvious non-axis words/symbols
    if norm.contains('.') || norm.contains(':') || norm.contains('=') || norm.contains('±') {
        return false;
    }
    if let Some((a, b)) = norm.split_once('/') {
        return !a.is_empty()
            && !b.is_empty()
            && a.len() <= 3
            && b.len() <= 3
            && a.chars().all(|c| c.is_ascii_alphanumeric())
            && b.chars().all(|c| c.is_ascii_alphanumeric());
    }
    // Pure integer 1..=999 (or 01..09)
    if norm.chars().all(|c| c.is_ascii_digit()) {
        return norm.len() <= 3;
    }
    // Pure uppercase letters A..ZZ (avoiding I, O rarely used, still allow 1-2 letters)
    if norm.chars().all(|c| c.is_ascii_uppercase()) {
        return norm.len() <= 2;
    }
    // Single prefix/suffix digit+letter like "0A", "1A", "A1" (length 2..=3)
    if norm.len() <= 3 && norm.chars().all(|c| c.is_ascii_alphanumeric()) {
        let digits = norm.chars().filter(|c| c.is_ascii_digit()).count();
        let letters = norm.chars().filter(|c| c.is_ascii_uppercase()).count();
        return digits > 0 && letters > 0 && digits + letters == norm.len();
    }
    false
}

/// True when `layer` carries an explicit non-axis annotation/dimension/planting token
/// (split on CAD layer delimiters so e.g. `STREET` is not caught by `TREE` and
/// `CONTEXT` / `SUBTEXT` are not caught by `TEXT`).
fn is_non_axis_layer_name(layer: &str) -> bool {
    let trimmed = layer.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.contains("标注")
        || trimmed.contains("尺寸")
        || trimmed.contains("乔木")
        || trimmed.contains("灌木")
    {
        return true;
    }
    trimmed
        .split(|c: char| {
            matches!(
                c,
                '-' | '_' | ' ' | '/' | '\\' | '|' | '.' | '(' | ')' | '（' | '）' | ':'
            )
        })
        .any(|tok| {
            matches!(
                tok.to_ascii_uppercase().as_str(),
                "DIM" | "DIMS" | "TEXT" | "TXT" | "TREE" | "TREES" | "PLANT" | "PLANTS" | "SHRUB"
            )
        })
}

fn is_axis_layer_or_linetype(layer: &str, linetype: &str) -> bool {
    let ly = layer.to_ascii_uppercase();
    let lt = linetype.to_ascii_lowercase();
    ly.contains("AXIS")
        || ly.contains("GRID")
        || ly.contains("DOTE")
        || ly.contains("轴")
        || lt.contains("center")
        || lt.contains("dashdot")
        || lt.contains("axis")
        || lt.contains("acad_iso08")
        || lt.contains("acad_iso10")
}

struct AxisBubble {
    center: [f64; 2],
    radius: f64,
    label: String,
    layer: String,
}

fn fit_polyline_as_arc(pts: &[[f64; 2]]) -> Option<([f64; 2], f64, f64, f64)> {
    let n = pts.len();
    if n < 6 {
        return None;
    }
    let a = pts[0];
    let b = pts[n / 2];
    let c = pts[n - 1];
    let chord = (c[0] - a[0]).hypot(c[1] - a[1]);
    if chord < 1e-4 {
        return None;
    }
    let sagitta = (((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])).abs()) / chord;
    if sagitta <= chord * 0.015 {
        return None;
    }
    let d = 2.0 * (a[0] * (b[1] - c[1]) + b[0] * (c[1] - a[1]) + c[0] * (a[1] - b[1]));
    if d.abs() < 1e-9 {
        return None;
    }
    let a2 = a[0] * a[0] + a[1] * a[1];
    let b2 = b[0] * b[0] + b[1] * b[1];
    let c2 = c[0] * c[0] + c[1] * c[1];
    let ux = (a2 * (b[1] - c[1]) + b2 * (c[1] - a[1]) + c2 * (a[1] - b[1])) / d;
    let uy = (a2 * (c[0] - b[0]) + b2 * (a[0] - c[0]) + c2 * (b[0] - a[0])) / d;
    if !ux.is_finite() || !uy.is_finite() {
        return None;
    }
    let r = (a[0] - ux).hypot(a[1] - uy);
    if !r.is_finite() || r < 1e-3 {
        return None;
    }
    let rad_tol = (r * 0.025).max(1e-3);
    if !pts
        .iter()
        .all(|p| ((p[0] - ux).hypot(p[1] - uy) - r).abs() <= rad_tol)
    {
        return None;
    }
    let ang0 = (a[1] - uy).atan2(a[0] - ux).to_degrees();
    let ang1 = (c[1] - uy).atan2(c[0] - ux).to_degrees();
    Some(([ux, uy], r, ang0, ang1))
}

#[allow(clippy::type_complexity)]
fn detect_bubbles_and_segments(
    ir: &RichSceneIR,
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
    pack: Option<&cad_plugin_api::RulePack>,
) -> (
    Vec<AxisBubble>,
    Vec<([f64; 2], [f64; 2], String, bool)>,
    Vec<([f64; 2], f64, f64, f64, [f64; 2], [f64; 2], String, bool)>,
) {
    let xf = |p: [f64; 2]| -> [f64; 2] {
        if do_rot {
            let (rx, ry) = rot_xy(p[0], p[1], cos_a, sin_a);
            [rx, ry]
        } else {
            p
        }
    };

    let mut circles: Vec<([f64; 2], f64, String)> = Vec::new();
    let mut labels: Vec<([f64; 2], String)> = Vec::new();
    let mut segs: Vec<([f64; 2], [f64; 2], String, bool)> = Vec::new();
    let mut arcs: Vec<([f64; 2], f64, f64, f64, [f64; 2], [f64; 2], String, bool)> = Vec::new();
    let mut seen_groups: HashSet<u32> = HashSet::new();

    for prim in &ir.primitives {
        match prim {
            RichPrimitive::Circle {
                center,
                radius,
                style,
                ..
            } => {
                if radius.is_finite() && *radius > 1e-4 {
                    let st = ir.styles.get(*style);
                    let layer = st.map(|s| s.layer_name.clone()).unwrap_or_default();
                    circles.push((xf(*center), *radius, layer));
                }
            }
            RichPrimitive::StrokePolyline {
                pts,
                closed,
                style,
                ..
            } => {
                let st = ir.styles.get(*style);
                let layer = st.map(|s| s.layer_name.clone()).unwrap_or_default();
                let lt = st.map(|s| s.linetype_name.as_str()).unwrap_or("");
                let aci = st.and_then(|s| match s.color {
                    crate::rich_ir::ResolvedColor::Aci(idx) => Some(idx as i16),
                    _ => None,
                });
                let lw_mm = st.and_then(|s| s.lineweight_mm_x100.map(|v| (v as f64) / 100.0));
                let sem_axis = pack
                    .and_then(|p| {
                        crate::rule_pack_ctx::resolve_semantic_layer(
                            p,
                            &layer,
                            aci,
                            lw_mm,
                            if lt.is_empty() { None } else { Some(lt) },
                            None,
                        )
                    })
                    .is_some_and(|s| {
                        s.eq_ignore_ascii_case("axis") || s.eq_ignore_ascii_case("grid")
                    });
                if sem_axis {
                    crate::rule_telemetry::record_hit("aec.semantic_layer_axis_override");
                }
                let hint = is_axis_layer_or_linetype(&layer, lt) || sem_axis;
                if *closed && pts.len() >= 12 {
                    // Check if tessellated circle (axis bubble written as closed polyline)
                    let xpts: Vec<[f64; 2]> = pts.iter().map(|&p| xf(p)).collect();
                    let (mut x0, mut y0, mut x1, mut y1) =
                        (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
                    for p in &xpts {
                        x0 = x0.min(p[0]);
                        y0 = y0.min(p[1]);
                        x1 = x1.max(p[0]);
                        y1 = y1.max(p[1]);
                    }
                    let w = x1 - x0;
                    let h = y1 - y0;
                    if w > 1e-4 && h > 1e-4 && (w / h - 1.0).abs() < 0.08 {
                        let cx = 0.5 * (x0 + x1);
                        let cy = 0.5 * (y0 + y1);
                        let r = 0.25 * (w + h);
                        let radial_ok = xpts.iter().all(|p| {
                            let d = (p[0] - cx).hypot(p[1] - cy);
                            (d - r).abs() <= r * 0.12
                        });
                        if radial_ok {
                            circles.push(([cx, cy], r, layer.clone()));
                            continue;
                        }
                    }
                }
                if !*closed && pts.len() >= 6 {
                    let xpts: Vec<[f64; 2]> = pts.iter().map(|&p| xf(p)).collect();
                    if let Some((center, radius, ang0, ang1)) = fit_polyline_as_arc(&xpts) {
                        arcs.push((
                            center,
                            radius,
                            ang0,
                            ang1,
                            xpts[0],
                            xpts[xpts.len() - 1],
                            layer.clone(),
                            hint,
                        ));
                    }
                }
                if pts.len() >= 2 {
                    for win in pts.windows(2) {
                        let a = xf(win[0]);
                        let b = xf(win[1]);
                        if (b[0] - a[0]).hypot(b[1] - a[1]) > 1e-4 {
                            segs.push((a, b, layer.clone(), hint));
                        }
                    }
                }
            }
            RichPrimitive::StrokeSegments(seg_data) => {
                let crate::rich_ir::StrokeSegmentsData {
                    segments, style, ..
                } = seg_data.as_ref();
                let st = ir.styles.get(*style);
                let layer = st.map(|s| s.layer_name.clone()).unwrap_or_default();
                let lt = st.map(|s| s.linetype_name.as_str()).unwrap_or("");
                let aci = st.and_then(|s| match s.color {
                    crate::rich_ir::ResolvedColor::Aci(idx) => Some(idx as i16),
                    _ => None,
                });
                let lw_mm = st.and_then(|s| s.lineweight_mm_x100.map(|v| (v as f64) / 100.0));
                let sem_axis = pack
                    .and_then(|p| {
                        crate::rule_pack_ctx::resolve_semantic_layer(
                            p,
                            &layer,
                            aci,
                            lw_mm,
                            if lt.is_empty() { None } else { Some(lt) },
                            None,
                        )
                    })
                    .is_some_and(|s| {
                        s.eq_ignore_ascii_case("axis") || s.eq_ignore_ascii_case("grid")
                    });
                if sem_axis {
                    crate::rule_telemetry::record_hit("aec.semantic_layer_axis_override");
                }
                let hint = is_axis_layer_or_linetype(&layer, lt) || sem_axis;
                for &(a, b) in segments {
                    let xa = xf(a);
                    let xb = xf(b);
                    if (xb[0] - xa[0]).hypot(xb[1] - xa[1]) > 1e-4 {
                        segs.push((xa, xb, layer.clone(), hint));
                    }
                }
            }
            RichPrimitive::PositionedText(pt_data) => {
                let crate::rich_ir::PositionedTextData {
                    text,
                    anchor_world,
                    is_label,
                    label_group,
                    group_full_text,
                    group_anchor_world,
                    ..
                } = pt_data.as_ref();
                if !*is_label {
                    continue;
                }
                if let Some(gid) = *label_group {
                    if !seen_groups.insert(gid) {
                        continue;
                    }
                }
                let raw = group_full_text.as_deref().unwrap_or(text.as_str());
                let norm = normalize_axis_label(raw);
                if is_valid_axis_label(&norm) {
                    let a = xf(group_anchor_world.unwrap_or(*anchor_world));
                    labels.push((a, norm));
                }
            }
            _ => {}
        }
    }

    // Spatial index over candidate axis labels
    let label_nodes: Vec<GeomWithData<[f64; 2], usize>> = labels
        .iter()
        .enumerate()
        .map(|(i, (pt, _))| GeomWithData::new(*pt, i))
        .collect();
    let label_tree = RTree::bulk_load(label_nodes);

    let mut bubbles = Vec::new();
    for (center, radius, layer) in circles {
        let search_r = radius * 1.35;
        let env = AABB::from_corners(
            [center[0] - search_r, center[1] - search_r],
            [center[0] + search_r, center[1] + search_r],
        );
        let best = label_tree
            .locate_in_envelope_intersecting(env)
            .filter_map(|node| {
                let (pt, ref txt) = labels[node.data];
                let d = (pt[0] - center[0]).hypot(pt[1] - center[1]);
                if d <= search_r {
                    Some((d, txt.clone()))
                } else {
                    None
                }
            })
            .min_by(|a, b| a.0.total_cmp(&b.0));
        if let Some((_, lbl)) = best {
            bubbles.push(AxisBubble {
                center,
                radius,
                label: lbl,
                layer,
            });
        }
    }

    (bubbles, segs, arcs)
}

fn cluster_axis_lines(
    mut raw: Vec<(f64, f64, f64, String, String, Vec<[f64; 2]>)>, // (coord, s0, s1, label, layer, bubbles)
    orientation: &'static str,
    merge_tol: f64,
) -> Vec<AxisLine> {
    // An axis is a constant-X/Y line: a non-finite coordinate is not a position, and letting it in
    // would break the "sorted, finite `coord`" invariant `AxisGrid::locate_1d`'s binary search and
    // side/interval comparisons rely on (NaN compares false everywhere).
    raw.retain(|r| r.0.is_finite());
    if raw.is_empty() {
        return Vec::new();
    }
    raw.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut merged: Vec<AxisLine> = Vec::new();
    for (coord, s0, s1, label, layer, bpts) in raw {
        let can_merge = merged.last().is_some_and(|prev| {
            (prev.coord - coord).abs() <= merge_tol
                && (prev.label == label || prev.label.is_empty() || label.is_empty())
        });
        if can_merge {
            if let Some(prev) = merged.last_mut() {
                prev.span[0] = prev.span[0].min(s0);
                prev.span[1] = prev.span[1].max(s1);
                if prev.label.is_empty() && !label.is_empty() {
                    prev.label = label;
                }
                for bp in bpts {
                    if !prev
                        .bubble_centers
                        .iter()
                        .any(|e| (e[0] - bp[0]).hypot(e[1] - bp[1]) <= merge_tol)
                    {
                        prev.bubble_centers.push(bp);
                    }
                }
            }
        } else {
            merged.push(AxisLine {
                label,
                orientation,
                coord: r2(coord),
                span: [r2(s0), r2(s1)],
                layer,
                bubble_centers: bpts,
            });
        }
    }
    merged
}

/// Extract structural/architectural `AxisGrid` from a `RichSceneIR` (plus optional TianZheng axis records).
pub fn extract_axis_grid_from_ir(
    ir: &RichSceneIR,
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
    tarch_axes: &[([f64; 2], [f64; 2], Option<String>, String)],
) -> AxisGrid {
    extract_axis_grid_from_ir_with_pack(ir, do_rot, cos_a, sin_a, tarch_axes, None)
}

/// Explicit-RulePack variant of [`extract_axis_grid_from_ir`] (zero TLS dependency).
pub fn extract_axis_grid_from_ir_with_pack(
    ir: &RichSceneIR,
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
    tarch_axes: &[([f64; 2], [f64; 2], Option<String>, String)],
    pack: Option<&cad_plugin_api::RulePack>,
) -> AxisGrid {
    let (bubbles, mut segs, arc_cands) =
        detect_bubbles_and_segments(ir, do_rot, cos_a, sin_a, pack);
    for (a, b, _lbl, ly) in tarch_axes {
        let xa = if do_rot {
            let (rx, ry) = rot_xy(a[0], a[1], cos_a, sin_a);
            [rx, ry]
        } else {
            *a
        };
        let xb = if do_rot {
            let (rx, ry) = rot_xy(b[0], b[1], cos_a, sin_a);
            [rx, ry]
        } else {
            *b
        };
        segs.push((xa, xb, ly.clone(), true));
    }

    // Compute drawing span for scale-adaptive thresholds
    let (mut gx0, mut gy0, mut gx1, mut gy1) =
        (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for &(a, b, _, _) in &segs {
        gx0 = gx0.min(a[0]).min(b[0]);
        gy0 = gy0.min(a[1]).min(b[1]);
        gx1 = gx1.max(a[0]).max(b[0]);
        gy1 = gy1.max(a[1]).max(b[1]);
    }
    for bub in &bubbles {
        gx0 = gx0.min(bub.center[0]);
        gy0 = gy0.min(bub.center[1]);
        gx1 = gx1.max(bub.center[0]);
        gy1 = gy1.max(bub.center[1]);
    }
    let span = if gx0.is_finite() {
        (gx1 - gx0).max(gy1 - gy0).max(1.0)
    } else {
        1.0
    };
    let min_axis_len = (span * 0.12).max(1.0);
    let median_bubble_r = if bubbles.is_empty() {
        span * 0.015
    } else {
        let mut rs: Vec<f64> = bubbles.iter().map(|b| b.radius).collect();
        rs.sort_by(|a, b| a.total_cmp(b));
        rs[rs.len() / 2]
    };
    let coord_tol = (median_bubble_r * 0.6).max(span * 0.002);
    let endpoint_tol = (median_bubble_r * 4.5).max(span * 0.03);

    // Collect vertical, horizontal, and oblique axis line candidates linked to bubbles (or on axis layer)
    let mut raw_v: Vec<(f64, f64, f64, String, String, Vec<[f64; 2]>)> = Vec::new();
    let mut raw_h: Vec<(f64, f64, f64, String, String, Vec<[f64; 2]>)> = Vec::new();
    let mut oblique_axes: Vec<ObliqueAxisLine> = Vec::new();

    for (a, b, layer, layer_hint) in &segs {
        if !*layer_hint && is_non_axis_layer_name(layer) {
            continue;
        }
        let dx = (b[0] - a[0]).abs();
        let dy = (b[1] - a[1]).abs();
        let len = dx.hypot(dy);
        if len < min_axis_len {
            continue;
        }
        if dx <= len * 0.008 {
            // Vertical axis line at x = xm
            let xm = 0.5 * (a[0] + b[0]);
            let y0 = a[1].min(b[1]);
            let y1 = a[1].max(b[1]);
            let mut matched_lbl = String::new();
            let mut matched_bubs = Vec::new();
            for bub in &bubbles {
                let near_x = (bub.center[0] - xm).abs() <= (bub.radius * 0.85).max(coord_tol);
                let near_end = (bub.center[1] - y0).abs() <= endpoint_tol
                    || (bub.center[1] - y1).abs() <= endpoint_tol;
                if near_x && near_end {
                    if matched_lbl.is_empty() {
                        matched_lbl = bub.label.clone();
                    }
                    matched_bubs.push(bub.center);
                }
            }
            if !matched_lbl.is_empty() {
                raw_v.push((xm, y0, y1, matched_lbl, layer.clone(), matched_bubs));
            } else if *layer_hint {
                // Keep TianZheng labeled axis if coordinate matches
                if let Some((_, _, Some(lbl), _)) = tarch_axes.iter().find(|(ta, tb, _, _)| {
                    (0.5 * (ta[0] + tb[0]) - xm).abs() <= coord_tol
                }) {
                    raw_v.push((xm, y0, y1, normalize_axis_label(lbl), layer.clone(), vec![]));
                }
            }
        } else if dy <= len * 0.008 {
            // Horizontal axis line at y = ym
            let ym = 0.5 * (a[1] + b[1]);
            let x0 = a[0].min(b[0]);
            let x1 = a[0].max(b[0]);
            let mut matched_lbl = String::new();
            let mut matched_bubs = Vec::new();
            for bub in &bubbles {
                let near_y = (bub.center[1] - ym).abs() <= (bub.radius * 0.85).max(coord_tol);
                let near_end = (bub.center[0] - x0).abs() <= endpoint_tol
                    || (bub.center[0] - x1).abs() <= endpoint_tol;
                if near_y && near_end {
                    if matched_lbl.is_empty() {
                        matched_lbl = bub.label.clone();
                    }
                    matched_bubs.push(bub.center);
                }
            }
            if !matched_lbl.is_empty() {
                raw_h.push((ym, x0, x1, matched_lbl, layer.clone(), matched_bubs));
            } else if *layer_hint {
                if let Some((_, _, Some(lbl), _)) = tarch_axes.iter().find(|(ta, tb, _, _)| {
                    (0.5 * (ta[1] + tb[1]) - ym).abs() <= coord_tol
                }) {
                    raw_h.push((ym, x0, x1, normalize_axis_label(lbl), layer.clone(), vec![]));
                }
            }
        } else {
            // Non-orthogonal / oblique axis line candidate linked to bubbles or labeled TianZheng axis
            let ux = (b[0] - a[0]) / len;
            let uy = (b[1] - a[1]) / len;
            let mut matched_lbl = String::new();
            for bub in &bubbles {
                let vx = bub.center[0] - a[0];
                let vy = bub.center[1] - a[1];
                let perp = (vx * uy - vy * ux).abs();
                let d0 = vx.hypot(vy);
                let d1 = (bub.center[0] - b[0]).hypot(bub.center[1] - b[1]);
                if perp <= (bub.radius * 0.85).max(coord_tol)
                    && (d0 <= endpoint_tol || d1 <= endpoint_tol)
                {
                    matched_lbl = bub.label.clone();
                    break;
                }
            }
            if matched_lbl.is_empty() && *layer_hint {
                if let Some((_, _, Some(lbl), _)) = tarch_axes.iter().find(|(ta, tb, _, _)| {
                    (ta[0] - a[0]).hypot(ta[1] - a[1]) <= coord_tol
                        || (tb[0] - b[0]).hypot(tb[1] - b[1]) <= coord_tol
                }) {
                    matched_lbl = normalize_axis_label(lbl);
                }
            }
            if !matched_lbl.is_empty() {
                let mut angle_deg = uy.atan2(ux).to_degrees().rem_euclid(180.0);
                if angle_deg >= 180.0 - 1e-4 {
                    angle_deg = 0.0;
                }
                let already = oblique_axes.iter().any(|ex| {
                    let adiff = (ex.angle_deg - angle_deg).abs();
                    let ad = adiff.min(180.0 - adiff);
                    ad < 1.5
                        && ex.label == matched_lbl
                        && (((a[0] - ex.p0[0]) * uy - (a[1] - ex.p0[1]) * ux).abs() <= coord_tol)
                });
                if !already {
                    oblique_axes.push(ObliqueAxisLine {
                        label: matched_lbl,
                        angle_deg: r2(angle_deg),
                        p0: [r2(a[0]), r2(a[1])],
                        p1: [r2(b[0]), r2(b[1])],
                        layer: layer.clone(),
                    });
                }
            }
        }
    }

    // Collect curved circular-arc axes linked to axis bubbles
    let mut arc_axes: Vec<ArcAxisLine> = Vec::new();
    for (center, radius, ang0, ang1, p_start, p_end, layer, hint) in &arc_cands {
        if !*hint && is_non_axis_layer_name(layer) {
            continue;
        }
        let sweep_rad = ((ang1 - ang0).rem_euclid(360.0)).to_radians();
        let arc_span = sweep_rad * radius;
        let chord = (p_end[0] - p_start[0]).hypot(p_end[1] - p_start[1]);
        // A nearly closed ring (> 180 deg arc whose endpoints meet within endpoint_tol)
        // is a closed symbol/canopy/callout circle, not an open curved grid axis.
        if sweep_rad > std::f64::consts::PI && chord <= endpoint_tol {
            continue;
        }
        if arc_span.max(chord) < min_axis_len * 0.25
        {
            continue;
        }
        let mut matched_lbl = String::new();
        for bub in &bubbles {
            let radial_err =
                ((bub.center[0] - center[0]).hypot(bub.center[1] - center[1]) - radius).abs();
            let d0 = (bub.center[0] - p_start[0]).hypot(bub.center[1] - p_start[1]);
            let d1 = (bub.center[0] - p_end[0]).hypot(bub.center[1] - p_end[1]);
            if radial_err <= (bub.radius * 0.9).max(coord_tol)
                && (d0 <= endpoint_tol || d1 <= endpoint_tol)
            {
                matched_lbl = bub.label.clone();
                break;
            }
        }
        if matched_lbl.is_empty() {
            continue;
        }
        let dup = arc_axes.iter().any(|ex| {
            ex.label == matched_lbl
                && (ex.center[0] - center[0]).hypot(ex.center[1] - center[1]) <= coord_tol
                && (ex.radius - radius).abs() <= coord_tol
        });
        if !dup {
            arc_axes.push(ArcAxisLine {
                label: matched_lbl,
                center: [r2(center[0]), r2(center[1])],
                radius: r2(*radius),
                start_angle_deg: r2(ang0.rem_euclid(360.0)),
                end_angle_deg: r2(ang1.rem_euclid(360.0)),
                layer: layer.clone(),
            });
        }
    }

    // Fallback when bubbles exist aligned in a row/column even if dashed axis lines were short/exploded:
    // ONLY enable for bubbles on an axis/grid layer (never ordinary detail/equipment callout circles).
    let mut inferred_from_bubbles = false;
    let axis_layer_bubbles: Vec<&AxisBubble> = bubbles
        .iter()
        .filter(|b| is_axis_layer_or_linetype(&b.layer, ""))
        .collect();
    if raw_v.is_empty() && axis_layer_bubbles.len() >= 2 {
        // Group axis-layer bubbles sharing similar Y (within 2*r) -> vertical X-axes
        let mut by_row: Vec<Vec<&AxisBubble>> = Vec::new();
        for &bub in &axis_layer_bubbles {
            if let Some(grp) = by_row
                .iter_mut()
                .find(|g| (g[0].center[1] - bub.center[1]).abs() <= bub.radius * 2.0)
            {
                grp.push(bub);
            } else {
                by_row.push(vec![bub]);
            }
        }
        if let Some(best_row) = by_row.into_iter().filter(|g| g.len() >= 2).max_by_key(|g| g.len()) {
            inferred_from_bubbles = true;
            for b in best_row {
                raw_v.push((
                    b.center[0],
                    gy0,
                    gy1,
                    b.label.clone(),
                    b.layer.clone(),
                    vec![b.center],
                ));
            }
        }
    }
    if raw_h.is_empty() && axis_layer_bubbles.len() >= 2 {
        // Group axis-layer bubbles sharing similar X (within 2*r) -> horizontal Y-axes
        let mut by_col: Vec<Vec<&AxisBubble>> = Vec::new();
        for &bub in &axis_layer_bubbles {
            if let Some(grp) = by_col
                .iter_mut()
                .find(|g| (g[0].center[0] - bub.center[0]).abs() <= bub.radius * 2.0)
            {
                grp.push(bub);
            } else {
                by_col.push(vec![bub]);
            }
        }
        if let Some(best_col) = by_col.into_iter().filter(|g| g.len() >= 2).max_by_key(|g| g.len()) {
            inferred_from_bubbles = true;
            for b in best_col {
                raw_h.push((
                    b.center[1],
                    gx0,
                    gx1,
                    b.label.clone(),
                    b.layer.clone(),
                    vec![b.center],
                ));
            }
        }
    }

    let x_axes = cluster_axis_lines(raw_v, "vertical", coord_tol);
    let y_axes = cluster_axis_lines(raw_h, "horizontal", coord_tol);

    let mut intersections = Vec::with_capacity(x_axes.len().saturating_mul(y_axes.len()).min(2500));
    for xa in &x_axes {
        for ya in &y_axes {
            if intersections.len() >= 2500 {
                break;
            }
            intersections.push(AxisIntersection {
                x_label: xa.label.clone(),
                y_label: ya.label.clone(),
                xy: [xa.coord, ya.coord],
            });
        }
    }

    for i in 0..oblique_axes.len() {
        if intersections.len() >= 2500 {
            break;
        }
        let ob = &oblique_axes[i];
        let a1 = [ob.p0[0], ob.p0[1]];
        let a2 = [ob.p1[0], ob.p1[1]];
        let dxa = a2[0] - a1[0];
        let dya = a2[1] - a1[1];
        for ob2 in oblique_axes.iter().skip(i + 1) {
            if intersections.len() >= 2500 {
                break;
            }
            let b1 = [ob2.p0[0], ob2.p0[1]];
            let b2 = [ob2.p1[0], ob2.p1[1]];
            let dxb = b2[0] - b1[0];
            let dyb = b2[1] - b1[1];
            let denom = dxa * dyb - dya * dxb;
            if denom.abs() <= 1e-6 {
                continue;
            }
            let t = ((b1[0] - a1[0]) * dyb - (b1[1] - a1[1]) * dxb) / denom;
            let u = ((b1[0] - a1[0]) * dya - (b1[1] - a1[1]) * dxa) / denom;
            if (-0.1..=1.1).contains(&t) && (-0.1..=1.1).contains(&u) {
                intersections.push(AxisIntersection {
                    x_label: ob.label.clone(),
                    y_label: ob2.label.clone(),
                    xy: [r2(a1[0] + t * dxa), r2(a1[1] + t * dya)],
                });
            }
        }
    }

    let span_bbox = if !x_axes.is_empty() && !y_axes.is_empty() {
        Some([
            x_axes[0].coord,
            y_axes[0].coord,
            x_axes[x_axes.len() - 1].coord,
            y_axes[y_axes.len() - 1].coord,
        ])
    } else if !oblique_axes.is_empty() || !arc_axes.is_empty() {
        Some([r2(gx0), r2(gy0), r2(gx1), r2(gy1)])
    } else {
        None
    };

    let mut degradation = cad_kernel::DegradationMeta::new();
    if inferred_from_bubbles {
        degradation.push("axis_lines_inferred_from_bubbles");
    }
    AxisGrid {
        ok: true,
        layout: ir.active_layout.clone(),
        x_axes,
        y_axes,
        oblique_axes,
        arc_axes,
        intersections,
        span_bbox,
        inferred_from_bubbles,
        degradation,
    }
}

impl AxisGrid {
    /// Rebuild `intersections` and `span_bbox` deterministically from the currently retained
    /// axis lists (used after `--bbox` / `--layer` filtering so derived grid metadata never stays stale).
    pub fn rebuild_intersections_and_span(&mut self) {
        self.intersections.clear();
        for xa in &self.x_axes {
            for ya in &self.y_axes {
                if self.intersections.len() >= 2500 {
                    break;
                }
                self.intersections.push(AxisIntersection {
                    x_label: xa.label.clone(),
                    y_label: ya.label.clone(),
                    xy: [xa.coord, ya.coord],
                });
            }
        }
        for i in 0..self.oblique_axes.len() {
            if self.intersections.len() >= 2500 {
                break;
            }
            let ob = &self.oblique_axes[i];
            let a1 = [ob.p0[0], ob.p0[1]];
            let a2 = [ob.p1[0], ob.p1[1]];
            let dxa = a2[0] - a1[0];
            let dya = a2[1] - a1[1];
            for ob2 in self.oblique_axes.iter().skip(i + 1) {
                if self.intersections.len() >= 2500 {
                    break;
                }
                let b1 = [ob2.p0[0], ob2.p0[1]];
                let b2 = [ob2.p1[0], ob2.p1[1]];
                let dxb = b2[0] - b1[0];
                let dyb = b2[1] - b1[1];
                let denom = dxa * dyb - dya * dxb;
                if denom.abs() <= 1e-6 {
                    continue;
                }
                let t = ((b1[0] - a1[0]) * dyb - (b1[1] - a1[1]) * dxb) / denom;
                let u = ((b1[0] - a1[0]) * dya - (b1[1] - a1[1]) * dxa) / denom;
                if (-0.1..=1.1).contains(&t) && (-0.1..=1.1).contains(&u) {
                    self.intersections.push(AxisIntersection {
                        x_label: ob.label.clone(),
                        y_label: ob2.label.clone(),
                        xy: [r2(a1[0] + t * dxa), r2(a1[1] + t * dya)],
                    });
                }
            }
        }
        self.span_bbox = if !self.x_axes.is_empty() && !self.y_axes.is_empty() {
            let mut x0 = f64::INFINITY;
            let mut x1 = f64::NEG_INFINITY;
            for xa in &self.x_axes {
                x0 = x0.min(xa.coord);
                x1 = x1.max(xa.coord);
            }
            let mut y0 = f64::INFINITY;
            let mut y1 = f64::NEG_INFINITY;
            for ya in &self.y_axes {
                y0 = y0.min(ya.coord);
                y1 = y1.max(ya.coord);
            }
            Some([x0, y0, x1, y1])
        } else if !self.oblique_axes.is_empty() || !self.arc_axes.is_empty() {
            let mut x0 = f64::INFINITY;
            let mut y0 = f64::INFINITY;
            let mut x1 = f64::NEG_INFINITY;
            let mut y1 = f64::NEG_INFINITY;
            for ob in &self.oblique_axes {
                for p in [ob.p0, ob.p1] {
                    x0 = x0.min(p[0]);
                    y0 = y0.min(p[1]);
                    x1 = x1.max(p[0]);
                    y1 = y1.max(p[1]);
                }
            }
            for aa in &self.arc_axes {
                x0 = x0.min(aa.center[0] - aa.radius);
                y0 = y0.min(aa.center[1] - aa.radius);
                x1 = x1.max(aa.center[0] + aa.radius);
                y1 = y1.max(aa.center[1] + aa.radius);
            }
            if x0.is_finite() && y0.is_finite() {
                Some([r2(x0), r2(y0), r2(x1), r2(y1)])
            } else {
                None
            }
        } else {
            None
        };
    }

    pub fn has_grid(&self) -> bool {
        !self.x_axes.is_empty()
            || !self.y_axes.is_empty()
            || !self.oblique_axes.is_empty()
            || !self.arc_axes.is_empty()
    }

    fn finite_offset(val: f64, ref_coord: f64) -> f64 {
        let diff = val - ref_coord;
        let finite = if diff.is_finite() {
            diff
        } else if val < ref_coord {
            -f64::MAX
        } else {
            f64::MAX
        };
        reported_offset(finite)
    }

    fn locate_1d_sorted(axes: &[&AxisLine], val: f64, snap_tol: f64) -> Option<(String, String, f64)> {
        if axes.is_empty() {
            return None;
        }
        let pos = axes.partition_point(|a| a.coord < val);
        let nearest = if pos == 0 {
            axes[0]
        } else if pos >= axes.len() {
            axes[axes.len() - 1]
        } else if (val - axes[pos - 1].coord).abs() <= (axes[pos].coord - val).abs() {
            axes[pos - 1]
        } else {
            axes[pos]
        };
        // Snapping is a purely geometric decision: the grid's snap tolerance, floored only by
        // floating-point noise at this magnitude (so a degenerate, zero-scale grid still treats
        // `0.1 + 0.2` as `0.3`). Display rounding (`r2`) must never decide where a point is.
        let d = val - nearest.coord;
        let noise = LOCATE_NOISE_ULPS * f64::EPSILON * val.abs().max(nearest.coord.abs());
        if d.abs() <= snap_tol.max(noise) {
            return Some((nearest.label.clone(), nearest.label.clone(), 0.0));
        }
        if val < axes[0].coord {
            return Some((
                format!("<{}", axes[0].label),
                axes[0].label.clone(),
                Self::finite_offset(val, axes[0].coord),
            ));
        }
        let last = axes[axes.len() - 1];
        if val > last.coord {
            return Some((
                format!(">{}", last.label),
                last.label.clone(),
                Self::finite_offset(val, last.coord),
            ));
        }
        let i = pos.saturating_sub(1).min(axes.len().saturating_sub(2));
        let (Some(lo), Some(hi)) = (axes.get(i), axes.get(i + 1)) else {
            return None;
        };
        Some((
            format!("{}-{}", lo.label, hi.label),
            lo.label.clone(),
            Self::finite_offset(val, lo.coord),
        ))
    }

    fn locate_1d(axes: &[AxisLine], val: f64, snap_tol: f64) -> Option<(String, String, f64)> {
        if axes.is_empty() || !val.is_finite() {
            return None;
        }
        // Normal extraction yields finite axes sorted ascending; handle manually constructed
        // grids containing unsorted or non-finite coords safely via a sorted finite view.
        let is_clean_sorted = axes.iter().all(|a| a.coord.is_finite())
            && axes.windows(2).all(|w| w[0].coord <= w[1].coord);
        if is_clean_sorted {
            let refs: Vec<&AxisLine> = axes.iter().collect();
            return Self::locate_1d_sorted(&refs, val, snap_tol);
        }
        let mut refs: Vec<&AxisLine> = axes.iter().filter(|a| a.coord.is_finite()).collect();
        refs.sort_by(|a, b| a.coord.total_cmp(&b.coord));
        Self::locate_1d_sorted(&refs, val, snap_tol)
    }

    /// Why [`Self::locate_point`] cannot resolve `(x, y)` on this grid, if it structurally
    /// cannot: a non-finite query point, or no finite Cartesian (X/Y) axis to measure against.
    /// `None` means the point is locatable.
    pub fn locate_unresolved_reason(&self, x: f64, y: f64) -> Option<&'static str> {
        if !x.is_finite() || !y.is_finite() {
            Some("坐标非有限值")
        } else if self
            .x_axes
            .iter()
            .chain(&self.y_axes)
            .any(|a| a.coord.is_finite())
        {
            None
        } else if self.has_grid() {
            Some("无正交轴，仅有斜轴或弧形轴")
        } else {
            Some("未识别到轴网")
        }
    }

    /// Locate any CAD `(x, y)` point on the extracted structural grid.
    pub fn locate_point(&self, x: f64, y: f64) -> Option<AxisLocation> {
        // Reject the whole query point, not just one direction: a NaN/inf X must not still
        // yield a Y-only location on a grid that happens to lack X axes.
        if self.locate_unresolved_reason(x, y).is_some() {
            return None;
        }
        let coord_span = self
            .span_bbox
            .map(|b| (b[2] - b[0]).abs().max((b[3] - b[1]).abs()))
            .unwrap_or_else(|| {
                let span = |axes: &[AxisLine]| axes.first().zip(axes.last())
                    .map_or(0., |(a,b)| (b.coord - a.coord).abs());
                span(&self.x_axes).max(span(&self.y_axes))
            });
        // A lone axis per Cartesian direction (X-only, Y-only, or one X crossing one Y) has no
        // coord spread, so its bbox is degenerate too; scale by the drawn axis length instead so
        // the snap tolerance does not collapse to zero.
        let grid_span = if coord_span.is_finite() && coord_span > 0.0 {
            coord_span
        } else {
            self.x_axes
                .iter()
                .chain(&self.y_axes)
                .map(|a| (a.span[1] - a.span[0]).abs())
                .filter(|len| len.is_finite())
                .fold(0.0, f64::max)
        };
        let snap_tol = grid_span * 0.002;

        let x_loc = Self::locate_1d(&self.x_axes, x, snap_tol);
        let y_loc = Self::locate_1d(&self.y_axes, y, snap_tol);
        // Offsets arrive already rounded by `reported_offset`; re-rounding here with `r2` would
        // print a sub-centimetre unsnapped distance as "+0".
        let fmt_off = |v: f64| -> String {
            if v >= 0.0 {
                format!("+{v}")
            } else {
                format!("{v}")
            }
        };
        let description = match (&x_loc, &y_loc) {
            (None, None) => return None,
            (Some((interval, axis, offset)), None) | (None, Some((interval, axis, offset))) => {
                if *offset == 0.0 {
                    format!("{interval}轴")
                } else {
                    format!("{interval}轴 (距{axis}轴 {})", fmt_off(*offset))
                }
            }
            (Some((x_interval, x_ref, x_offset)), Some((y_interval, y_ref, y_offset))) => {
                if *x_offset == 0.0 && *y_offset == 0.0 {
                    format!("{x_interval}轴交{y_interval}轴")
                } else {
                    format!(
                        "{x_interval}轴交{y_interval}轴 (距{x_ref}轴 {}, 距{y_ref}轴 {})",
                        fmt_off(*x_offset),
                        fmt_off(*y_offset)
                    )
                }
            }
        };
        // Keep the existing missing-axis sentinel in the structured fields only.
        let (x_interval, x_ref, x_offset) = x_loc.unwrap_or_else(|| ("?".into(), "?".into(), 0.0));
        let (y_interval, y_ref, y_offset) = y_loc.unwrap_or_else(|| ("?".into(), "?".into(), 0.0));
        Some(AxisLocation {
            x_interval,
            x_ref,
            x_offset,
            y_interval,
            y_ref,
            y_offset,
            description,
        })
    }
}

pub fn extract_axis_grid_rs(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
) -> Result<AxisGrid, String> {
    extract_axis_grid_rs_with_pack(path_str, layout_arg, auto_rotate, None)
}

pub fn extract_axis_grid_rs_with_pack(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    pack: Option<&cad_plugin_api::RulePack>,
) -> Result<AxisGrid, String> {
    let path = Path::new(path_str);
    let (doc, _probe, _hit) = load_cached_doc(path)?;
    extract_axis_grid_with_doc(&doc, path, layout_arg, auto_rotate, None, pack)
}

pub(crate) fn extract_axis_grid_with_doc(
    doc: &acadrust::CadDocument,
    path: &Path,
    layout_arg: &str,
    auto_rotate: bool,
    predecoded_tarch: Option<&crate::domains::tarch::TarchDecodeReport>,
    pack: Option<&cad_plugin_api::RulePack>,
) -> Result<AxisGrid, String> {
    crate::rule_telemetry::record_hit("aec.extract_axis_grid");
    let prepared = PreparedLayout::prepare(doc, path, layout_arg, auto_rotate, true)?;
    let span = prepared
        .smart_bbox
        .map(|b| (b.2 - b.0).abs().max((b.3 - b.1).abs()))
        .unwrap_or(1000.0);
    let opts = RichBuildOptions {
        px_per_unit: (1200.0 / span.max(1e-6)).max(1e-6),
        cull_bbox: None,
        view_span_world: span * 2.0,
        allow_subpixel_cull: false,
        allow_mega_guard: false,
        text_only: false,
        expand_complex_linetypes: false,
        generate_hatch_patterns: false,
        decode_rasters: false,
        shx_dir: None,
        layer_filter: None,
        include_nonplot: false,
        skip_acis_wireframe: false,
        shaded_3d_handles: None,
        allow_raster_lod: false,
    };
    let ir = build_rich_scene_ir_prepared(doc, path, &prepared, &opts);
    let do_rot = prepared.ucs_deg.abs() > 1.0;
    let rad = -prepared.ucs_deg.to_radians();
    let owned_tarch;
    let tarch = match predecoded_tarch {
        Some(t) => t,
        None => {
            owned_tarch = decode_tarch_entities(doc);
            &owned_tarch
        }
    };
    let tarch_axes: Vec<([f64; 2], [f64; 2], Option<String>, String)> = tarch
        .entities
        .iter()
        .filter(|e| e.kind == TarchEntityKind::Axis)
        .filter_map(|e| Some((e.start?, e.end?, e.label.clone(), e.layer.clone())))
        .collect();
    Ok(extract_axis_grid_from_ir_with_pack(
        &ir,
        do_rot,
        rad.cos(),
        rad.sin(),
        &tarch_axes,
        pack,
    ))
}

// ============================================================================
// 2. Schedule-vs-Plan Automatic Reconciliation (`cross-check`)
// ============================================================================

#[derive(Debug, Clone, Serialize)]
pub struct PlanOccurrence {
    pub source: &'static str, // "text" | "insert" | "tarch_opening"
    pub xy: [f64; 2],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub axis_location: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CrossCheckItem {
    pub code: String,
    pub table_title: String,
    pub table_qty: usize,
    pub plan_qty: usize,
    pub delta: isize,
    pub status: &'static str, // "match" | "plan_missing" | "plan_extra"
    pub plan_occurrences: Vec<PlanOccurrence>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CrossCheckReport {
    pub ok: bool,
    pub file: String,
    pub layout: String,
    pub schedule_tables_found: usize,
    pub items_checked: usize,
    pub matched: usize,
    pub plan_missing: usize,
    pub plan_extra: usize,
    pub items: Vec<CrossCheckItem>,
    /// Requested filters the plan occurrences could not honour: `"layer"` when a layer filter
    /// was given, since an occurrence carries no layer. Omitted when empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub filter_not_applied: Vec<&'static str>,
}

fn is_schedule_header_or_title(text: &str) -> bool {
    let up = text.to_ascii_uppercase();
    up.contains("门窗")
        || up.contains("门表")
        || up.contains("窗表")
        || up.contains("设备")
        || up.contains("材料")
        || up.contains("明细")
        || up.contains("图例")
        || up.contains("工程量")
        || up.contains("SCHEDULE")
        || up.contains("DOOR")
        || up.contains("WINDOW")
        || up.contains("EQUIPMENT")
        || up.contains("BOM")
        || up.contains("QUANTITY")
}

fn is_code_header(cell: &str) -> bool {
    let up = cell.trim().to_ascii_uppercase();
    up.contains("编号")
        || up.contains("代号")
        || up.contains("型号")
        || up.contains("类型")
        || up == "CODE"
        || up == "TAG"
        || up == "MARK"
        || up == "TYPE"
        || up == "ID"
        || up == "SYM"
        || up == "SYM."
        || up.contains("SYMBOL")
        || up == "REF"
        || up == "REF#"
        || up.contains("ITEM")
        || up.contains("DOOR NO")
        || up.contains("MARK")
}

fn is_qty_header(cell: &str) -> bool {
    let up = cell.trim().to_ascii_uppercase();
    up.contains("数量")
        || up.contains("合计")
        || up.contains("总数")
        || up.contains("个数")
        || up.contains("樘数")
        || up == "QTY"
        || up == "QTY."
        || up == "COUNT"
        || up == "TOTAL"
        || up == "NOS"
        || up.contains("QUANTITY")
}

fn is_summary_row_label(s: &str) -> bool {
    let up = s.trim().to_ascii_uppercase();
    up.is_empty()
        || up.contains("合计")
        || up.contains("总计")
        || up.contains("小计")
        || up.contains("TOTAL")
        || up.contains("SUM")
        || up.contains("备注")
        || up.contains("NOTE")
}

fn parse_positive_int_cell(cell: &str) -> Option<usize> {
    let trimmed = cell.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Extract leading numeric token cleanly and allow any pure unit label suffix (e.g. "12 pcs", "6套")
    // without depending on language-specific unit lists, while rejecting expressions like "12x24".
    let num_end = trimmed
        .char_indices()
        .take_while(|&(_, c)| c.is_ascii_digit() || c == '.')
        .map(|(i, c)| i + c.len_utf8())
        .last()?;
    let num_part = trimmed[..num_end].trim();
    let suffix = trimmed[num_end..].trim();
    if !suffix.is_empty()
        && suffix.chars().any(|c| {
            c.is_ascii_digit()
                || matches!(c, '.' | '-' | '/' | '×' | '*' | '=' | '%' | ':')
        })
    {
        return None;
    }
    if let Ok(n) = num_part.parse::<usize>() {
        return (n > 0 && n <= 100_000).then_some(n);
    }
    if let Ok(f) = num_part.parse::<f64>() {
        if f.is_finite() && f >= 1.0 && f <= 100_000.0 && (f - f.round()).abs() < 1e-6 {
            return Some(f.round() as usize);
        }
    }
    None
}

fn looks_like_schedule_code(s: &str) -> bool {
    let t = s.trim();
    if t.len() < 2 || t.len() > 20 || is_summary_row_label(t) {
        return false;
    }
    let has_alpha_or_cjk = t
        .chars()
        .any(|c| c.is_ascii_alphabetic() || ('\u{4E00}'..='\u{9FFF}').contains(&c));
    let has_digit = t.chars().any(|c| c.is_ascii_digit());
    has_alpha_or_cjk && has_digit
}

fn token_matches_code(haystack: &str, code_upper: &str) -> bool {
    let h = haystack.trim().to_ascii_uppercase();
    if h == code_upper {
        return true;
    }
    // Whole-token match so "M10" does NOT falsely match "M1021"
    let bytes = h.as_bytes();
    let needle = code_upper.as_bytes();
    if needle.is_empty() || bytes.len() < needle.len() {
        return false;
    }
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
    let mut start = 0usize;
    while let Some(rel) = h[start..].find(code_upper) {
        let pos = start + rel;
        let end = pos + needle.len();
        let left_ok = pos == 0 || !is_word(bytes[pos - 1]);
        let right_ok = end == bytes.len() || !is_word(bytes[end]);
        if left_ok && right_ok {
            return true;
        }
        start = pos + 1;
    }
    false
}

fn parse_schedule_rows(
    title: &str,
    rows: &[Vec<String>],
) -> Vec<(String, usize, String)> {
    // Schedule title / code / qty / summary headers are all lexicons, so the whole
    // schedule parse is off under `MAIYULAO_DISABLE_DOMAIN_LEXICONS=1`.
    if crate::domain_lexicons_disabled() || rows.len() < 2 {
        return Vec::new();
    }
    // Locate header row (within first 3 rows) containing code + qty column headers
    let mut header_idx = None;
    let mut code_cols: Vec<usize> = Vec::new();
    let mut qty_col = None;
    for (ri, row) in rows.iter().enumerate().take(3) {
        if let Some(qc) = row.iter().position(|c| is_qty_header(c)) {
            let c_cols: Vec<usize> = row
                .iter()
                .enumerate()
                .filter_map(|(ci, c)| (ci != qc && is_code_header(c)).then_some(ci))
                .collect();
            if !c_cols.is_empty() {
                header_idx = Some(ri);
                code_cols = c_cols;
                qty_col = Some(qc);
                break;
            }
        }
    }
    let (Some(hi), Some(qc)) = (header_idx, qty_col) else {
        return Vec::new();
    };
    let table_name = if !title.trim().is_empty() {
        title.trim().to_string()
    } else {
        rows.first()
            .and_then(|r| r.iter().find(|s| !s.trim().is_empty()))
            .cloned()
            .unwrap_or_else(|| "Schedule".to_string())
    };
    let explicit_schedule = is_schedule_header_or_title(&table_name);
    if !explicit_schedule && !code_cols.iter().any(|&cc| is_code_header(&rows[hi][cc])) {
        return Vec::new();
    }

    // Score candidate code columns (e.g. `SYM.` vs `REF#`) and pick the richest valid one;
    // on explicit schedule tables (`DOOR SCHEDULE` / `WINDOW SCHEDULE`), short numeric mark
    // symbols (`1`, `2`, `3`) are also valid schedule item codes.
    let mut best_items: Vec<(String, usize, String)> = Vec::new();
    for cc in code_cols {
        let mut items = Vec::new();
        for row in rows.iter().skip(hi + 1) {
            let Some(raw_code) = row.get(cc) else {
                continue;
            };
            let Some(raw_qty) = row.get(qc) else {
                continue;
            };
            let code = raw_code.trim();
            if is_summary_row_label(code) {
                continue;
            }
            let is_valid_code = looks_like_schedule_code(code)
                || (explicit_schedule
                    && !code.is_empty()
                    && code.len() <= 4
                    && code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
            if !is_valid_code {
                continue;
            }
            if let Some(qty) = parse_positive_int_cell(raw_qty) {
                items.push((code.to_string(), qty, table_name.clone()));
            }
        }
        if items.len() > best_items.len() {
            best_items = items;
        }
    }
    best_items
}

/// Automatically reconcile Door/Window/Equipment schedule tables against plan occurrences
/// (strictly excluding all table bounding boxes from plan counts).
pub fn cross_check_schedule_rs(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
) -> Result<CrossCheckReport, String> {
    cross_check_schedule_with_context(path_str, layout_arg, auto_rotate, None, None, None)
}

pub fn cross_check_schedule_rs_with_pack(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    pack: Option<&cad_plugin_api::RulePack>,
) -> Result<CrossCheckReport, String> {
    cross_check_schedule_with_context(path_str, layout_arg, auto_rotate, None, None, pack)
}

fn collect_schedule_items(
    inspect: &crate::InspectOutput,
) -> (usize, Vec<[f64; 4]>, Vec<(String, usize, String)>) {
    let mut schedule_bboxes: Vec<[f64; 4]> = Vec::new();
    let mut parsed_items: Vec<(String, usize, String)> = Vec::new();
    let mut schedule_tables_found = 0usize;
    for nt in &inspect.native_tables {
        let items = parse_schedule_rows(nt.table_title.as_deref().unwrap_or(""), &nt.grid);
        if !items.is_empty() {
            schedule_tables_found += 1;
            schedule_bboxes.push(nt.bbox);
            parsed_items.extend(items);
        }
    }
    for gt in &inspect.grid_tables {
        let items = parse_schedule_rows(gt.table_title.as_deref().unwrap_or(""), &gt.grid);
        if !items.is_empty() {
            schedule_tables_found += 1;
            schedule_bboxes.push(gt.bbox);
            parsed_items.extend(items);
        }
    }
    (schedule_tables_found, schedule_bboxes, parsed_items)
}

pub(crate) fn cross_check_schedule_with_context(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    precomputed_axis_grid: Option<&AxisGrid>,
    predecoded_tarch: Option<&crate::domains::tarch::TarchDecodeReport>,
    pack: Option<&cad_plugin_api::RulePack>,
) -> Result<CrossCheckReport, String> {
    crate::rule_telemetry::record_hit("aec.cross_check_schedule");
    // Reuse the request-scoped inspect (audit already computed it) instead of re-running it.
    let inspect = match crate::inspect_engine::request_cached_inspect(path_str, layout_arg, auto_rotate, false) {
        Some(ins) => ins,
        None => {
            let ins = std::sync::Arc::new(inspect_impl(path_str, layout_arg, auto_rotate)?);
            crate::inspect_engine::record_request_inspect(path_str, layout_arg, auto_rotate, false, &ins);
            ins
        }
    };
    let (schedule_tables_found, schedule_bboxes, parsed_items) = collect_schedule_items(&inspect);
    if parsed_items.is_empty() {
        return Ok(CrossCheckReport {
            ok: true,
            file: path_str.to_string(),
            layout: inspect.active_layout.clone(),
            schedule_tables_found,
            items_checked: 0,
            matched: 0,
            plan_missing: 0,
            plan_extra: 0,
            items: Vec::new(),
            filter_not_applied: Vec::new(),
        });
    }

    let owned_grid;
    let axis_grid: Option<&AxisGrid> = match precomputed_axis_grid {
        Some(g) => Some(g),
        None => {
            owned_grid = extract_axis_grid_rs_with_pack(path_str, layout_arg, auto_rotate, pack).ok();
            owned_grid.as_ref()
        }
    };
    let instances = list_block_instances_with_opts(
        path_str,
        layout_arg,
        &BlockInstanceQueryOpts {
            auto_rotate,
            ..BlockInstanceQueryOpts::default()
        },
    )
    .ok();
    let owned_tarch;
    let tarch: Option<&crate::domains::tarch::TarchDecodeReport> = match predecoded_tarch {
        Some(t) => Some(t),
        None => {
            owned_tarch = load_cached_doc(Path::new(path_str))
                .ok()
                .map(|(doc, _, _)| decode_tarch_entities(&doc));
            owned_tarch.as_ref()
        }
    };

    // Aggregate duplicate codes across multi-part schedules
    let mut by_code: HashMap<String, (String, usize, String)> = HashMap::new();
    let mut code_order: Vec<String> = Vec::new();
    for (code, qty, title) in parsed_items {
        let key = code.to_ascii_uppercase();
        if let Some(entry) = by_code.get_mut(&key) {
            entry.1 += qty;
        } else {
            code_order.push(key.clone());
            by_code.insert(key, (code, qty, title));
        }
    }

    let in_any_table = |x: f64, y: f64| -> bool {
        schedule_bboxes.iter().any(|b| {
            let pad = (b[2] - b[0]).abs().max((b[3] - b[1]).abs()) * 0.02;
            x >= b[0] - pad && x <= b[2] + pad && y >= b[1] - pad && y <= b[3] + pad
        })
    };

    let dedup_tol = inspect
        .bbox
        .as_ref()
        .map(|b| b.width.max(b.height) * 0.004)
        .unwrap_or(0.);

    let mut items = Vec::with_capacity(code_order.len());
    let (mut matched, mut plan_missing, mut plan_extra) = (0usize, 0usize, 0usize);

    for key in code_order {
        let Some((code, table_qty, table_title)) = by_code.get(&key) else {
            continue;
        };
        let mut occs: Vec<PlanOccurrence> = Vec::new();
        let mut push_dedup = |source: &'static str, x: f64, y: f64| {
            if in_any_table(x, y) {
                return;
            }
            if occs
                .iter()
                .any(|o| (o.xy[0] - x).hypot(o.xy[1] - y) <= dedup_tol)
            {
                return;
            }
            let axis_location = axis_grid
                .as_ref()
                .and_then(|g| g.locate_point(x, y))
                .map(|l| l.description);
            occs.push(PlanOccurrence {
                source,
                xy: [r2(x), r2(y)],
                axis_location,
            });
        };

        // 1. Block INSERTs & ATTRIBs outside schedule tables
        if let Some(ref insts) = instances {
            for ins in &insts.instances {
                let hit_blk = token_matches_code(&ins.block_name, &key);
                let hit_attr = ins
                    .attribs
                    .values()
                    .any(|v| token_matches_code(v, &key));
                if hit_blk || hit_attr {
                    push_dedup("insert", ins.x, ins.y);
                }
            }
        }
        // 2. TianZheng TCH_OPENING decoded labels outside schedule tables
        if let Some(ref tr) = tarch {
            for te in &tr.entities {
                if te.kind == TarchEntityKind::Opening {
                    if let (Some(c), Some(lbl)) = (te.center, te.label.as_deref()) {
                        if token_matches_code(lbl, &key) {
                            push_dedup("tarch_opening", c[0], c[1]);
                        }
                    }
                }
            }
        }
        // 3. Plan TEXT / MTEXT tags outside schedule tables.
        // For pure-numeric short codes (1..=4 digits, #8.5), require exact whole-text match
        // (never match `"1"` inside `"1. ALL DIMENSIONS IN MM"`) and exclude axis-grid bubbles.
        let is_short_numeric_code = key.len() <= 4 && key.chars().all(|c| c.is_ascii_digit());
        let axis_bubble_pts: Vec<[f64; 2]> = if is_short_numeric_code {
            axis_grid
                .as_ref()
                .map(|g| {
                    let mut pts = Vec::new();
                    for ax in g.x_axes.iter().chain(g.y_axes.iter()) {
                        if normalize_axis_label(&ax.label).eq_ignore_ascii_case(&key) {
                            pts.extend(ax.bubble_centers.iter().copied());
                        }
                    }
                    pts
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        for t in &inspect.texts {
            if is_short_numeric_code {
                let trimmed = t.text.trim();
                if !trimmed.eq_ignore_ascii_case(&key) {
                    continue;
                }
                let bubble_tol = (dedup_tol * 4.0).max(t.height.abs() * 3.0).max(1e-3);
                let is_axis_bubble = axis_bubble_pts
                    .iter()
                    .any(|bp| (bp[0] - t.cx).hypot(bp[1] - t.cy) <= bubble_tol);
                if is_axis_bubble {
                    continue;
                }
                push_dedup("text", t.cx, t.cy);
            } else if token_matches_code(&t.text, &key) {
                push_dedup("text", t.cx, t.cy);
            }
        }

        let plan_qty = occs.len();
        let delta = (plan_qty as isize) - (*table_qty as isize);
        let status = if delta == 0 {
            matched += 1;
            "match"
        } else if delta < 0 {
            plan_missing += 1;
            "plan_missing"
        } else {
            plan_extra += 1;
            "plan_extra"
        };
        items.push(CrossCheckItem {
            code: code.clone(),
            table_title: table_title.clone(),
            table_qty: *table_qty,
            plan_qty,
            delta,
            status,
            plan_occurrences: occs,
        });
    }

    Ok(CrossCheckReport {
        ok: true,
        file: path_str.to_string(),
        layout: inspect.active_layout.clone(),
        schedule_tables_found,
        items_checked: items.len(),
        matched,
        plan_missing,
        plan_extra,
        items,
        filter_not_applied: Vec::new(),
    })
}

// ============================================================================
// 3. Multi-Discipline Axis-Aligned Overlay Check (`overlay-check`)
// ============================================================================

#[derive(Debug, Clone, Serialize)]
pub struct OverlayAlignmentEntry {
    pub file: String,
    pub layout: String,
    pub aligned: bool,
    pub matched_intersections: usize,
    pub scale: Option<f64>,
    pub rotation_deg: Option<f64>,
    pub translation: Option<[f64; 2]>,
    pub rms_error: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alignment_unavailable_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OverlayClashItem {
    pub base_layer: String,
    pub other_file: String,
    pub other_layer: String,
    pub xy: [f64; 2],
    pub bbox: [f64; 4],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub axis_location: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OverlayCheckReport {
    pub ok: bool,
    pub base_file: String,
    pub base_axes: [usize; 2],
    pub alignments: Vec<OverlayAlignmentEntry>,
    pub total_clashes: usize,
    pub clashes_truncated: bool,
    pub clashes: Vec<OverlayClashItem>,
    #[serde(flatten)]
    pub degradation: cad_kernel::DegradationMeta,
}

fn fit_helmert_2d(pairs: &[([f64; 2], [f64; 2])]) -> Option<(f64, f64, f64, f64, f64)> {
    if pairs.len() < 2 {
        return None;
    }
    let n = pairs.len() as f64;
    let (mut pmx, mut pmy, mut qmx, mut qmy) = (0.0, 0.0, 0.0, 0.0);
    for &(p, q) in pairs {
        pmx += p[0];
        pmy += p[1];
        qmx += q[0];
        qmy += q[1];
    }
    pmx /= n;
    pmy /= n;
    qmx /= n;
    qmy /= n;

    let (mut den, mut na, mut nb) = (0.0, 0.0, 0.0);
    for &(p, q) in pairs {
        let dpx = p[0] - pmx;
        let dpy = p[1] - pmy;
        let dqx = q[0] - qmx;
        let dqy = q[1] - qmy;
        den += dpx * dpx + dpy * dpy;
        na += dpx * dqx + dpy * dqy;
        nb += dpx * dqy - dpy * dqx;
    }
    if den <= 1e-12 {
        return None;
    }
    let a = na / den;
    let b = nb / den;
    let tx = qmx - (a * pmx - b * pmy);
    let ty = qmy - (b * pmx + a * pmy);
    let mut sq = 0.0;
    for &(p, q) in pairs {
        let rx = a * p[0] - b * p[1] + tx;
        let ry = b * p[0] + a * p[1] + ty;
        sq += (rx - q[0]).powi(2) + (ry - q[1]).powi(2);
    }
    Some((a, b, tx, ty, (sq / n).sqrt()))
}

fn collect_geometry_boxes(
    ir: &RichSceneIR,
    layers: &[String],
    transform: Option<(f64, f64, f64, f64)>,
) -> Vec<([f64; 4], String)> {
    let layer_set: HashSet<String> = layers.iter().map(|s| s.to_ascii_lowercase()).collect();
    let mut out = Vec::new();
    for prim in &ir.primitives {
        if matches!(prim, RichPrimitive::PositionedText(_)) {
            continue;
        }
        let Some(wb) = prim.world_bbox() else {
            continue;
        };
        let layer = ir
            .styles
            .get(prim.style_id())
            .map(|s| s.layer_name.clone())
            .unwrap_or_default();
        if !layer_set.is_empty() && !layer_set.contains(&layer.to_ascii_lowercase()) {
            continue;
        }
        let bb = if let Some((a, b, tx, ty)) = transform {
            let corners = [
                [wb[0], wb[1]],
                [wb[2], wb[1]],
                [wb[2], wb[3]],
                [wb[0], wb[3]],
            ];
            let (mut x0, mut y0, mut x1, mut y1) =
                (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
            for [cx, cy] in corners {
                let rx = a * cx - b * cy + tx;
                let ry = b * cx + a * cy + ty;
                x0 = x0.min(rx);
                y0 = y0.min(ry);
                x1 = x1.max(rx);
                y1 = y1.max(ry);
            }
            [x0, y0, x1, y1]
        } else {
            wb
        };
        out.push((bb, layer));
    }
    out
}

/// Bundled options for [`overlay_check_rs_with_pack`].
pub struct OverlayCheckOpts<'a> {
    pub files: &'a [String],
    pub layout_arg: &'a str,
    pub auto_rotate: bool,
    pub base_layers: &'a [String],
    pub other_layers: &'a [String],
    pub clash_tol: f64,
    pub limit: usize,
    pub pack: Option<&'a cad_plugin_api::RulePack>,
}

/// Align 2..N discipline drawings by shared structural grid intersections and detect
/// cross-discipline spatial overlaps in the base drawing's coordinate frame.
pub fn overlay_check_rs(
    files: &[String],
    layout_arg: &str,
    auto_rotate: bool,
    base_layers: &[String],
    other_layers: &[String],
    clash_tol: f64,
    limit: usize,
) -> Result<OverlayCheckReport, String> {
    overlay_check_rs_with_pack(&OverlayCheckOpts {
        files,
        layout_arg,
        auto_rotate,
        base_layers,
        other_layers,
        clash_tol,
        limit,
        pack: None,
    })
}

pub fn overlay_check_rs_with_pack(
    opts: &OverlayCheckOpts<'_>,
) -> Result<OverlayCheckReport, String> {
    let OverlayCheckOpts {
        files,
        layout_arg,
        auto_rotate,
        base_layers,
        other_layers,
        clash_tol,
        limit,
        pack,
    } = *opts;
    if files.len() < 2 {
        return Err("InvalidArgs: overlay-check requires at least 2 CAD files".to_string());
    }

    let load_ir_and_grid = |p_str: &str| -> Result<(RichSceneIR, AxisGrid), String> {
        let p = Path::new(p_str);
        let (doc, _, _) = load_cached_doc(p)?;
        let prepared = PreparedLayout::prepare(&doc, p, layout_arg, auto_rotate, true)?;
        let span = prepared
            .smart_bbox
            .map(|b| (b.2 - b.0).abs().max((b.3 - b.1).abs()))
            .unwrap_or(1000.0);
        let opts = RichBuildOptions {
            px_per_unit: (1200.0 / span.max(1e-6)).max(1e-6),
            cull_bbox: None,
            view_span_world: span * 2.0,
            allow_subpixel_cull: false,
            allow_mega_guard: false,
            text_only: false,
            expand_complex_linetypes: false,
            generate_hatch_patterns: false,
            decode_rasters: false,
            shx_dir: None,
            layer_filter: None,
            include_nonplot: false,
            skip_acis_wireframe: false,
        shaded_3d_handles: None,
        allow_raster_lod: false,
        };
        let ir = build_rich_scene_ir_prepared(&doc, p, &prepared, &opts);
        let do_rot = prepared.ucs_deg.abs() > 1.0;
        let rad = -prepared.ucs_deg.to_radians();
        let grid = extract_axis_grid_from_ir_with_pack(&ir, do_rot, rad.cos(), rad.sin(), &[], pack);
        Ok((ir, grid))
    };

    let (base_ir, base_grid) = load_ir_and_grid(&files[0])?;
    let base_inter_map: HashMap<(String, String), [f64; 2]> = base_grid
        .intersections
        .iter()
        .map(|it| ((it.x_label.clone(), it.y_label.clone()), it.xy))
        .collect();

    let base_boxes = collect_geometry_boxes(&base_ir, base_layers, None);
    let base_tree_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = base_boxes
        .iter()
        .enumerate()
        .map(|(i, (bb, _))| {
            GeomWithData::new(Rectangle::from_corners([bb[0], bb[1]], [bb[2], bb[3]]), i)
        })
        .collect();
    let base_tree = RTree::bulk_load(base_tree_items);

    let mut alignments = Vec::new();
    let mut clashes = Vec::new();
    let mut degraded_reasons = Vec::new();
    let mut total_clashes = 0usize;
    let max_clashes = if limit == 0 { 500 } else { limit.min(2000) };
    let tol = clash_tol.max(0.0);

    for other_file in &files[1..] {
        let (other_ir, other_grid) = load_ir_and_grid(other_file)?;
        let mut pairs: Vec<([f64; 2], [f64; 2])> = Vec::new();
        for it in &other_grid.intersections {
            if let Some(&base_xy) = base_inter_map.get(&(it.x_label.clone(), it.y_label.clone())) {
                pairs.push((it.xy, base_xy));
            }
        }
        let fit = fit_helmert_2d(&pairs);
        let (xform, entry) = if let Some((a, b, tx, ty, rms)) = fit {
            let scale = a.hypot(b);
            let rot_deg = b.atan2(a).to_degrees();
            (
                Some((a, b, tx, ty)),
                OverlayAlignmentEntry {
                    file: other_file.clone(),
                    layout: other_grid.layout.clone(),
                    aligned: true,
                    matched_intersections: pairs.len(),
                    scale: Some((scale * 10000.0).round() / 10000.0),
                    rotation_deg: Some(r2(rot_deg)),
                    translation: Some([r2(tx), r2(ty)]),
                    rms_error: Some((rms * 10000.0).round() / 10000.0),
                    alignment_unavailable_reason: None,
                },
            )
        } else {
            degraded_reasons.push(format!(
                "overlay_alignment_failed({}: matched_intersections={})",
                other_file,
                pairs.len()
            ));
            (
                None,
                OverlayAlignmentEntry {
                    file: other_file.clone(),
                    layout: other_grid.layout.clone(),
                    aligned: false,
                    matched_intersections: pairs.len(),
                    scale: None,
                    rotation_deg: None,
                    translation: None,
                    rms_error: None,
                    alignment_unavailable_reason: Some("insufficient_shared_axis_intersections".to_string()),
                },
            )
        };
        let is_aligned = entry.aligned;
        alignments.push(entry);
        if !is_aligned {
            // Do NOT fabricate clashes by comparing unaligned raw coordinates as if they shared a WCS.
            continue;
        }

        let other_boxes = collect_geometry_boxes(&other_ir, other_layers, xform);
        for (obb, olay) in other_boxes {
            let env = AABB::from_corners([obb[0] - tol, obb[1] - tol], [obb[2] + tol, obb[3] + tol]);
            for hit in base_tree.locate_in_envelope_intersecting(env) {
                let (bbb, ref blay) = base_boxes[hit.data];
                let ix0 = obb[0].max(bbb[0]);
                let iy0 = obb[1].max(bbb[1]);
                let ix1 = obb[2].min(bbb[2]);
                let iy1 = obb[3].min(bbb[3]);
                if ix1 + tol >= ix0 && iy1 + tol >= iy0 {
                    total_clashes += 1;
                    if clashes.len() < max_clashes {
                        let cx = 0.5 * (ix0 + ix1);
                        let cy = 0.5 * (iy0 + iy1);
                        let axis_location =
                            base_grid.locate_point(cx, cy).map(|l| l.description);
                        clashes.push(OverlayClashItem {
                            base_layer: blay.clone(),
                            other_file: other_file.clone(),
                            other_layer: olay.clone(),
                            xy: [r2(cx), r2(cy)],
                            bbox: [r2(ix0), r2(iy0), r2(ix1), r2(iy1)],
                            axis_location,
                        });
                    }
                }
            }
        }
    }

    let clashes_truncated = total_clashes > clashes.len();
    Ok(OverlayCheckReport {
        ok: true,
        base_file: files[0].clone(),
        base_axes: [base_grid.x_axes.len(), base_grid.y_axes.len()],
        alignments,
        total_clashes,
        clashes_truncated,
        clashes,
        degradation: cad_kernel::DegradationMeta::from_reasons(degraded_reasons),
    })
}

/// Read-only `DomainAnalyzer` plugin for AEC (Architecture / Structural / MEP) semantics.
#[derive(Debug, Default, Clone, Copy)]
pub struct AecDomainAnalyzer;

impl AecDomainAnalyzer {
    fn detect_evidence(
        &self,
        scene: &cad_plugin_api::SceneSummaryView,
    ) -> cad_plugin_api::TieredDetection {
        use cad_plugin_api::EvidenceTier;
        let has_aec_class = scene.custom_classes.iter().any(|c| {
            let u = c.to_ascii_uppercase();
            u.starts_with("TCH_") || u.starts_with("AEC_")
        });
        let has_structural_note = scene.calibrating_dim_stats.has_seismic_grade_note
            || scene.calibrating_dim_stats.has_concrete_grade_note;
        let has_wall_pairs = scene
            .zero_layer_style_histogram
            .iter()
            .any(|c| c.parallel_pair_ratio >= 0.45);
        let has_doorway_gaps = scene.gap_histogram.iter().any(|b| {
            b.count >= 2
                && scene
                    .median_text_height
                    .is_some_and(|h| h > 0. && b.gap_min >= 3. * h)
        });
        let has_aec_layer = !crate::domain_lexicons_disabled()
            && scene.layer_distribution.keys().any(|ly| {
                let u = ly.to_ascii_uppercase();
                u.contains("WALL")
                    || u.contains("AXIS")
                    || u.contains("DOTE")
                    || u.contains("DOOR")
                    || u.contains("WINDOW")
                    || u.starts_with("A-")
                    || u.starts_with("S-")
                    || u.starts_with("M-")
            });
        cad_plugin_api::TieredDetection::from_signals(&[
            (EvidenceTier::StrongStructural, "aec.custom_class", has_aec_class),
            (EvidenceTier::GeometricAnnotation, "aec.wall_parallel_pairs", has_wall_pairs),
            (EvidenceTier::GeometricAnnotation, "aec.doorway_gaps", has_doorway_gaps),
            (EvidenceTier::GeometricAnnotation, "aec.structural_grade_note", has_structural_note),
            (EvidenceTier::AuxiliaryMetadata, "aec.discipline_layer_lexicon", has_aec_layer),
        ])
    }
}

impl cad_plugin_api::DomainAnalyzer for AecDomainAnalyzer {
    fn domain_id(&self) -> &'static str {
        "aec"
    }

    fn auto_detect_score(&self, scene: &cad_plugin_api::SceneSummaryView) -> f32 {
        self.detect_evidence(scene).confidence()
    }

    fn analyze(
        &self,
        scene: &cad_plugin_api::SceneSummaryView,
        pack: &cad_plugin_api::RulePack,
        _elicit: &mut cad_plugin_api::ElicitationCollector,
    ) -> cad_plugin_api::DomainAnalysisReport {
        crate::rule_telemetry::record_hit("aec.domain_analyzer");
        let evidence = self.detect_evidence(scene);
        cad_plugin_api::DomainAnalysisReport::Aec(cad_plugin_api::AecAnalysisReport {
            score: evidence.confidence(),
            has_seismic_grade_note: scene.calibrating_dim_stats.has_seismic_grade_note,
            has_concrete_grade_note: scene.calibrating_dim_stats.has_concrete_grade_note,
            semantic_layers_configured: pack.semantic_layers.keys().cloned().collect(),
            zero_layer_ratio: scene.zero_layer_ratio(),
            matched_signals: evidence.signal_names(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{Arc, Circle, Line, Table, Text};
    use acadrust::{CadDocument, DxfWriter, EntityType, Vector3};
    use std::fs;

    fn add_axis_grid(doc: &mut CadDocument, ox: f64, oy: f64, scale: f64) {
        // Vertical axes 1, 2, 3 at x = 0, 6000, 12000 (scaled)
        for (lbl, x) in [("1", 0.0), ("2", 6000.0), ("3", 12000.0)] {
            let wx = ox + x * scale;
            let mut ln = Line::from_coords(wx, oy - 1000.0 * scale, 0.0, wx, oy + 9000.0 * scale, 0.0);
            ln.common.layer = "AXIS".to_string();
            doc.add_entity(EntityType::Line(ln)).unwrap();
            let mut c = Circle::from_coords(wx, oy - 1400.0 * scale, 0.0, 400.0 * scale);
            c.common.layer = "AXIS".to_string();
            doc.add_entity(EntityType::Circle(c)).unwrap();
            let mut t = Text::with_value(lbl.to_string(), Vector3::new(wx, oy - 1400.0 * scale, 0.0))
                .with_height(300.0 * scale);
            t.common.layer = "AXIS".to_string();
            doc.add_entity(EntityType::Text(Box::new(t))).unwrap();
        }
        // Horizontal axes A, B, C at y = 0, 4000, 8000 (scaled)
        for (lbl, y) in [("A", 0.0), ("B", 4000.0), ("C", 8000.0)] {
            let wy = oy + y * scale;
            let mut ln = Line::from_coords(ox - 1000.0 * scale, wy, 0.0, ox + 13000.0 * scale, wy, 0.0);
            ln.common.layer = "AXIS".to_string();
            doc.add_entity(EntityType::Line(ln)).unwrap();
            let mut c = Circle::from_coords(ox - 1400.0 * scale, wy, 0.0, 400.0 * scale);
            c.common.layer = "AXIS".to_string();
            doc.add_entity(EntityType::Circle(c)).unwrap();
            let mut t = Text::with_value(lbl.to_string(), Vector3::new(ox - 1400.0 * scale, wy, 0.0))
                .with_height(300.0 * scale);
            t.common.layer = "AXIS".to_string();
            doc.add_entity(EntityType::Text(Box::new(t))).unwrap();
        }
    }

    #[test]
    fn test_axis_grid_locate_and_schedule_cross_check_and_overlay() {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let arch_p = std::env::temp_dir().join(format!("cadpeek_aec_arch_{ts}.dxf"));
        let mep_p = std::env::temp_dir().join(format!("cadpeek_aec_mep_{ts}.dxf"));

        // 1. Architecture drawing with 3x3 grid + Door/Window ACAD_TABLE + plan markers + structural beam
        let mut arch = CadDocument::new();
        add_axis_grid(&mut arch, 0.0, 0.0, 1.0);

        let mut beam = Line::from_coords(3000.0, 4000.0, 0.0, 9000.0, 4000.0, 0.0);
        beam.common.layer = "S-BEAM".to_string();
        arch.add_entity(EntityType::Line(beam)).unwrap();

        // Schedule table at (20000, 6000) claiming: M1021=2, C1518=2, FM1221=1
        let mut tb = Table::new(Vector3::new(20000.0, 6000.0, 0.0), 4, 3);
        for col in &mut tb.columns {
            col.width = 2000.0;
        }
        for row in &mut tb.rows {
            row.height = 600.0;
        }
        for (ri, vals) in [
            ["编号", "规格", "数量"],
            ["M1021", "1000x2100", "2"],
            ["C1518", "1500x1800", "2"],
            ["FM1221", "1200x2100", "1"],
        ]
        .iter()
        .enumerate()
        {
            for (ci, v) in vals.iter().enumerate() {
                tb.set_cell_text(ri, ci, *v);
            }
        }
        arch.add_entity(EntityType::Table(Box::new(tb))).unwrap();

        // Plan tags: 2x M1021 (match), 1x C1518 (missing 1), 2x FM1221 (extra 1)
        for (txt, x, y) in [
            ("M1021", 2000.0, 1000.0),
            ("M1021", 8000.0, 1000.0),
            ("C1518", 7200.0, 4600.0),
            ("FM1221", 3000.0, 6000.0),
            ("FM1221", 9000.0, 6000.0),
        ] {
            arch.add_entity(EntityType::Text(
                Box::new(Text::with_value(txt.to_string(), Vector3::new(x, y, 0.0)).with_height(250.0)),
            ))
            .unwrap();
        }
        DxfWriter::new(&arch).write_to_file(&arch_p).unwrap();

        // Verify AxisGrid extraction & point location
        let grid = extract_axis_grid_rs(arch_p.to_str().unwrap(), "Model", false).unwrap();
        assert_eq!(grid.x_axes.len(), 3, "x_axes={:?}", grid.x_axes);
        assert_eq!(grid.y_axes.len(), 3, "y_axes={:?}", grid.y_axes);
        assert_eq!(grid.intersections.len(), 9);
        let loc = grid.locate_point(7200.0, 4600.0).unwrap();
        assert_eq!(loc.x_interval, "2-3");
        assert_eq!(loc.y_interval, "B-C");
        assert!((loc.x_offset - 1200.0).abs() < 1.0);
        assert!((loc.y_offset - 600.0).abs() < 1.0);
        assert!(loc.description.contains("2-3轴交B-C轴"), "desc={}", loc.description);

        // Verify Schedule-vs-Plan cross-check
        let cc = cross_check_schedule_rs(arch_p.to_str().unwrap(), "Model", false).unwrap();
        assert_eq!(cc.schedule_tables_found, 1);
        assert_eq!(cc.items_checked, 3);
        assert_eq!(cc.matched, 1);
        assert_eq!(cc.plan_missing, 1);
        assert_eq!(cc.plan_extra, 1);
        let c1518 = cc.items.iter().find(|i| i.code == "C1518").unwrap();
        assert_eq!(c1518.status, "plan_missing");
        assert_eq!(c1518.delta, -1);
        assert!(c1518.plan_occurrences[0]
            .axis_location
            .as_deref()
            .unwrap_or("")
            .contains("2-3轴交B-C轴"));

        // 2. MEP drawing shifted by (+50000, +30000) & scaled 0.001x (meters!) with a duct crossing S-BEAM at (6000, 4000)
        let mut mep = CadDocument::new();
        add_axis_grid(&mut mep, 50.0, 30.0, 0.001);
        let mut duct = Line::from_coords(50.0 + 6.0, 30.0 + 2.0, 0.0, 50.0 + 6.0, 30.0 + 6.0, 0.0);
        duct.common.layer = "M-DUCT".to_string();
        mep.add_entity(EntityType::Line(duct)).unwrap();
        DxfWriter::new(&mep).write_to_file(&mep_p).unwrap();

        let ov = overlay_check_rs(
            &[
                arch_p.to_str().unwrap().to_string(),
                mep_p.to_str().unwrap().to_string(),
            ],
            "Model",
            false,
            &["S-BEAM".to_string()],
            &["M-DUCT".to_string()],
            50.0,
            100,
        )
        .unwrap();
        assert!(ov.alignments[0].aligned, "ov={:?}", ov.alignments);
        assert_eq!(ov.alignments[0].matched_intersections, 9);
        assert!((ov.alignments[0].scale.unwrap() - 1000.0).abs() < 0.5);
        assert!(ov.total_clashes >= 1, "expected S-BEAM vs M-DUCT clash");
        assert!(ov.clashes[0]
            .axis_location
            .as_deref()
            .unwrap_or("")
            .contains("2轴交B轴"));

        let _ = fs::remove_file(&arch_p);
        let _ = fs::remove_file(&mep_p);
    }

    #[test]
    fn unaligned_overlay_returns_nulls_and_zero_clashes() {
        let dir = std::env::temp_dir().join(format!(
            "cad_aec_unaligned_overlay_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let base_p = dir.join("ov_base.dxf");
        let other_p = dir.join("ov_other.dxf");

        let mut base = CadDocument::new();
        base.header.insertion_units = 4;
        add_axis_grid(&mut base, 0.0, 0.0, 1.0);
        DxfWriter::new(&base).write_to_file(&base_p).unwrap();

        let mut other = CadDocument::new();
        other.header.insertion_units = 4;
        other
            .add_entity(EntityType::Line(Line::from_coords(0.0, -50.0, 0.0, 0.0, 50.0, 0.0)))
            .unwrap();
        other
            .add_entity(EntityType::Line(Line::from_coords(
                -200.0, -200.0, 0.0, 200.0, -200.0, 0.0,
            )))
            .unwrap();
        DxfWriter::new(&other).write_to_file(&other_p).unwrap();

        let ov = overlay_check_rs(
            &[
                base_p.to_str().unwrap().to_string(),
                other_p.to_str().unwrap().to_string(),
            ],
            "Model",
            false,
            &[],
            &[],
            0.0,
            100,
        )
        .unwrap();
        assert_eq!(ov.total_clashes, 0);
        assert!(ov.degradation.degraded);
        let al = &ov.alignments[0];
        assert!(!al.aligned);
        assert!(al.scale.is_none());
        assert!(al.rotation_deg.is_none());
        assert!(al.translation.is_none());
        assert!(al.rms_error.is_none());
        assert_eq!(
            al.alignment_unavailable_reason.as_deref(),
            Some("insufficient_shared_axis_intersections")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cross_check_shares_request_scoped_inspect() {
        // cross_check reuses / records the request-level inspect cache.
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let p = std::env::temp_dir().join(format!("cadpeek_aec_req_inspect_{ts}.dxf"));
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0)))
            .unwrap();
        DxfWriter::new(&doc).write_to_file(&p).unwrap();
        let file = p.to_str().unwrap();
        let (cached_before, first, cached_after, second) =
            crate::doc_loader::with_request_snapshot(file, || {
                let before = crate::inspect_engine::request_cached_inspect(file, "Model", false, false);
                let first = cross_check_schedule_rs(file, "Model", false).unwrap();
                let after = crate::inspect_engine::request_cached_inspect(file, "Model", false, false);
                let second = cross_check_schedule_rs(file, "Model", false).unwrap();
                (before.is_some(), first, after, second)
            });
        let _ = fs::remove_file(&p);
        assert!(!cached_before);
        let cached = cached_after.expect("cross_check records the request-scoped inspect");
        assert_eq!(first.layout, cached.active_layout);
        assert_eq!(second.layout, first.layout);
        assert_eq!(second.items_checked, first.items_checked);
    }

    #[test]
    fn schedule_header_lexicon_follows_ablation_switch() {
        // door/window schedule header words are a lexicon.
        // The switch is cached per process: also run this test once with it on.
        if !crate::domain_lexicons_disabled() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "domains::aec::tests::schedule_header_lexicon_follows_ablation_switch"])
                .env("MAIYULAO_DISABLE_DOMAIN_LEXICONS", "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success() && stdout.contains("1 passed"),
                "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
        }
        let rows: Vec<Vec<String>> = [["CODE", "QTY"], ["M1021", "4"], ["C1515", "2"]]
            .iter()
            .map(|r| r.iter().map(|c| c.to_string()).collect())
            .collect();
        let items = parse_schedule_rows("DOOR SCHEDULE", &rows);
        assert_eq!(items.is_empty(), crate::domain_lexicons_disabled());
        if !crate::domain_lexicons_disabled() {
            assert_eq!(items.len(), 2);
        }
    }

    #[test]
    fn test_oblique_and_arc_axis_grid() {
        let dir = std::env::temp_dir().join(format!("cadpeek_aec_oblique_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let p = dir.join("oblique_arc.dxf");
        let mut doc = CadDocument::new();

        // Oblique grid at 30 deg / 120 deg labeled "1" and "A"
        let th = 30.0_f64.to_radians();
        let (c, s) = (th.cos(), th.sin());
        let l1 = Line::from_coords(0.0, 0.0, 0.0, 10000.0 * c, 10000.0 * s, 0.0);
        doc.add_entity(EntityType::Line(l1)).unwrap();
        let mut c1 = Circle::new();
        c1.center = Vector3::new(-400.0 * c, -400.0 * s, 0.0);
        c1.radius = 400.0;
        doc.add_entity(EntityType::Circle(c1)).unwrap();
        doc.add_entity(EntityType::Text(
            Box::new(Text::with_value(
                "1".to_string(),
                Vector3::new(-400.0 * c, -400.0 * s, 0.0),
            )
            .with_height(300.0)),
        ))
        .unwrap();

        let th2 = 120.0_f64.to_radians();
        let (c2, s2) = (th2.cos(), th2.sin());
        let l2 = Line::from_coords(0.0, 0.0, 0.0, 10000.0 * c2, 10000.0 * s2, 0.0);
        doc.add_entity(EntityType::Line(l2)).unwrap();
        let mut c2_bub = Circle::new();
        c2_bub.center = Vector3::new(-400.0 * c2, -400.0 * s2, 0.0);
        c2_bub.radius = 400.0;
        doc.add_entity(EntityType::Circle(c2_bub)).unwrap();
        doc.add_entity(EntityType::Text(
            Box::new(Text::with_value(
                "A".to_string(),
                Vector3::new(-400.0 * c2, -400.0 * s2, 0.0),
            )
            .with_height(300.0)),
        ))
        .unwrap();

        // Curved arc axis centered at (5000, 0), radius 4000, sweep 0..90 deg labeled "R1"
        let mut arc = Arc::new();
        arc.center = Vector3::new(5000.0, 0.0, 0.0);
        arc.radius = 4000.0;
        arc.start_angle = 0.0;
        arc.end_angle = std::f64::consts::FRAC_PI_2;
        doc.add_entity(EntityType::Arc(arc)).unwrap();
        let mut ca = Circle::new();
        ca.center = Vector3::new(9000.0, -400.0, 0.0);
        ca.radius = 400.0;
        doc.add_entity(EntityType::Circle(ca)).unwrap();
        doc.add_entity(EntityType::Text(
            Box::new(Text::with_value("R1".to_string(), Vector3::new(9000.0, -400.0, 0.0)).with_height(300.0)),
        ))
        .unwrap();

        DxfWriter::new(&doc).write_to_file(&p).unwrap();
        let grid = extract_axis_grid_rs(p.to_str().unwrap(), "Model", false).unwrap();
        assert!(
            grid.oblique_axes.iter().any(|ax| ax.label == "1"),
            "missing oblique axis 1: {:?}",
            grid.oblique_axes
        );
        assert!(
            grid.oblique_axes.iter().any(|ax| ax.label == "A"),
            "missing oblique axis A: {:?}",
            grid.oblique_axes
        );
        assert!(
            grid.arc_axes
                .iter()
                .any(|ax| ax.label == "R1" && (ax.radius - 4000.0).abs() < 2.0),
            "missing arc axis R1: {:?}",
            grid.arc_axes
        );
        assert!(grid.has_grid());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_rebar_glyph_geometry_classifier_authoritative_over_filename() {
        fn build_unifont(info: &str, above: u8, below: u8, modes: u8, glyphs: &[(u16, &[u8])]) -> Vec<u8> {
            let mut buf = b"AutoCAD-86 unifont 1.0\r\n\x1a".to_vec();
            let count = (glyphs.len() + 1) as u32;
            buf.extend_from_slice(&count.to_le_bytes());

            let mut info_block = info.as_bytes().to_vec();
            info_block.push(0);
            info_block.push(above);
            info_block.push(below);
            info_block.push(modes);
            info_block.push(0);
            buf.extend_from_slice(&(info_block.len() as u16).to_le_bytes());
            buf.extend_from_slice(&info_block);

            for &(code, raw) in glyphs {
                buf.extend_from_slice(&code.to_le_bytes());
                buf.extend_from_slice(&(raw.len() as u16).to_le_bytes());
                buf.extend_from_slice(raw);
            }
            buf
        }

        let rebar_glyph: Vec<u8> = vec![
            0x00,
            0x02, 0x08, 4, 2,
            0x01,
            0x0A, 3, 0x00,
            0x02, 0x08, 0, (-2i8) as u8,
            0x01, 0x08, 0, 10,
            0x02, 0x08, 6, 0,
            0x00,
        ];
        let bin_rebar = build_unifont(
            "Custom Rebar",
            10,
            2,
            0,
            &[(130, &rebar_glyph), (131, &rebar_glyph), (132, &rebar_glyph)],
        );
        let f_rebar =
            crate::shx_font::ShxFont::parse("custom_gb", &bin_rebar).expect("parse custom rebar shx");

        let comma_glyph: Vec<u8> = vec![0x00, 0x01, 0x08, 1, 2, 0x02, 0x08, 3, 0, 0x00];
        let bin_plain = build_unifont(
            "Plain Punctuation",
            10,
            2,
            0,
            &[(130, &comma_glyph), (131, &comma_glyph), (132, &comma_glyph)],
        );
        let f_plain =
            crate::shx_font::ShxFont::parse("tssd_fake", &bin_plain).expect("parse plain shx");

        let mut reg = crate::shx_font::ShxFontRegistry::default();
        reg.register_font(f_rebar);
        reg.register_font(f_plain);

        // Glyph geometry overrides filename!
        let c1 = classify_rebar_shx_font("custom_gb.shx", Some(&reg));
        assert!(c1.is_rebar && !c1.inferred_by_name);
        let c2 = classify_rebar_shx_font("tssd_fake.shx", Some(&reg));
        assert!(!c2.is_rebar && !c2.inferred_by_name);

        // When SHX file is absent: narrowed whitelist accepts tssdeng (with inferred_by_name=true)
        // and rejects general GB font gbenor.shx.
        let c3 = classify_rebar_shx_font("tssdeng.shx", Some(&reg));
        assert!(c3.is_rebar && c3.inferred_by_name);
        let c4 = classify_rebar_shx_font("gbenor.shx", Some(&reg));
        assert!(!c4.is_rebar && !c4.inferred_by_name);
    }

    #[test]
    fn test_is_non_axis_layer_name_token_boundaries() {
        assert!(is_non_axis_layer_name("PUB_DIM"));
        assert!(is_non_axis_layer_name("A-DIM-01"));
        assert!(is_non_axis_layer_name("PUB_TEXT"));
        assert!(is_non_axis_layer_name("L-TREE"));
        assert!(is_non_axis_layer_name("00-ZD 灌木球"));
        assert!(is_non_axis_layer_name("乔木"));
        // Negative cases: substrings inside unrelated words must NOT be filtered
        assert!(!is_non_axis_layer_name("STREET"));
        assert!(!is_non_axis_layer_name("A-STREET-AXIS"));
        assert!(!is_non_axis_layer_name("CONTEXT"));
        assert!(!is_non_axis_layer_name("SUBTEXT"));
        assert!(!is_non_axis_layer_name("AXIS"));
        assert!(!is_non_axis_layer_name("A-GRID"));
    }

    fn locator_axis(label: &str, orientation: &'static str, coord: f64) -> AxisLine {
        AxisLine {
            label: label.to_string(),
            orientation,
            coord,
            span: [-500.0, 4500.0],
            layer: "AXIS".to_string(),
            bubble_centers: vec![],
        }
    }

    fn locator_grid(x_axes: Vec<AxisLine>, y_axes: Vec<AxisLine>) -> AxisGrid {
        let mut grid = AxisGrid {
            ok: true,
            layout: "Model".to_string(),
            x_axes,
            y_axes,
            oblique_axes: vec![],
            arc_axes: vec![],
            intersections: vec![],
            span_bbox: None,
            inferred_from_bubbles: false,
            degradation: cad_kernel::DegradationMeta::new(),
        };
        grid.rebuild_intersections_and_span();
        grid
    }

    fn located_desc(grid: &AxisGrid, x: f64, y: f64) -> Option<String> {
        grid.locate_point(x, y).map(|loc| loc.description)
    }

    /// #1098 item 2 / #1099: a grid with a single Cartesian direction must describe only the
    /// resolved direction, never a fictitious `?轴` crossing with a zero distance.
    #[test]
    fn test_locate_point_single_direction_omits_missing_axis() {
        let x_only = locator_grid(
            vec![locator_axis("1", "vertical", 0.0), locator_axis("2", "vertical", 4000.0)],
            vec![],
        );
        assert_eq!(located_desc(&x_only, 3240.0, 100.0).as_deref(), Some("1-2轴 (距1轴 +3240)"));
        assert_eq!(located_desc(&x_only, 4000.0, -900.0).as_deref(), Some("2轴"));
        assert_eq!(located_desc(&x_only, -250.0, 7.0).as_deref(), Some("<1轴 (距1轴 -250)"));
        assert_eq!(located_desc(&x_only, 4500.5, 7.0).as_deref(), Some(">2轴 (距2轴 +500.5)"));

        let y_only = locator_grid(
            vec![],
            vec![locator_axis("A", "horizontal", 0.0), locator_axis("B", "horizontal", 3000.0)],
        );
        let loc = y_only.locate_point(999.0, 1200.0).unwrap();
        assert_eq!(loc.description, "A-B轴 (距A轴 +1200)");
        // Structured fields keep the established missing-direction sentinel for JSON compatibility.
        assert_eq!((loc.x_interval.as_str(), loc.x_ref.as_str(), loc.x_offset), ("?", "?", 0.0));
        assert_eq!((loc.y_interval.as_str(), loc.y_ref.as_str()), ("A-B", "A"));
        assert!((loc.y_offset - 1200.0).abs() < 1e-9);
        assert_eq!(located_desc(&y_only, -40.0, 3004.0).as_deref(), Some("B轴"));
        assert_eq!(located_desc(&y_only, 0.0, 3500.0).as_deref(), Some(">B轴 (距B轴 +500)"));

        // A lone axis line has no coord spread: its drawn length (5000) sets the snap tolerance (10),
        // anything farther keeps its signed distance.
        let single = locator_grid(vec![locator_axis("1", "vertical", 0.0)], vec![]);
        assert_eq!(located_desc(&single, 0.0, 5.0).as_deref(), Some("1轴"));
        assert_eq!(located_desc(&single, 12.5, 5.0).as_deref(), Some(">1轴 (距1轴 +12.5)"));
        assert_eq!(located_desc(&single, -12.5, 5.0).as_deref(), Some("<1轴 (距1轴 -12.5)"));
        for desc in [
            located_desc(&x_only, 3240.0, 100.0),
            located_desc(&y_only, 999.0, 1200.0),
            located_desc(&single, 12.5, 5.0),
        ] {
            let desc = desc.unwrap();
            assert!(!desc.contains('?') && !desc.contains('交'), "desc={desc}");
        }
    }

    /// PR #1109 review: a lone Cartesian axis used to get a zero snap tolerance, and the r2-rounded
    /// offset then reported near-axis points as `>1轴` / `<1轴` with no distance at all.
    #[test]
    fn test_locate_point_lone_axis_near_points_snap_instead_of_distanceless_side() {
        let single = locator_grid(vec![locator_axis("1", "vertical", 0.0)], vec![]);
        for x in [0.004, -0.004, 0.0049, 3.0, -3.0, 10.0, -10.0] {
            let loc = single.locate_point(x, 5.0).unwrap();
            assert_eq!(loc.description, "1轴", "x={x}");
            assert_eq!((loc.x_interval.as_str(), loc.x_ref.as_str(), loc.x_offset), ("1", "1", 0.0));
        }
        assert_eq!(located_desc(&single, 10.01, 5.0).as_deref(), Some(">1轴 (距1轴 +10.01)"));
        assert_eq!(located_desc(&single, -10.01, 5.0).as_deref(), Some("<1轴 (距1轴 -10.01)"));

        // Degenerate zero-length line (no scale at all): snapping stays geometric, so only
        // floating-point noise snaps. A sub-centimetre offset is *not* on the axis just because
        // `r2` would print it as 0; it stays on its side with a visible non-zero distance.
        let mut dot = locator_axis("A", "horizontal", 100.0);
        dot.span = [7.0, 7.0];
        let dot = locator_grid(vec![], vec![dot]);
        assert_eq!(located_desc(&dot, 0.0, 100.0).as_deref(), Some("A轴"));
        assert_eq!(located_desc(&dot, 0.0, 100.004).as_deref(), Some(">A轴 (距A轴 +0.004)"));
        assert_eq!(located_desc(&dot, 0.0, 99.996).as_deref(), Some("<A轴 (距A轴 -0.004)"));
        assert_eq!(located_desc(&dot, 0.0, 100.0049).as_deref(), Some(">A轴 (距A轴 +0.0049)"));
        assert_eq!(located_desc(&dot, 0.0, 100.006).as_deref(), Some(">A轴 (距A轴 +0.01)"));
        assert_eq!(located_desc(&dot, 0.0, 99.994).as_deref(), Some("<A轴 (距A轴 -0.01)"));
        let near = dot.locate_point(0.0, 99.996).unwrap();
        assert_eq!((near.y_interval.as_str(), near.y_ref.as_str(), near.y_offset), ("<A", "A", -0.004));
        for y in [100.0049, 100.0051, 99.9951, 99.9949, 100.5, 99.5, 100.0 + 1e-9, 100.0 - 1e-9] {
            let loc = dot.locate_point(0.0, y).unwrap();
            assert_ne!(loc.description, "A轴", "y={y}");
            assert!(loc.description.contains("(距A轴 "), "y={y} desc={}", loc.description);
            assert!(loc.y_offset != 0.0 && loc.y_offset.signum() == (y - 100.0).signum(), "y={y}");
            assert!(!loc.description.contains("+0)") && !loc.description.contains("-0)"), "y={y}");
        }

        // One X axis crossing one Y axis: the bbox is a single point, so the drawn length (5000)
        // must still set the tolerance (10) instead of collapsing it to zero.
        let cross = locator_grid(
            vec![locator_axis("1", "vertical", 0.0)],
            vec![locator_axis("A", "horizontal", 0.0)],
        );
        for (x, y) in [(0.004, -0.004), (3.0, -4.0), (-10.0, 10.0)] {
            let loc = cross.locate_point(x, y).unwrap();
            assert_eq!(loc.description, "1轴交A轴", "x={x} y={y}");
            assert_eq!((loc.x_offset, loc.y_offset), (0.0, 0.0), "x={x} y={y}");
        }
        assert_eq!(
            located_desc(&cross, 10.01, 3.0).as_deref(),
            Some(">1轴交A轴 (距1轴 +10.01, 距A轴 +0)")
        );
        assert_eq!(
            located_desc(&cross, -12.5, 20.0).as_deref(),
            Some("<1轴交>A轴 (距1轴 -12.5, 距A轴 +20)")
        );

        // Two-direction grids keep their bbox-based tolerance: 8 is inside it (snaps), 8.5 is not.
        let both = locator_grid(
            vec![locator_axis("1", "vertical", 0.0), locator_axis("2", "vertical", 4000.0)],
            vec![locator_axis("A", "horizontal", 0.0), locator_axis("B", "horizontal", 3000.0)],
        );
        assert_eq!(located_desc(&both, 4008.0, 3000.0).as_deref(), Some("2轴交B轴"));
        assert_eq!(located_desc(&both, 4008.5, 3000.0).as_deref(), Some(">2轴交B轴 (距2轴 +8.5, 距B轴 +0)"));
    }

    /// PR #1109 review: the snap decision must not depend on display rounding (`r2`). Positive:
    /// exact hits and pure floating-point noise snap even with a zero snap tolerance. Negative:
    /// anything geometrically off the axis keeps its side and a non-zero, correctly signed
    /// distance, on every branch (`<`, `>`, interval), even below display precision.
    #[test]
    fn test_locate_1d_snap_is_geometric_not_display_rounding() {
        let axis = |label: &str, coord: f64| locator_axis(label, "vertical", coord);
        // Positive: zero tolerance still snaps exact hits and accumulated float noise.
        let noisy = [axis("1", 0.1 + 0.2)];
        assert_eq!(
            AxisGrid::locate_1d(&noisy, 0.3, 0.0),
            Some(("1".to_string(), "1".to_string(), 0.0))
        );
        assert_eq!(
            AxisGrid::locate_1d(&[axis("1", 1e6)], 1e6 + 1e-10, 0.0),
            Some(("1".to_string(), "1".to_string(), 0.0))
        );
        // Positive: within the geometric tolerance snaps, regardless of how r2 would round it.
        assert_eq!(
            AxisGrid::locate_1d(&[axis("1", 0.0)], 0.2, 0.25),
            Some(("1".to_string(), "1".to_string(), 0.0))
        );
        // Negative: just outside a zero tolerance is off-axis, with a visible non-zero distance.
        assert_eq!(
            AxisGrid::locate_1d(&[axis("1", 0.0)], 0.003, 0.0),
            Some((">1".to_string(), "1".to_string(), 0.003))
        );
        assert_eq!(
            AxisGrid::locate_1d(&[axis("1", 0.0)], -0.003, 0.0),
            Some(("<1".to_string(), "1".to_string(), -0.003))
        );
        // Negative: just outside a non-zero tolerance is off-axis even though r2 gives 0.
        assert_eq!(
            AxisGrid::locate_1d(&[axis("1", 0.0)], 0.004, 0.001),
            Some((">1".to_string(), "1".to_string(), 0.004))
        );
        // Interval branch: a tightly spaced pair with a sub-precision offset from `lo`.
        let tight = [axis("1", 0.0), axis("2", 0.001)];
        assert_eq!(
            AxisGrid::locate_1d(&tight, 0.0004, 0.000_001),
            Some(("1-2".to_string(), "1".to_string(), 0.0004))
        );
        // Regular offsets are unchanged: still r2-rounded.
        assert_eq!(
            AxisGrid::locate_1d(&[axis("1", 0.0), axis("2", 4000.0)], 3240.126, 8.0),
            Some(("1-2".to_string(), "1".to_string(), 3240.13))
        );
    }

    #[test]
    fn test_reported_offset_keeps_sub_precision_distances_non_zero() {
        assert_eq!(reported_offset(0.0), 0.0);
        assert_eq!(reported_offset(12.345), 12.35);
        assert_eq!(reported_offset(-0.006), -0.01);
        assert_eq!(reported_offset(0.004), 0.004);
        assert_eq!(reported_offset(-0.004), -0.004);
        assert_eq!(reported_offset(0.00491), 0.0049);
        assert_eq!(reported_offset(1e-9), 1e-9);
        for v in [f64::MAX, f64::MIN] {
            assert_eq!(reported_offset(v), v);
        }
        assert!(reported_offset(f64::NAN).is_nan());
    }

    #[test]
    fn test_locate_point_without_cartesian_axes_is_none_and_two_directions_unchanged() {
        let mut oblique_only = locator_grid(vec![], vec![]);
        oblique_only.oblique_axes.push(ObliqueAxisLine {
            label: "1/A".to_string(),
            angle_deg: 30.0,
            p0: [0.0, 0.0],
            p1: [3000.0, 1732.0],
            layer: "AXIS".to_string(),
        });
        assert!(oblique_only.has_grid());
        assert!(oblique_only.locate_point(100.0, 100.0).is_none());
        assert!(locator_grid(vec![], vec![]).locate_point(0.0, 0.0).is_none());

        let both = locator_grid(
            vec![locator_axis("1", "vertical", 0.0), locator_axis("2", "vertical", 4000.0)],
            vec![locator_axis("A", "horizontal", 0.0), locator_axis("B", "horizontal", 3000.0)],
        );
        assert_eq!(located_desc(&both, 4000.0, 0.0).as_deref(), Some("2轴交A轴"));
        assert_eq!(
            located_desc(&both, 3240.0, 100.0).as_deref(),
            Some("1-2轴交A-B轴 (距1轴 +3240, 距A轴 +100)")
        );
        assert_eq!(
            located_desc(&both, -250.0, 3500.0).as_deref(),
            Some("<1轴交>B轴 (距1轴 -250, 距B轴 +500)")
        );
    }

    /// PR #1109 review: a NaN query on a single-axis grid used to fall through every snap/side
    /// branch into the interval branch and index `axes[i + 1]` out of bounds (panic).
    #[test]
    fn test_locate_point_non_finite_query_is_none_not_panic() {
        let single = locator_grid(vec![locator_axis("1", "vertical", 0.0)], vec![]);
        let x_only = locator_grid(
            vec![locator_axis("1", "vertical", 0.0), locator_axis("2", "vertical", 4000.0)],
            vec![],
        );
        let both = locator_grid(
            vec![locator_axis("1", "vertical", 0.0), locator_axis("2", "vertical", 4000.0)],
            vec![locator_axis("A", "horizontal", 0.0), locator_axis("B", "horizontal", 3000.0)],
        );
        let bad = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY];
        for grid in [&single, &x_only, &both] {
            for v in bad {
                assert!(grid.locate_point(v, 5.0).is_none(), "x={v}");
                assert!(grid.locate_point(5.0, v).is_none(), "y={v}");
                assert!(grid.locate_point(v, v).is_none(), "xy={v}");
                assert_eq!(grid.locate_unresolved_reason(v, 5.0), Some("坐标非有限值"));
                assert_eq!(grid.locate_unresolved_reason(5.0, v), Some("坐标非有限值"));
            }
        }
        // A non-finite coordinate in the *missing* direction still invalidates the whole point:
        // an X-only grid must not report an X location for a query whose Y is NaN.
        assert!(x_only.locate_point(3240.0, f64::NAN).is_none());
        // Finite neighbours are unaffected, including extreme-but-finite magnitudes.
        assert_eq!(located_desc(&single, 0.0, 5.0).as_deref(), Some("1轴"));
        assert_eq!(located_desc(&x_only, 3240.0, f64::MAX).as_deref(), Some("1-2轴 (距1轴 +3240)"));
        assert_eq!(single.locate_unresolved_reason(0.0, f64::MAX), None);
        assert_eq!(located_desc(&both, 4000.0, 0.0).as_deref(), Some("2轴交A轴"));
    }

    /// PR #1109 review: when `axes --locate` cannot place the point, the reason is reported
    /// (the JSON omits `located`), distinguishing oblique/arc-only grids from no grid at all.
    #[test]
    fn test_locate_unresolved_reason_explains_missing_cartesian_axes() {
        let mut oblique_only = locator_grid(vec![], vec![]);
        oblique_only.oblique_axes.push(ObliqueAxisLine {
            label: "1/A".to_string(),
            angle_deg: 30.0,
            p0: [0.0, 0.0],
            p1: [3000.0, 1732.0],
            layer: "AXIS".to_string(),
        });
        assert!(oblique_only.locate_point(100.0, 100.0).is_none());
        assert_eq!(
            oblique_only.locate_unresolved_reason(100.0, 100.0),
            Some("无正交轴，仅有斜轴或弧形轴")
        );
        let empty = locator_grid(vec![], vec![]);
        assert_eq!(empty.locate_unresolved_reason(0.0, 0.0), Some("未识别到轴网"));
        // Any single Cartesian direction is enough to locate: no reason reported.
        let y_only = locator_grid(vec![], vec![locator_axis("A", "horizontal", 0.0)]);
        assert_eq!(y_only.locate_unresolved_reason(-1e9, 1e9), None);
        assert!(y_only.locate_point(-1e9, 1e9).is_some());
    }

    /// PR #1109 review (same root cause as the NaN query panic): non-finite values must not
    /// reach `locate_1d`'s comparisons from the *axis* side either. A NaN-coord axis made every
    /// snap/side comparison false and fell into the interval branch on a single-axis grid.
    #[test]
    fn test_locate_1d_is_total_on_non_finite_axis_coords() {
        for bad in [f64::NAN, -f64::NAN] {
            let single = locator_grid(vec![locator_axis("1", "vertical", bad)], vec![]);
            for v in [0.0, -1.0, 1.0, 1e9] {
                assert!(single.locate_point(v, 0.0).is_none(), "coord={bad} x={v}");
            }
            // The other (finite) direction still locates; only the broken one is dropped.
            let mixed = locator_grid(
                vec![locator_axis("1", "vertical", bad)],
                vec![locator_axis("A", "horizontal", 0.0), locator_axis("B", "horizontal", 3000.0)],
            );
            assert_eq!(located_desc(&mixed, 5.0, 1000.0).as_deref(), Some("A-B轴 (距A轴 +1000)"));
        }
    }

    /// The axis builder is the source of that invariant: non-finite coordinates never become
    /// axes, while finite ones (including extreme magnitudes) are kept, sorted and still finite.
    #[test]
    fn test_cluster_axis_lines_drops_non_finite_coords_only() {
        let raw = |c: f64, l: &str| (c, 0.0, 5000.0, l.to_string(), "AXIS".to_string(), vec![]);
        let axes = cluster_axis_lines(
            vec![
                raw(f64::NAN, "X"),
                raw(6000.0, "2"),
                raw(f64::INFINITY, "Y"),
                raw(0.0, "1"),
                raw(f64::NEG_INFINITY, "Z"),
                raw(-f64::NAN, "W"),
                raw(1e307, "9"),
            ],
            "vertical",
            10.0,
        );
        let got: Vec<(&str, f64)> = axes.iter().map(|a| (a.label.as_str(), a.coord)).collect();
        assert_eq!(got, vec![("1", 0.0), ("2", 6000.0), ("9", 1e307)]);
        assert!(axes.iter().all(|a| a.coord.is_finite()));
        assert!(cluster_axis_lines(vec![raw(f64::NAN, "X")], "vertical", 10.0).is_empty());
    }

    /// `r2` must map finite to finite: `v * 100` overflows past ~1.8e306, which used to turn an
    /// extreme-but-finite offset (or axis coord) into ±inf ("+inf" text, `null` in JSON).
    #[test]
    fn test_r2_keeps_finite_values_finite() {
        assert_eq!(r2(1.234), 1.23);
        assert_eq!(r2(-1.236), -1.24);
        assert_eq!(r2(4150.0), 4150.0);
        for v in [f64::MAX, f64::MIN, 1e307, -1e307, 1.8e306] {
            assert_eq!(r2(v), v, "{v}");
        }
        assert!(r2(f64::NAN).is_nan());
        assert_eq!(r2(f64::INFINITY), f64::INFINITY);
        assert_eq!(r2(f64::NEG_INFINITY), f64::NEG_INFINITY);
    }

    #[test]
    fn test_locate_point_extreme_finite_query_reports_finite_offset() {
        let x_only = locator_grid(
            vec![locator_axis("1", "vertical", 0.0), locator_axis("2", "vertical", 4000.0)],
            vec![],
        );
        for (x, side) in [(f64::MAX, ">2"), (1e307, ">2"), (-1e307, "<1"), (f64::MIN, "<1")] {
            let loc = x_only.locate_point(x, 0.0).unwrap_or_else(|| panic!("x={x}"));
            assert_eq!(loc.x_interval, side, "x={x}");
            assert!(loc.x_offset.is_finite(), "x={x} offset={}", loc.x_offset);
            assert_eq!(loc.x_offset.signum(), x.signum(), "x={x}");
            assert!(!loc.description.contains("inf"), "{}", loc.description);
            let json = serde_json::to_value(&loc).expect("serialize location");
            assert!(json["x_offset"].is_f64(), "{json}");
        }
    }

    #[test]
    fn test_locate_handles_unsorted_nan_only_and_overflowing_finite_diffs() {
        // Unsorted manually constructed grid still snaps to the coincident axis.
        let unsorted = locator_grid(
            vec![locator_axis("A", "vertical", 10.0), locator_axis("B", "vertical", 0.0)],
            vec![],
        );
        let hit = unsorted.locate_point(0.0, 0.0).expect("hit B");
        assert_eq!((hit.x_interval.as_str(), hit.x_offset), ("B", 0.0));

        // NaN-only manually constructed grid reports an unresolved reason consistently.
        let nan_only = locator_grid(vec![locator_axis("X", "vertical", f64::NAN)], vec![]);
        assert!(nan_only.locate_unresolved_reason(0.0, 0.0).is_some());
        assert!(nan_only.locate_point(0.0, 0.0).is_none());

        // Extreme opposite finite coordinates (-f64::MAX vs f64::MAX) yield finite signed offsets.
        let extreme = locator_grid(vec![locator_axis("E", "vertical", f64::MAX)], vec![]);
        let left = extreme.locate_point(-f64::MAX, 0.0).expect("left of E");
        assert!(left.x_offset.is_finite() && left.x_offset < 0.0, "{left:?}");
        let extreme_neg = locator_grid(vec![locator_axis("W", "vertical", -f64::MAX)], vec![]);
        let right = extreme_neg.locate_point(f64::MAX, 0.0).expect("right of W");
        assert!(right.x_offset.is_finite() && right.x_offset > 0.0, "{right:?}");
    }
}
