//! In-process CAD decompiler: projects a live `CadDocument` into a clean
//! `{ snapshot_version, units, layers, blocks, entities, code, structure, loss_report }` payload
//! where `code` is an executable `new cad.Drawing(...)` JavaScript skeleton for round-trip editing.

use crate::scene_ir::{NormalizedScene, OwnLineweight};
use acadrust::{types::Transparency, CadDocument, Color, EntityType};
use petgraph::unionfind::UnionFind;
use rstar::primitives::GeomWithData;
use rstar::RTree;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

pub(super) const MAX_EMITTED_LAYERS: usize = 1024;
pub(super) const MAX_EMITTED_BLOCKS: usize = 1024;
pub(super) const MAX_EMITTED_TEXT_STYLES: usize = 128;
pub(super) const MAX_EMITTED_ENTITIES: usize = crate::drawing::MAX_DRAWING_ENTITIES;
pub(super) const MIN_WRITER_SCALE: f64 = 1e-12;

/// Options controlling how much payload `decompile_document_with_opts` returns into JS heap.
#[derive(Clone, Copy, Debug)]
pub(super) struct DecompileOpts {
    pub(super) include_hidden: bool,
    pub(super) include_entities: bool,
    pub(super) include_code: bool,
}

impl Default for DecompileOpts {
    fn default() -> Self {
        Self {
            include_hidden: false,
            include_entities: true,
            include_code: true,
        }
    }
}

struct EmitTarget<'a> {
    entities_json: &'a mut Option<Vec<Value>>,
    code: &'a mut String,
}

struct EntityMeta<'a> {
    target: &'a str,
    handle: &'a str,
    raw_layer: &'a str,
    appearance: Appearance,
    is_top_level: bool,
    /// `lineweight` / `linetype` options the object sets itself.
    stroke: &'a str,
}

struct BlockEmitOut<'a> {
    include_hidden: bool,
    code: Option<&'a mut String>,
}

struct PolylineJsStyle<'a> {
    target: &'a str,
    layer: &'a str,
    color_opt: &'a str,
}

/// Explicit entity-level ACI override (`1..=255`). `ByLayer`, `ByBlock`, `None`, and RGB return `None`.
pub(super) fn explicit_entity_aci(c: &acadrust::entities::EntityCommon) -> Option<u8> {
    match c.color {
        acadrust::Color::Index(idx) if idx >= 1 => Some(idx),
        _ => None,
    }
}

/// Format an optional explicit ACI color suffix for JS option object literals.
pub(super) fn fmt_color_opt(color: Option<u8>) -> String {
    match color {
        Some(c) => format!(", color: {c}"),
        None => String::new(),
    }
}

/// The lineweight an entity sets itself, or `None` for ByLayer.
///
/// Omitting an entity weight selects ByLayer. Default uses the drawing's
/// default weight even when its layer has a different explicit width.
pub(super) fn entity_lineweight(weight: acadrust::types::LineWeight) -> Option<OwnLineweight> {
    match weight {
        acadrust::types::LineWeight::ByLayer => None,
        other => Some(other.into()),
    }
}

/// The `lineweight` suffix for an entity's JS option object literal, built on
/// [`entity_lineweight`]: ByLayer is omitted, an explicit width is written in 1/100 mm,
/// and ByBlock / Default are written by name. Not for `d.layer`, see
/// [`fmt_layer_lineweight_opt`].
pub(super) fn fmt_lineweight_opt(weight: acadrust::types::LineWeight) -> String {
    match entity_lineweight(weight) {
        Some(OwnLineweight::Hundredths(n)) => format!(", lineweight: {n}"),
        Some(OwnLineweight::Named(name)) => format!(", lineweight: {}", js_str(name)),
        None => String::new(),
    }
}

/// The `lineweight` option of a generated `d.layer(...)`: only an explicit width.
///
/// Deliberately not built on [`entity_lineweight`]. `d.layer` refuses every named
/// lineweight (`check_lineweight(_, true)`), and a layer has nothing to inherit from,
/// so ByBlock and ByLayer have no meaning there and leaving the option out is exactly
/// Default. Sharing the entity mapping would write `lineweight: "ByBlock"` or
/// `"Default"` onto layers and make the generated code fail to replay.
pub(super) fn fmt_layer_lineweight_opt(weight: acadrust::types::LineWeight) -> String {
    use acadrust::types::LineWeight;
    match weight {
        LineWeight::Value(n) => format!(", lineweight: {n}"),
        LineWeight::ByLayer | LineWeight::ByBlock | LineWeight::Default => String::new(),
    }
}

/// Preserve inheritance as well as appearance. An omitted color / transparency
/// means ByLayer, which differs from both ByBlock and an explicit opaque override.
#[derive(Clone, Copy)]
pub(super) struct Appearance {
    color: Color,
    transparency: Transparency,
}

impl Appearance {
    pub(super) fn new(c: &acadrust::entities::EntityCommon, aci: Option<u8>) -> Self {
        Self { color: aci.map_or(c.color, Color::Index), transparency: c.transparency }
    }

    pub(super) fn js(self) -> String {
        let mut suffix = match self.color {
            Color::Index(i) if i > 0 => fmt_color_opt(Some(i)),
            Color::ByBlock => ", color: \"ByBlock\"".to_owned(),
            Color::Rgb { r, g, b } => format!(", color: {{ rgb: [{r}, {g}, {b}] }}"),
            _ => String::new(),
        };
        if let Some(value) = transparency_option(self.transparency) {
            let _ = write!(suffix, ", transparency: {value}");
        }
        suffix
    }

    /// Keep the entity record's numeric ACI contract. The executable Drawing
    /// options use a nested RGB value instead (see 'options').
    pub(super) fn record(self, rec: &mut Value) {
        match self.color {
            Color::Index(i) if i > 0 => rec["color"] = json!(i),
            Color::ByBlock => rec["color_mode"] = json!("ByBlock"),
            Color::Rgb { r, g, b } => rec["rgb"] = json!([r, g, b]),
            _ => {}
        }
        record_transparency(rec, self.transparency);
    }

    pub(super) fn options(self, opts: &mut Value) {
        match self.color {
            Color::Index(i) if i > 0 => opts["color"] = json!(i),
            Color::ByBlock => opts["color"] = json!("ByBlock"),
            Color::Rgb { r, g, b } => opts["color"] = json!({ "rgb": [r, g, b] }),
            _ => {}
        }
        if let Some(value) = transparency_option(self.transparency) {
            opts["transparency"] = value;
        }
    }
}

// Drawing accepts integer percentage points in 0..=90. An arbitrary imported
// alpha byte need not be representable. Never silently report exact replay.
fn transparency_option(t: Transparency) -> Option<Value> {
    match t {
        Transparency::ByLayer => None,
        Transparency::ByBlock => Some(json!("ByBlock")),
        Transparency::Explicit(_) => Some(json!(t.as_percent_points().min(90.0) as u8)),
    }
}

fn loses_transparency(t: Transparency) -> bool {
    t.is_explicit() && Transparency::from_percent_points(t.as_percent_points().min(90.0)) != t
}

fn record_transparency(rec: &mut Value, t: Transparency) {
    if let Some(value) = transparency_option(t) {
        rec["transparency"] = value;
        if loses_transparency(t) {
            rec["transparency_alpha"] = json!(t.alpha());
        }
    }
}

struct EmitCtx {
    layer_map: HashMap<String, String>,
    block_map: HashMap<String, String>,
    /// Lower-cased block key -> upper-cased tag -> the ATTDEF as the emitted
    /// `b.attdef(...)` rebuilds it, which replay derives each ATTRIB from.
    block_attdefs: HashMap<String, BTreeMap<String, acadrust::entities::AttributeDefinition>>,
    /// Lower-cased block key -> the base point the emitted `d.block` carries.
    block_bases: HashMap<String, acadrust::types::Vector3>,
    /// MIRRTEXT of the document replay creates, which `attach` places the
    /// ATTRIBs of a mirrored INSERT under.
    replay_mirror_text: bool,
    /// The text styles and decoder of the document replay creates: a readable
    /// reflection moves each ATTRIB by its value's measured advance (#1331).
    replay_text: crate::drawing::CreatedText,
    bad_attdef_blocks: HashSet<String>,
    emitted_blocks: HashSet<String>,
    skipped_by_type: BTreeMap<String, usize>,
    skipped_count: usize,
    emitted_count: usize,
    /// Upper-cased linetype name -> its `d.linetype(...)` call, empty when it
    /// cannot be rebuilt (see `layer_linetype_opt`).
    linetype_defs: Vec<(String, String)>,
    /// Upper-cased text style name -> how replay rebuilds it (see `TextStyleRebuild`).
    text_style_defs: Vec<(String, TextStyleRebuild)>,
    /// How replay rebuilds the Standard dimension style.
    standard_dim_style: StandardDimStyle,
}

impl EmitCtx {
    /// `style` option for TEXT/MTEXT/ATTDEF. An entity on Standard (or with no
    /// style, which DXF reads as Standard) needs no option, because replayed
    /// entities default to Standard; the file's own Standard definition is
    /// rebuilt up front by `emit_text_styles`. A style that cannot be rebuilt
    /// losslessly by `cad.Drawing.textStyle`, Standard included, is left out
    /// and counted in `loss_report`.
    fn entity_text_style_opt(&mut self, doc: &CadDocument, e: &EntityType) -> String {
        let raw = match e {
            EntityType::Text(t) => t.style.trim(),
            EntityType::MText(m) => m.style.trim(),
            EntityType::AttributeDefinition(ad) => ad.text_style.trim(),
            _ => return String::new(),
        };
        let is_standard = is_standard_text_style(raw);
        let key = if is_standard { STANDARD_TEXT_STYLE_KEY.to_owned() } else { raw.to_ascii_uppercase() };
        match self.text_style_defs.iter().find(|(k, _)| *k == key).map(|(_, r)| r) {
            Some(TextStyleRebuild::DrawingDefault | TextStyleRebuild::Emitted(_)) if is_standard => String::new(),
            Some(TextStyleRebuild::Emitted(_)) => {
                let stored = doc.text_styles.get(raw).map_or(raw, |ts| ts.name.as_str());
                format!(", style: {}", js_str(stored))
            }
            _ => {
                self.skip("TEXT_STYLE");
                String::new()
            }
        }
    }
    /// `linetype` and `linetype_scale` options for an object that sets its
    /// own. ByLayer and a scale of 1 need none. A linetype that cannot be
    /// rebuilt is left out, so the object falls back to its layer's linetype,
    /// and is counted in loss_report; so is a scale `d` would refuse.
    fn entity_linetype_opt(&mut self, doc: &CadDocument, c: &acadrust::entities::EntityCommon) -> String {
        let mut opt = self.entity_linetype_name_opt(doc, c);
        let s = c.linetype_scale;
        match finite_parameter(s) {
            Some(q) if q > 0.0 && s > 0.0 => {
                if q != 1.0 {
                    opt.push_str(&format!(", linetype_scale: {}", fmt_num(q)));
                }
            }
            _ => self.skip("LINETYPE_SCALE"),
        }
        opt
    }

    fn entity_linetype_name_opt(&mut self, doc: &CadDocument, c: &acadrust::entities::EntityCommon) -> String {
        let name = c.linetype.trim();
        if name.is_empty() || name.eq_ignore_ascii_case("bylayer") {
            return String::new();
        }
        if let Some(fixed) = ["ByBlock", "Continuous"].iter().find(|s| name.eq_ignore_ascii_case(s)) {
            return format!(", linetype: {}", js_str(fixed));
        }
        let key = name.to_ascii_uppercase();
        match self.linetype_defs.iter().find(|(k, _)| *k == key) {
            Some((_, def)) if !def.is_empty() => linetype_ref(doc, name),
            _ => {
                self.skip("ENTITY_LINETYPE");
                String::new()
            }
        }
    }

    /// `lineweight` and `linetype` options for the other objects whose stroke
    /// `cad.Drawing` draws: ELLIPSE, SPLINE, LEADER, DIMENSION, INSERT, HATCH,
    /// POINT, WIPEOUT, MULTILEADER and TABLE.
    fn extended_stroke_opt(&mut self, doc: &CadDocument, e: &EntityType) -> String {
        let insert = cad_kernel::as_insert(e).is_some();
        let stroked = matches!(
            e,
            EntityType::Ellipse(_)
                | EntityType::Spline(_)
                | EntityType::Leader(_)
                | EntityType::Dimension(_)
                | EntityType::Hatch(_)
                | EntityType::Point(_)
                | EntityType::Wipeout(_)
                | EntityType::MultiLeader(_)
                | EntityType::Table(_)
        );
        if !insert && !stroked {
            return String::new();
        }
        let c = e.common();
        let linetype = self.entity_linetype_opt(doc, c);
        fmt_lineweight_opt(c.line_weight) + linetype.as_str()
    }

    /// Count a polyline width that `polyline_width_opt` could not write, once
    /// its curve is written. A refused curve is counted once, under its own
    /// reason (`Polyline2D(tilted_ocs)`, `Polyline2D(corrupt_frame)`, ...), like a refused text in
    /// `emit_text_js`.
    fn count_polyline_width(&mut self, width: &Result<String, ()>) {
        if width.is_err() {
            self.skip("POLYLINE_WIDTH");
        }
    }

    /// `width_factor`, `oblique_deg`, `backward` and `upside_down` options for a
    /// TEXT that sets its own (DXF 41 / 51 / 71). A width factor of 1 defers to
    /// the style and writes nothing. A value `d.text` would refuse is left off and
    /// counted as `TEXT_FORMAT`.
    fn text_format_opt(&mut self, e: &EntityType) -> String {
        let EntityType::Text(t) = e else {
            return String::new();
        };
        // The flags as the plan view reads them: a -Z extrusion toggles
        // `upside_down` (see `text_plan_pose`). `emit_text_js` only asks for
        // these options once the text has a plan-view pose, so a tilted text
        // never gets here and is counted once, as `Text(tilted_ocs)`.
        let flags = text_plan_pose(t).map_or(t.generation_flags, |p| p.generation_flags);
        let mut opt = String::new();
        let mut lost = false;
        match finite_parameter(t.width_factor) {
            Some(w) if w == 1.0 => {}
            Some(w) if w > 0.0 && w <= 100.0 => opt += &format!(", width_factor: {}", fmt_num(w)),
            _ => lost = true,
        }
        match finite_parameter(t.oblique_angle.to_degrees()) {
            Some(deg) if deg == 0.0 => {}
            Some(deg) if deg.abs() <= 85.0 => opt += &format!(", oblique_deg: {}", fmt_num(deg)),
            _ => lost = true,
        }
        if flags & 2 != 0 {
            opt += ", backward: true";
        }
        if flags & 4 != 0 {
            opt += ", upside_down: true";
        }
        if lost {
            self.skip("TEXT_FORMAT");
        }
        opt
    }

    /// `attach` and `line_spacing` options for an MTEXT that is not top-left or
    /// single-spaced (DXF 71 / 44). A line spacing `d.mtext` would refuse is left
    /// off and counted as `MTEXT_LAYOUT`.
    fn mtext_layout_opt(&mut self, e: &EntityType) -> String {
        let EntityType::MText(m) = e else {
            return String::new();
        };
        let mut opt = String::new();
        let code = m.attachment_point as usize;
        if code > 1 {
            if let Some(name) = crate::drawing::MTEXT_ATTACH.get(code - 1) {
                opt += &format!(", attach: {}", js_str(name));
            }
        }
        match finite_parameter(m.line_spacing_factor) {
            Some(f) if f == 1.0 => {}
            Some(f) if cad_kernel::is_valid_mtext_line_spacing_factor(f) => {
                opt += &format!(", line_spacing: {}", fmt_num(f))
            }
            _ => self.skip("MTEXT_LAYOUT"),
        }
        opt
    }

    fn skip(&mut self, reason: &str) {
        *self.skipped_by_type.entry(reason.to_owned()).or_insert(0) += 1;
        self.skipped_count += 1;
    }

    fn record_extended_losses(&mut self, losses: super::decompiler_ext::ExtLosses) {
        for (reason, count) in [
            ("Table(formula_as_value)", losses.formula_cells),
            ("Table(numeric_as_text)", losses.numeric_cells),
        ] {
            if count > 0 {
                *self.skipped_by_type.entry(reason.to_owned()).or_default() += count;
                self.skipped_count += count;
            }
        }
    }

    fn safe_layer(&self, raw: &str) -> String {
        self.layer_map
            .get(&raw.to_ascii_lowercase())
            .cloned()
            .unwrap_or_else(|| "0".to_owned())
    }
}

/// Validate before testing geometric degeneracy. Rounding here can turn a
/// positive radius into zero or make distinct endpoints coincide (#878).
pub(super) fn finite_parameter(v: f64) -> Option<f64> {
    v.is_finite().then_some(v)
}

pub(super) fn fmt_num(v: f64) -> String {
    fmt_num_roundtrip(v).unwrap_or_else(|| "0".to_owned())
}

/// Emit a round-trip decimal, normalizing signed zero.
pub(super) fn fmt_num_roundtrip(v: f64) -> Option<String> {
    if !v.is_finite() {
        return None;
    }
    Some(if v == 0.0 { "0".to_owned() } else { format!("{v}") })
}

pub(super) fn js_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_owned())
}

pub(super) fn sanitize_cad_name(raw: &str, used_lower: &mut HashSet<String>, fallback_prefix: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| if crate::writeback::spec_audit::is_illegal_symbol_char(c) { '_' } else { c })
        .collect();
    let mut base = if cleaned.is_empty() {
        fallback_prefix.to_owned()
    } else {
        cleaned
    };
    while base.encode_utf16().count() > 240 {
        base.pop();
    }
    if base.is_empty() {
        base = fallback_prefix.to_owned();
    }
    let base_trimmed = base.trim().to_owned();
    if !base_trimmed.is_empty() {
        base = base_trimmed;
    }
    let mut candidate = base.clone();
    let mut n = 2usize;
    while !used_lower.insert(candidate.to_ascii_lowercase()) {
        candidate = format!("{base}_{n}");
        n += 1;
    }
    candidate
}

pub(super) fn sanitize_single_line_text(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .replace('\r', "")
        .replace('\n', " ")
        .replace('\t', " ")
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    if cleaned.is_empty() || cleaned.trim().is_empty() || cleaned.encode_utf16().count() > 255 {
        return None;
    }
    Some(cleaned)
}

/// The text `d.mtext()` takes for a stored MTEXT value. `d.mtext()` escapes `\\`, `{` and `}` and
/// writes a line break as `\P`, so those are turned back exactly. A value with any other MTEXT
/// code (fonts, heights, colors, stacks) keeps its words and loses that formatting.
pub(super) fn mtext_plain_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('P') => out.push('\n'),
                Some(lit @ ('\\' | '{' | '}')) => out.push(lit),
                _ => return crate::strip_mtext_formatting(raw),
            },
            '{' | '}' => return crate::strip_mtext_formatting(raw),
            _ => out.push(c),
        }
    }
    out
}

pub(super) fn sanitize_mtext_value(raw: &str) -> Option<String> {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n").replace('\t', "  ");
    let cleaned: String = normalized
        .chars()
        .filter(|&c| c == '\n' || !c.is_control())
        .collect();
    if cleaned.trim().is_empty() || cleaned.encode_utf16().count() > 16_384 {
        return None;
    }
    Some(cleaned)
}

pub(super) fn normalize_polyline(
    pts: &[[f64; 2]],
    bulges: &[f64],
    closed: bool,
) -> Option<(Vec<[f64; 2]>, Vec<f64>, bool)> {
    let mut out_pts: Vec<[f64; 2]> = Vec::with_capacity(pts.len());
    let mut out_b: Vec<f64> = Vec::with_capacity(pts.len());
    for (i, &p) in pts.iter().enumerate() {
        let (Some(qx), Some(qy)) = (finite_parameter(p[0]), finite_parameter(p[1])) else {
            return None;
        };
        let qpt = [qx, qy];
        let Some(qb) = finite_parameter(bulges.get(i).copied().unwrap_or(0.0)) else {
            return None;
        };
        if out_pts.last() == Some(&qpt) {
            if let Some(last_b) = out_b.last_mut() {
                *last_b = qb;
            }
            continue;
        }
        out_pts.push(qpt);
        out_b.push(qb);
    }
    if closed && out_pts.len() >= 2 && out_pts.first() == out_pts.last() {
        out_pts.pop();
        out_b.pop();
    }
    let two_vertex_loop =
        out_pts.len() == 2 && (out_b[0] + out_b[1]).abs() > 1e-12;
    if out_pts.len() < 2 || (closed && out_pts.len() == 2 && !two_vertex_loop) {
        return None;
    }
    if !closed {
        if let Some(last_b) = out_b.last_mut() {
            *last_b = 0.0;
        }
    }
    Some((out_pts, out_b, closed))
}

/// How a CIRCLE/ARC/LWPOLYLINE stored in its OCS maps to plan view: `Some(false)`
/// for the usual +Z extrusion, `Some(true)` for a mirrored -Z extrusion (OCS x is
/// WCS -x), `None` for a tilted plane that `cad.Drawing` cannot rebuild.
pub(super) fn ocs_mirrored(normal: acadrust::types::Vector3) -> Option<bool> {
    // Same 1e-12 tolerance as `Mat4::from_ocs_arbitrary_axis`, so a plane is
    // tilted here exactly when the render path treats it as tilted.
    use cad_kernel::transform::is_ocs_normal_standard_z;
    if is_ocs_normal_standard_z(normal) {
        Some(false)
    } else if is_ocs_normal_standard_z(acadrust::types::Vector3::new(-normal.x, -normal.y, -normal.z)) {
        Some(true)
    } else {
        None
    }
}

/// Angles the -Z mirror (`180 - a`, `-a`) produced fold into `[0, 360)` through the
/// kernel's shared helper, the same one block defs and MTEXT report through.
pub(super) use cad_kernel::wrap_deg;

/// OCS baseline angle of a TEXT in degrees; a non-finite angle reads as 0.
fn text_ocs_deg(t: &acadrust::entities::Text) -> f64 {
    if t.rotation.is_finite() {
        t.rotation.to_degrees()
    } else {
        0.0
    }
}

/// A TEXT as it reads in plan view, the frame `d.text` writes in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct TextPlanPose {
    /// WCS anchor, the point `text_anchor_ocs` gives.
    pub x: f64,
    pub y: f64,
    /// WCS baseline angle in degrees.
    pub rotation_deg: f64,
    /// DXF 71 generation flags (2 backward, 4 upside down) in that frame.
    pub generation_flags: i16,
}

/// Plan-view pose of a TEXT stored in its OCS. On a -Z extrusion OCS x is WCS
/// -x, so the OCS baseline angle θ runs at WCS 180° - θ and the glyphs are
/// reflected across that baseline: that is the upright text at 180° - θ with
/// `upside_down` toggled, the same angle the scene reports
/// (`effective_text_rotation_wcs_rad`). Width factor, oblique angle and
/// justification carry over unchanged because the baseline keeps its
/// direction. A tilted plane has no plan-view TEXT and is refused as
/// `Text(tilted_ocs)`, like the curves `ocs_mirrored` serves.
pub(super) fn text_plan_pose(t: &acadrust::entities::Text) -> Result<TextPlanPose, &'static str> {
    let mirrored = ocs_mirrored(t.normal).ok_or("Text(tilted_ocs)")?;
    let (x, y) = crate::text_anchor_ocs(t);
    let ocs_deg = text_ocs_deg(t);
    let (rotation_deg, generation_flags) = if mirrored {
        (wrap_deg(180.0 - ocs_deg), t.generation_flags ^ 4)
    } else {
        (ocs_deg, t.generation_flags)
    };
    Ok(TextPlanPose { x, y, rotation_deg, generation_flags })
}

/// Entity record for a TEXT in the plan-view frame of `text_plan_pose`, with
/// `backward` / `upside_down` when that frame sets them. A tilted text keeps its
/// OCS angle and flags and carries its `normal`, like `curve_to_json`.
pub(super) fn text_to_json(t: &acadrust::entities::Text, handle: &str, layer: &str) -> Value {
    let (pose, normal) = match text_plan_pose(t) {
        Ok(pose) => (pose, None),
        Err(_) => {
            let (x, y) = crate::text_anchor_ocs(t);
            let pose = TextPlanPose { x, y, rotation_deg: text_ocs_deg(t), generation_flags: t.generation_flags };
            (pose, Some([t.normal.x, t.normal.y, t.normal.z]))
        }
    };
    let mut rec = json!({
        "handle": handle, "type": "text", "layer": layer,
        "at": [pose.x, pose.y], "value": t.value, "height": t.height,
        "rotation_deg": pose.rotation_deg,
    });
    if pose.generation_flags & 2 != 0 {
        rec["backward"] = json!(true);
    }
    if pose.generation_flags & 4 != 0 {
        rec["upside_down"] = json!(true);
    }
    if let Some(n) = normal {
        rec["normal"] = json!(n);
    }
    rec
}

fn emit_planar_polyline_js(
    pts: &[[f64; 2]],
    bulges: &[f64],
    is_closed: bool,
    style: &PolylineJsStyle<'_>,
    code: &mut String,
) -> Option<()> {
    let (npts, nbulges, closed) = normalize_polyline(pts, bulges, is_closed)?;
    let has_bulge = nbulges.iter().any(|b| b.abs() > 1e-12);
    let pts_js: Vec<String> = npts
        .iter()
        .map(|p| format!("[{}, {}]", fmt_num(p[0]), fmt_num(p[1])))
        .collect();
    if has_bulge {
        let bulges_js: Vec<String> = nbulges.iter().map(|b| fmt_num(*b)).collect();
        let _ = writeln!(
            code,
            "{}.polyline([{}], {{ layer: {}, closed: {closed}, bulges: [{}]{} }});",
            style.target,
            pts_js.join(", "),
            js_str(style.layer),
            bulges_js.join(", "),
            style.color_opt
        );
    } else {
        let _ = writeln!(
            code,
            "{}.polyline([{}], {{ layer: {}, closed: {closed}{} }});",
            style.target,
            pts_js.join(", "),
            js_str(style.layer),
            style.color_opt
        );
    }
    Some(())
}

pub(super) fn emit_curve_js(
    e: &EntityType,
    target: &str,
    layer: &str,
    linetype_opt: &str,
    code: &mut String,
) -> Result<bool, &'static str> {
    let color_opt = Appearance::new(e.common(), None).js() + fmt_lineweight_opt(e.common().line_weight).as_str() + linetype_opt;
    let layer_opt = format!("{{ layer: {}{color_opt} }}", js_str(layer));
    match e {
        EntityType::Line(l) => {
            let (Some(x0), Some(y0), Some(x1), Some(y1)) = (
                finite_parameter(l.start.x),
                finite_parameter(l.start.y),
                finite_parameter(l.end.x),
                finite_parameter(l.end.y),
            ) else {
                return Err("Line(degenerate)");
            };
            if x0 == x1 && y0 == y1 {
                return Err("Line(degenerate)");
            }
            let _ = writeln!(
                code,
                "{target}.line({}, {}, {}, {}, {layer_opt});",
                fmt_num(x0),
                fmt_num(y0),
                fmt_num(x1),
                fmt_num(y1)
            );
            Ok(true)
        }
        EntityType::Circle(ci) => {
            let mirrored = ocs_mirrored(ci.normal).ok_or("Circle(tilted_ocs)")?;
            let ocs_x = if mirrored { -ci.center.x } else { ci.center.x };
            let (Some(cx), Some(cy), Some(r)) = (
                finite_parameter(ocs_x),
                finite_parameter(ci.center.y),
                finite_parameter(ci.radius),
            ) else {
                return Err("Circle(degenerate)");
            };
            if r <= 0.0 {
                return Err("Circle(degenerate)");
            }
            let _ = writeln!(
                code,
                "{target}.circle({}, {}, {}, {layer_opt});",
                fmt_num(cx),
                fmt_num(cy),
                fmt_num(r)
            );
            Ok(true)
        }
        EntityType::Arc(ar) => {
            let mirrored = ocs_mirrored(ar.normal).ok_or("Arc(tilted_ocs)")?;
            let ocs_x = if mirrored { -ar.center.x } else { ar.center.x };
            let (Some(cx), Some(cy), Some(r)) = (
                finite_parameter(ocs_x),
                finite_parameter(ar.center.y),
                finite_parameter(ar.radius),
            ) else {
                return Err("Arc(degenerate)");
            };
            if r <= 0.0 || !ar.start_angle.is_finite() || !ar.end_angle.is_finite() {
                return Err("Arc(degenerate)");
            }
            // Mirroring x maps an OCS angle a to 180 - a and reverses the sweep.
            let (start, end) = if mirrored {
                (wrap_deg(180.0 - ar.end_angle.to_degrees()), wrap_deg(180.0 - ar.start_angle.to_degrees()))
            } else {
                (ar.start_angle.to_degrees(), ar.end_angle.to_degrees())
            };
            let (Some(sdeg), Some(edeg)) = (
                finite_parameter(start),
                finite_parameter(end),
            ) else {
                return Err("Arc(degenerate)");
            };
            if (edeg - sdeg).rem_euclid(360.0) == 0.0 {
                return Err("Arc(degenerate)");
            }
            let _ = writeln!(
                code,
                "{target}.arc({}, {}, {}, {}, {}, {layer_opt});",
                fmt_num(cx),
                fmt_num(cy),
                fmt_num(r),
                fmt_num(sdeg),
                fmt_num(edeg)
            );
            Ok(true)
        }
        EntityType::LwPolyline(lp) => {
            let mirrored = ocs_mirrored(lp.normal).ok_or("LwPolyline(tilted_ocs)")?;
            let sign = if mirrored { -1.0 } else { 1.0 };
            let pts: Vec<[f64; 2]> = lp
                .vertices
                .iter()
                .map(|v| [sign * v.location.x, v.location.y])
                .collect();
            let bulges: Vec<f64> = lp.vertices.iter().map(|v| sign * v.bulge).collect();
            let style = PolylineJsStyle { target, layer, color_opt: &color_opt };
            emit_planar_polyline_js(&pts, &bulges, lp.is_closed, &style, code)
                .ok_or("LwPolyline(degenerate)")?;
            Ok(true)
        }
        EntityType::Polyline2D(p2) => {
            let mirrored = ocs_mirrored(p2.normal).ok_or("Polyline2D(tilted_ocs)")?;
            let sign = if mirrored { -1.0 } else { 1.0 };
            // The renderer skips a polyline whose hidden spline frame breaks
            // `polyline2d_is_valid` (`extract_polyline2d_plane`), thin or wide
            // alike, so it is refused here rather than replayed from the
            // unchecked visible curve.
            let curve = cad_kernel::entity_geom::polyline::checked_polyline2d_curve(p2)
                .ok_or("Polyline2D(corrupt_frame)")?;
            let (pts, bulges) = vertex2d_pts_bulges(&curve, sign);
            let style = PolylineJsStyle { target, layer, color_opt: &color_opt };
            emit_planar_polyline_js(&pts, &bulges, p2.flags.is_closed(), &style, code)
                .ok_or("Polyline2D(degenerate)")?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// `width` / `widths` option of a wide LWPOLYLINE or 2D POLYLINE; empty for
/// anything else and for a thin polyline. `Err` for widths that cannot be
/// written as stored: they are left out, and the caller counts
/// `POLYLINE_WIDTH` only when the curve itself is written
/// (`EmitCtx::count_polyline_width`).
fn polyline_width_opt(e: &EntityType) -> Result<String, ()> {
    match e {
        EntityType::LwPolyline(lp) => super::decompiler_ext::lwpolyline_width_opt(lp),
        EntityType::Polyline2D(p2) => super::decompiler_ext::polyline2d_width_opt(p2),
        _ => Ok(String::new()),
    }
}

/// Visible curve of a 2D `POLYLINE` for its `entities` record, as stored
/// (unchecked: the record describes the source even where `emit_curve_js`
/// refuses it).
fn polyline2d_pts_bulges(
    p2: &acadrust::entities::Polyline2D,
    sign: f64,
) -> (Vec<[f64; 2]>, Vec<f64>) {
    vertex2d_pts_bulges(&cad_kernel::entity_geom::polyline::polyline2d_curve(p2), sign)
}

fn vertex2d_pts_bulges(curve: &[acadrust::entities::Vertex2D], sign: f64) -> (Vec<[f64; 2]>, Vec<f64>) {
    curve
        .iter()
        .map(|v| ([sign * v.location.x, v.location.y], sign * v.bulge))
        .unzip()
}

fn bulge_polyline_json(
    handle: &str,
    layer: &str,
    pts: Vec<[f64; 2]>,
    bulges: Vec<f64>,
    closed: bool,
) -> Value {
    let mut ent = json!({
        "handle": handle,
        "type": "polyline",
        "layer": layer,
        "points": pts,
        "closed": closed,
    });
    if bulges.iter().any(|b| b.abs() > 1e-12) {
        ent["bulges"] = json!(bulges);
    }
    ent
}

/// Entity record for LINE, CIRCLE, ARC, LWPOLYLINE and POLYLINE2D in plan view. A curve
/// whose plane faces -Z is mirrored into world X like `emit_curve_js`; one on
/// a tilted plane keeps its OCS values and carries its `normal`.
pub(super) fn curve_to_json(e: &EntityType, handle: &str, layer: &str) -> Option<Value> {
    let plane = |n: acadrust::types::Vector3| match ocs_mirrored(n) {
        Some(true) => (-1.0, None),
        Some(false) => (1.0, None),
        None => (1.0, Some([n.x, n.y, n.z])),
    };
    let (mut ent, normal) = match e {
        EntityType::Line(l) => (
            json!({
                "handle": handle,
                "type": "line",
                "layer": layer,
                "from": [l.start.x, l.start.y],
                "to": [l.end.x, l.end.y],
            }),
            None,
        ),
        EntityType::Circle(ci) => {
            let (sx, normal) = plane(ci.normal);
            (
                json!({
                    "handle": handle,
                    "type": "circle",
                    "layer": layer,
                    "center": [sx * ci.center.x, ci.center.y],
                    "radius": ci.radius,
                }),
                normal,
            )
        }
        EntityType::Arc(ar) => {
            let (sx, normal) = plane(ar.normal);
            let (start, end) = (ar.start_angle.to_degrees(), ar.end_angle.to_degrees());
            // Mirroring x maps an angle a to 180 - a and reverses the sweep.
            let (start, end) = if sx < 0.0 { (wrap_deg(180.0 - end), wrap_deg(180.0 - start)) } else { (start, end) };
            (
                json!({
                    "handle": handle,
                    "type": "arc",
                    "layer": layer,
                    "center": [sx * ar.center.x, ar.center.y],
                    "radius": ar.radius,
                    "start_deg": start,
                    "end_deg": end,
                }),
                normal,
            )
        }
        EntityType::LwPolyline(lp) => {
            let (sx, normal) = plane(lp.normal);
            let pts: Vec<[f64; 2]> = lp.vertices.iter().map(|v| [sx * v.location.x, v.location.y]).collect();
            let bulges: Vec<f64> = lp.vertices.iter().map(|v| sx * v.bulge).collect();
            (bulge_polyline_json(handle, layer, pts, bulges, lp.is_closed), normal)
        }
        EntityType::Polyline2D(p2) => {
            let (sx, normal) = plane(p2.normal);
            let (pts, bulges) = polyline2d_pts_bulges(p2, sx);
            (bulge_polyline_json(handle, layer, pts, bulges, p2.flags.is_closed()), normal)
        }
        _ => return None,
    };
    if let Some(n) = normal {
        ent["normal"] = json!(n);
    }
    Appearance::new(e.common(), None).record(&mut ent);
    Some(ent)
}

/// `justify` option for `d.text(...)`. The anchor written for the text is its
/// alignment point (see `text_anchor_ocs`), so without this the text is replayed
/// left-aligned at that point and moves. Left/baseline, left/bottom (anchored at
/// its insertion point), Fit and Aligned need no option.
pub(super) fn text_justify_opt(t: &acadrust::entities::Text) -> &'static str {
    use acadrust::entities::{TextHorizontalAlignment as H, TextVerticalAlignment as V};
    match (t.horizontal_alignment, t.vertical_alignment) {
        (H::Center, V::Baseline) => ", justify: \"C\"",
        (H::Right, V::Baseline) => ", justify: \"R\"",
        (H::Middle, _) | (H::Center, V::Middle) => ", justify: \"MC\"",
        (H::Left, V::Middle) => ", justify: \"ML\"",
        (H::Right, V::Middle) => ", justify: \"MR\"",
        (H::Left, V::Top) => ", justify: \"TL\"",
        (H::Center, V::Top) => ", justify: \"TC\"",
        (H::Right, V::Top) => ", justify: \"TR\"",
        (H::Center, V::Bottom) => ", justify: \"BC\"",
        (H::Right, V::Bottom) => ", justify: \"BR\"",
        _ => "",
    }
}

/// Write a TEXT or MTEXT as `{target}.text(...)` / `{target}.mtext(...)`.
/// `extra_opt` builds the style, linetype and format options, and counts in
/// `loss_report` what of those it cannot write; it is only called once the
/// entity itself is going to be written, so a refused entity is counted once,
/// under its refusal reason, and never also as `TEXT_FORMAT` / `TEXT_STYLE` /
/// `MTEXT_LAYOUT` / `LINETYPE_SCALE` for options nobody will replay.
fn emit_text_js(
    e: &EntityType,
    target: &str,
    layer: &str,
    extra_opt: impl FnOnce() -> String,
    code: &mut String,
) -> Result<bool, &'static str> {
    let options = move || Appearance::new(e.common(), None).js() + fmt_lineweight_opt(e.common().line_weight).as_str() + extra_opt().as_str();
    match e {
        EntityType::Text(t) => {
            let TextPlanPose { x, y, rotation_deg: rot, .. } = text_plan_pose(t)?;
            if !x.is_finite() || !y.is_finite() || !t.height.is_finite() || t.height <= 0.0 {
                return Err("Text(invalid)");
            }
            let Some(clean) = sanitize_single_line_text(&t.value) else {
                return Err("Text(invalid_value)");
            };
            let justify = text_justify_opt(t);
            let color_opt = options();
            let _ = writeln!(
                code,
                "{target}.text({}, {}, {}, {{ layer: {}, height: {}, rotation: {}{justify}{color_opt} }});",
                fmt_num(x),
                fmt_num(y),
                js_str(&clean),
                js_str(layer),
                fmt_num(t.height),
                fmt_num(rot)
            );
            Ok(true)
        }
        EntityType::MText(m) => {
            // MTEXT keeps its insertion point and direction in WCS, so a +Z or
            // -Z plane is written as stored. A tilted plane has no plan-view
            // MTEXT: refused like TEXT and the curves instead of flattened.
            if ocs_mirrored(m.normal).is_none() {
                return Err("MText(tilted_ocs)");
            }
            let (x, y) = (m.insertion_point.x, m.insertion_point.y);
            if !x.is_finite() || !y.is_finite() || !m.height.is_finite() || m.height <= 0.0 {
                return Err("MText(invalid)");
            }
            let Some(clean) = sanitize_mtext_value(&mtext_plain_text(&m.value)) else {
                return Err("MText(invalid_value)");
            };
            let w = if m.rectangle_width.is_finite() && m.rectangle_width > 0.0 {
                m.rectangle_width
            } else {
                0.0
            };
            // A DWG MTEXT keeps its direction only in the X axis, so read the loaded baseline.
            let rot_opt = match finite_parameter(cad_kernel::mtext_rotation_deg(m)) {
                Some(deg) if deg != 0.0 => format!(", rotation: {}", fmt_num(deg)),
                _ => String::new(),
            };
            let color_opt = options();
            let _ = writeln!(
                code,
                "{target}.mtext({}, {}, {}, {{ layer: {}, height: {}, width: {}{rot_opt}{color_opt} }});",
                fmt_num(x),
                fmt_num(y),
                js_str(&clean),
                js_str(layer),
                fmt_num(m.height),
                fmt_num(w)
            );
            Ok(true)
        }
        _ => Ok(false),
    }
}

struct DimEmitCtx<'a> {
    handle: &'a str,
    layer: &'a str,
    appearance: Appearance,
    /// The text options of `DimText`, then the `lineweight` / `linetype`
    /// options the dimension sets itself.
    stroke: &'a str,
    /// The dimension's plane faces -Z (`ocs_mirrored`): its OCS angles read
    /// mirrored in plan view.
    mirrored: bool,
    entities_json: &'a mut Vec<Value>,
    code: &'a mut String,
}

fn emit_linear_dim(dl: &acadrust::entities::DimensionLinear, ctx: &mut DimEmitCtx<'_>) -> bool {
    let color_opt = ctx.appearance.js() + ctx.stroke;
    // DXF keeps the defining points (10/13/14) in WCS but the rotation (50) in
    // the dimension's OCS (210). On a -Z plane OCS x is WCS -x, so the OCS angle
    // θ measures along WCS 180° - θ, the convention of `text_plan_pose`.
    let ocs_deg = dl.rotation.to_degrees();
    let rot_deg = if ctx.mirrored { wrap_deg(180.0 - ocs_deg) } else { ocs_deg.rem_euclid(360.0) };
    let theta = if rot_deg > 0.0 && rot_deg < 360.0 {
        rot_deg.to_radians()
    } else {
        0.0
    };
    let (ux, uy) = (theta.cos(), theta.sin());
    let (dx, dy) = (dl.second_point.x - dl.first_point.x, dl.second_point.y - dl.first_point.y);
    let span = dx.hypot(dy);
    let proj = dx * ux + dy * uy;
    let (nx, ny) = (-uy, ux);
    let sep = (dl.definition_point.x - dl.second_point.x) * nx
        + (dl.definition_point.y - dl.second_point.y) * ny;
    let mut rec = json!({
        "handle": ctx.handle,
        "type": "dimension",
        "subtype": "linear",
        "layer": ctx.layer,
        "from": [dl.first_point.x, dl.first_point.y],
        "to": [dl.second_point.x, dl.second_point.y],
        "rotation_deg": rot_deg,
        "dim_line_point": [dl.definition_point.x, dl.definition_point.y],
    });
    ctx.appearance.record(&mut rec);
    ctx.entities_json.push(rec);
    if !span.is_finite()
        || !proj.is_finite()
        || proj.abs() <= 1e-6 * span.max(1.0)
        || !sep.is_finite()
        || sep.abs() <= 1e-6
    {
        return false;
    }
    let _ = writeln!(
        ctx.code,
        "d.raw({{ type: \"dimension\", mode: \"linear\", layer: {}, from: [{}, {}], to: [{}, {}], rotation_deg: {}, dim_line_point: [{}, {}]{color_opt} }});",
        js_str(ctx.layer),
        fmt_num(dl.first_point.x),
        fmt_num(dl.first_point.y),
        fmt_num(dl.second_point.x),
        fmt_num(dl.second_point.y),
        fmt_num(rot_deg),
        fmt_num(dl.definition_point.x),
        fmt_num(dl.definition_point.y),
    );
    true
}

fn emit_aligned_dim(da: &acadrust::entities::DimensionAligned, ctx: &mut DimEmitCtx<'_>) -> bool {
    let color_opt = ctx.appearance.js() + ctx.stroke;
    let (dx, dy) = (da.second_point.x - da.first_point.x, da.second_point.y - da.first_point.y);
    let len = dx.hypot(dy);
    let mut rec = json!({
        "handle": ctx.handle,
        "type": "dimension",
        "subtype": "aligned",
        "layer": ctx.layer,
        "from": [da.first_point.x, da.first_point.y],
        "to": [da.second_point.x, da.second_point.y],
        "dim_line_point": [da.definition_point.x, da.definition_point.y],
    });
    ctx.appearance.record(&mut rec);
    ctx.entities_json.push(rec);
    if !len.is_finite() || len <= 1e-9 {
        return false;
    }
    let (ux, uy) = (dx / len, dy / len);
    let (px, py) = (da.definition_point.x - da.second_point.x, da.definition_point.y - da.second_point.y);
    let perp = (px - (px * ux + py * uy) * ux).hypot(py - (px * ux + py * uy) * uy);
    if !perp.is_finite() || perp <= 1e-6 {
        return false;
    }
    let _ = writeln!(
        ctx.code,
        "d.raw({{ type: \"dimension\", mode: \"aligned\", layer: {}, from: [{}, {}], to: [{}, {}], dim_line_point: [{}, {}]{color_opt} }});",
        js_str(ctx.layer),
        fmt_num(da.first_point.x),
        fmt_num(da.first_point.y),
        fmt_num(da.second_point.x),
        fmt_num(da.second_point.y),
        fmt_num(da.definition_point.x),
        fmt_num(da.definition_point.y),
    );
    true
}

fn emit_radial_dim(
    mode: &str,
    pts: (acadrust::Vector3, acadrust::Vector3),
    leader_len: f64,
    ctx: &mut DimEmitCtx<'_>,
) -> bool {
    let (center, target) = pts;
    let offset = leader_len.max(0.0);
    let color_opt = ctx.appearance.js() + ctx.stroke;
    let mut rec = json!({
        "handle": ctx.handle,
        "type": "dimension",
        "subtype": mode,
        "layer": ctx.layer,
        "from": [center.x, center.y],
        "to": [target.x, target.y],
        "offset": offset,
    });
    ctx.appearance.record(&mut rec);
    ctx.entities_json.push(rec);
    if (target.x - center.x).hypot(target.y - center.y) <= 1e-9 {
        return false;
    }
    let _ = writeln!(
        ctx.code,
        "d.raw({{ type: \"dimension\", mode: \"{mode}\", layer: {}, from: [{}, {}], to: [{}, {}], offset: {}{color_opt} }});",
        js_str(ctx.layer),
        fmt_num(center.x),
        fmt_num(center.y),
        fmt_num(target.x),
        fmt_num(target.y),
        fmt_num(offset),
    );
    true
}

/// What a DIMENSION shows as its text and where (#1260): the text override
/// (DXF 1), the text middle point (DXF 11, OCS, placed by hand when 70 has
/// bit 128) and the dimension style (DXF 3), as `d.raw` options and record
/// fields, plus the reasons for `loss_report` of what replay cannot rebuild.
#[derive(Default)]
struct DimText {
    js: String,
    record: serde_json::Map<String, Value>,
    lost: Vec<&'static str>,
}

fn dimension_text(d: &acadrust::entities::Dimension) -> DimText {
    fn lose(out: &mut DimText, reason: &'static str) {
        if !out.lost.contains(&reason) {
            out.lost.push(reason);
        }
    }
    let base = d.base();
    let mut out = DimText::default();
    // "" and "<>" both show the measurement, which replay writes by default.
    if let Some(text) = base.text_override().filter(|s| !s.is_empty() && *s != "<>") {
        out.record.insert("text_override".into(), json!(text));
        // The same check `cad.Drawing` applies, so the emitted code never fails.
        if crate::drawing::check_text(text).is_ok() {
            let _ = write!(out.js, ", text_override: {}", js_str(text));
        } else {
            lose(&mut out, "DIMENSION_TEXT");
        }
    }
    // An unset point (the origin, not placed by hand) means the default place,
    // which replay computes itself; any other stored point is where the text is.
    let p = base.text_middle_point;
    if base.text_user_positioned || p.x != 0.0 || p.y != 0.0 {
        match crate::dimension_text_middle_wcs(d) {
            Some((x, y)) => {
                out.record.insert("text_middle_point".into(), json!([x, y]));
                let _ = write!(out.js, ", text_middle_point: [{}, {}]", fmt_num(x), fmt_num(y));
            }
            None => lose(&mut out, "DIMENSION_TEXT"),
        }
    }
    // Replay defines no dimension style but Standard, so another style (and
    // the text height, arrows and gaps it sets) is not rebuilt.
    let style = base.style_name.trim();
    if !style.is_empty() && !style.eq_ignore_ascii_case("Standard") {
        out.record.insert("style".into(), json!(style));
        lose(&mut out, "DIMENSION_STYLE");
    }
    out
}

/// How replay gets the Standard dimension style back. `cad.Drawing` sets its
/// Standard from `dimension_height` alone (`settings::set_dimension_height`),
/// so a file Standard with the sizes `dimension_height: DIMTXT` gives is
/// rebuilt by writing that option; a dimension on Standard whose style in
/// effect (DSTYLE overrides included) differs from it is counted as
/// `DIMENSION_STYLE`, as a redefined text Standard is (`standard_text_style_rebuild`).
struct StandardDimStyle {
    /// The file Standard's DIMTXT and the Standard replay creates from it, when
    /// the two draw at the same sizes.
    replay: Option<(f64, acadrust::tables::DimStyle)>,
    /// A dimension relying on `replay` was emitted.
    used: bool,
}

impl StandardDimStyle {
    fn of(doc: &CadDocument) -> Self {
        use crate::drawing::settings::{created_standard_dim_style, same_dimension_sizes};
        let replay = doc.dim_styles.get("Standard").and_then(|s| {
            let created = created_standard_dim_style(s.dimtxt).ok()?;
            same_dimension_sizes(s, &created).then_some((s.dimtxt, created))
        });
        Self { replay, used: false }
    }

    /// Whether replay draws `d`, a dimension on Standard, at its own sizes.
    fn rebuilds(&mut self, doc: &CadDocument, d: &acadrust::entities::Dimension) -> bool {
        let (Some((_, created)), Some(standard)) = (&self.replay, doc.dim_styles.get("Standard")) else {
            return false;
        };
        let in_effect = doc.dim_style_in_effect(standard, &d.base().common.extended_data);
        let ok = crate::drawing::settings::same_dimension_sizes(&in_effect, created);
        self.used |= ok;
        ok
    }

    /// The `cad.Drawing` option that rebuilds Standard, once a dimension uses it.
    fn drawing_opt(&self) -> Option<String> {
        let (h, _) = self.replay.as_ref().filter(|_| self.used)?;
        Some(format!(", dimension_height: {}", fmt_num(*h)))
    }
}

pub(super) fn decompile_dimension_entity(
    d: &acadrust::entities::Dimension,
    handle: &str,
    layer: &str,
    style: &super::decompiler_ext::ExtStyle<'_>,
    entities_json: &mut Vec<Value>,
    code: &mut String,
) -> Result<(), &'static str> {
    let normal = d.base().normal;
    let mirrored = ocs_mirrored(normal);
    let start = entities_json.len();
    let text = dimension_text(d);
    let opts = format!("{}{}", text.js, style.stroke);
    // A tilted dimension is only recorded: its code goes to a scratch buffer.
    let mut scratch = String::new();
    let mut ctx = DimEmitCtx {
        handle,
        layer,
        appearance: Appearance::new(&d.base().common, style.color),
        stroke: &opts,
        mirrored: mirrored == Some(true),
        entities_json: &mut *entities_json,
        code: if mirrored.is_some() { &mut *code } else { &mut scratch },
    };
    let ok = dispatch_dimension(d, &mut ctx);
    for rec in &mut entities_json[start..] {
        if let Some(obj) = rec.as_object_mut() {
            obj.extend(text.record.clone());
        }
    }
    if mirrored.is_none() {
        // `cad.Drawing` writes dimensions in plan view only, and flattening a
        // tilted one changes what it measures. Its record keeps the stored
        // values and carries its `normal`, like `curve_to_json`.
        for rec in &mut entities_json[start..] {
            rec["normal"] = json!([normal.x, normal.y, normal.z]);
        }
        return Err("Dimension(tilted_ocs)");
    }
    if ok {
        Ok(())
    } else {
        Err("Dimension(unsupported)")
    }
}

fn dispatch_dimension(d: &acadrust::entities::Dimension, ctx: &mut DimEmitCtx<'_>) -> bool {
    match d {
        acadrust::entities::Dimension::Linear(dl) => emit_linear_dim(dl, ctx),
        acadrust::entities::Dimension::Aligned(da) => emit_aligned_dim(da, ctx),
        acadrust::entities::Dimension::Radius(dr) => {
            emit_radial_dim("radius", (dr.angle_vertex, dr.definition_point), dr.leader_length, ctx)
        }
        acadrust::entities::Dimension::Diameter(dd) => {
            emit_radial_dim("diameter", (dd.center(), dd.angle_vertex), dd.leader_length, ctx)
        }
        acadrust::entities::Dimension::Angular3Pt(da) => {
            super::decompiler_ext::decompile_angular_3pt_dim(
                da,
                ctx.handle,
                ctx.layer,
                (ctx.appearance, ctx.stroke),
                &mut *ctx.entities_json,
                &mut *ctx.code,
            )
        }
        _ => false,
    }
}

pub(super) fn entity_type_label(e: &EntityType) -> String {
    format!("{e:?}")
        .split('(')
        .next()
        .unwrap_or("Unknown")
        .to_owned()
}

pub(super) fn collect_layout_entities<'a>(doc: &'a CadDocument, layout_name: &str) -> Vec<&'a EntityType> {
    let target_block = doc
        .objects
        .values()
        .find_map(|obj| match obj {
            acadrust::objects::ObjectType::Layout(l)
                if l.name.eq_ignore_ascii_case(layout_name) =>
            {
                Some(l.block_record)
            }
            _ => None,
        })
        .and_then(|h| doc.block_records.iter().find(|b| b.handle == h))
        .or_else(|| doc.block_records.iter().find(|b| b.is_model_space()));
    let Some(br) = target_block else {
        return Vec::new();
    };
    br.entity_handles
        .iter()
        .filter_map(|&h| doc.get_entity(h))
        .collect()
}

/// Returns the `d.linetype(...)` call that recreates a layer's linetype, or
/// `None` when `cad.Drawing` cannot rebuild it (shape/text elements, a name it
/// rejects, or a pattern outside 1..12 plain lengths).
fn linetype_def_js(doc: &CadDocument, name: &str) -> Option<String> {
    let lt = doc.line_types.get(name)?;
    if !crate::drawing::valid_name(&lt.name)
        || !(1..=12).contains(&lt.elements.len())
        || lt.elements.iter().any(|e| e.complex.is_some())
        || lt.description.chars().any(char::is_control)
    {
        return None;
    }
    // Validate the values the code will hold, the way `d.linetype` checks
    // them on replay: at least one non-zero length and a finite total.
    let pattern_q = lt.elements.iter().map(|e| finite_parameter(e.length)).collect::<Option<Vec<f64>>>()?;
    if !pattern_q.iter().any(|&v| v != 0.0) || !pattern_q.iter().map(|v| v.abs()).sum::<f64>().is_finite() {
        return None;
    }
    let pattern: Vec<String> = pattern_q.iter().map(|&v| fmt_num(v)).collect();
    let desc = if lt.description.is_empty() {
        String::new()
    } else {
        format!(", {{ description: {} }}", js_str(&lt.description))
    };
    Some(format!("d.linetype({}, [{}]{desc});", js_str(&lt.name), pattern.join(", ")))
}

/// Layer linetype option for `d.layer(...)`. Continuous (the default) needs no
/// option; a custom linetype is defined once in `defs`. A linetype that cannot
/// be rebuilt is left out and counted in `lost`.
pub(super) fn layer_linetype_opt(doc: &CadDocument, name: &str, defs: &mut Vec<(String, String)>, lost: &mut usize) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() || ["continuous", "bylayer", "byblock"].iter().any(|s| trimmed.eq_ignore_ascii_case(s)) {
        return String::new();
    }
    let key = trimmed.to_ascii_uppercase();
    if let Some((_, def)) = defs.iter().find(|(k, _)| *k == key) {
        return if def.is_empty() { lost_linetype(lost) } else { linetype_ref(doc, trimmed) };
    }
    match linetype_def_js(doc, trimmed) {
        Some(def) => {
            defs.push((key, def));
            linetype_ref(doc, trimmed)
        }
        None => {
            defs.push((key, String::new()));
            lost_linetype(lost)
        }
    }
}

fn linetype_ref(doc: &CadDocument, name: &str) -> String {
    let stored = doc.line_types.get(name).map_or(name, |lt| lt.name.as_str());
    format!(", linetype: {}", js_str(stored))
}

fn lost_linetype(lost: &mut usize) -> String {
    *lost += 1;
    String::new()
}

struct EmittedLayers {
    json: Vec<Value>,
    map: HashMap<String, String>,
    lost_linetypes: usize,
    lost_transparency: usize,
    linetype_defs: Vec<(String, String)>,
}

fn emit_layers(doc: &CadDocument, scene: &NormalizedScene, code: &mut String, include_code: bool, entity_linetypes: &[&str]) -> EmittedLayers {
    let mut layers_json = Vec::new();
    let mut linetype_defs: Vec<(String, String)> = Vec::new();
    let mut layer_code = String::new();
    let mut lost_linetypes = 0usize;
    let mut lost_transparency = 0usize;
    let mut layer_map: HashMap<String, String> = HashMap::new();
    let mut used_lower: HashSet<String> = HashSet::new();
    used_lower.insert("0".to_owned());
    layer_map.insert("0".to_owned(), "0".to_owned());
    let mut emitted_layers = 0usize;

    for ly in doc.layers.iter() {
        let rgb = ly.color.true_color_rgb().map(|(r, g, b)| [r, g, b]);
        let raw_idx = cad_kernel::reported_aci(ly.color.index().unwrap_or(7), rgb);
        let color = if (1..=255).contains(&raw_idx) { raw_idx as u8 } else { 7 };
        let is_hidden = scene.is_layer_hidden(&ly.name);
        let key = ly.name.to_ascii_lowercase();
        let safe = if key == "0" {
            "0".to_owned()
        } else if emitted_layers < MAX_EMITTED_LAYERS {
            emitted_layers += 1;
            let s = sanitize_cad_name(&ly.name, &mut used_lower, "LAYER");
            layer_map.insert(key, s.clone());
            s
        } else {
            layer_map.insert(key, "0".to_owned());
            "0".to_owned()
        };
        let mut entry = json!({
            "name": ly.name,
            "color": color,
            "linetype": ly.line_type,
            "line_weight": format!("{:?}", ly.line_weight),
            "plot": ly.is_plottable,
            "frozen": ly.is_frozen(),
            "off": ly.is_off(),
            "hidden": is_hidden,
        });
        if let Some(rgb) = rgb {
            entry["rgb"] = json!(rgb);
        }
        let tr = ly.transparency;
        if !tr.is_opaque() {
            record_transparency(&mut entry, tr);
        }
        if loses_transparency(tr) || tr.is_by_block() {
            lost_transparency += 1;
        }
        if safe != ly.name {
            entry["emitted_name"] = json!(safe);
        }
        layers_json.push(entry);
        // A layer mapped to "0" by the cap must never redefine layer zero.
        let custom_zero = ly.name == "0" && (rgb.is_some() || color != 7 || !tr.is_opaque());
        if include_code && (safe != "0" || custom_zero) {
            // Not `fmt_lineweight_opt`: layers take no named lineweight, see `fmt_layer_lineweight_opt`.
            let weight = fmt_layer_lineweight_opt(ly.line_weight);
            let linetype = layer_linetype_opt(doc, &ly.line_type, &mut linetype_defs, &mut lost_linetypes);
            let plot = if ly.is_plottable { "" } else { ", plot: false" };
            let mut appearance = match rgb {
                Some([r, g, b]) => format!("rgb: [{r}, {g}, {b}]"),
                None => format!("color: {color}"),
            };
            if tr.is_explicit() && !tr.is_opaque() {
                if let Some(pct) = transparency_option(tr) {
                    let _ = write!(appearance, ", transparency: {pct}");
                }
            }
            let _ = writeln!(layer_code, "d.layer({}, {{ {appearance}{weight}{linetype}{plot} }});", js_str(&safe));
        }
    }
    // Linetypes that objects set for themselves. A loss is counted per object
    // when it is emitted, not here.
    let mut unused = 0usize;
    for name in entity_linetypes {
        let _ = layer_linetype_opt(doc, name, &mut linetype_defs, &mut unused);
    }
    // Linetypes must exist before the layers that use them.
    for (_, def) in linetype_defs.iter().filter(|(_, def)| !def.is_empty()) {
        let _ = writeln!(code, "{def}");
    }
    code.push_str(&layer_code);
    EmittedLayers { json: layers_json, map: layer_map, lost_linetypes, lost_transparency, linetype_defs }
}

fn block_member_visible(ent: &EntityType, scene: &NormalizedScene, include_hidden: bool) -> bool {
    let ec = ent.common();
    if ec.invisible {
        return false;
    }
    include_hidden
        || ec.layer.is_empty()
        || ec.layer.eq_ignore_ascii_case("0")
        || !scene.is_layer_hidden(&ec.layer)
}

fn collect_referenced_blocks_ordered(
    doc: &CadDocument,
    entities: &[&EntityType],
    scene: &NormalizedScene,
    include_hidden: bool,
) -> Vec<String> {
    fn visit(
        doc: &CadDocument,
        key: &str,
        scene: &NormalizedScene,
        include_hidden: bool,
        state: &mut (HashSet<String>, HashSet<String>, Vec<String>),
    ) {
        if state.0.contains(key) || !state.1.insert(key.to_owned()) {
            return;
        }
        if let Some(br) = doc.block_records.iter().find(|b| b.name.eq_ignore_ascii_case(key)) {
            for &h in &br.entity_handles {
                let Some(ent) = doc.get_entity(h) else { continue };
                if !block_member_visible(ent, scene, include_hidden) {
                    continue;
                }
                if let Some(ins) = cad_kernel::as_insert(ent) {
                    let child = ins.block_name.to_ascii_lowercase();
                    visit(doc, &child, scene, include_hidden, state);
                }
            }
        }
        state.1.remove(key);
        if state.0.insert(key.to_owned()) {
            state.2.push(key.to_owned());
        }
    }

    let mut state = (HashSet::new(), HashSet::new(), Vec::new());
    for e in entities {
        if let Some(ins) = cad_kernel::as_insert(e) {
            let key = ins.block_name.to_ascii_lowercase();
            visit(doc, &key, scene, include_hidden, &mut state);
        }
    }
    state.2
}

/// Linetype names set by the objects that will be emitted: the visible
/// entities and the visible members of the blocks they transitively insert.
fn entity_linetype_names<'a>(
    doc: &'a CadDocument,
    entities: &[&'a EntityType],
    scene: &NormalizedScene,
    include_hidden: bool,
) -> Vec<&'a str> {
    let mut names: Vec<&str> = entities.iter().map(|e| e.common().linetype.as_str()).collect();
    let referenced: HashSet<String> =
        collect_referenced_blocks_ordered(doc, entities, scene, include_hidden)
            .into_iter()
            .collect();
    for br in doc.block_records.iter().filter(|br| referenced.contains(&br.name.to_ascii_lowercase())) {
        names.extend(
            br.entity_handles
                .iter()
                .filter_map(|&h| doc.get_entity(h))
                .filter(|e| block_member_visible(e, scene, include_hidden))
                .map(|e| e.common().linetype.as_str()),
        );
    }
    names.sort_unstable();
    names.dedup();
    names
}

/// `d.textStyle(name, { ... })` when `cad.Drawing` can rebuild the style
/// losslessly. Returns `None` for TrueType, empty font, fixed height, oblique,
/// vertical, mirrored, shape, annotative, xref-dependent, or invalid styles.
fn text_style_def_js(doc: &CadDocument, name: &str) -> Option<String> {
    let ts = doc.text_styles.get(name)?;
    text_style_def_from(ts, ts.font_file.trim(), ts.big_font_file.trim(), false)
}

/// How replay gets a text style used by an emitted TEXT/MTEXT/ATTDEF back.
#[derive(Clone, Debug, PartialEq, Eq)]
enum TextStyleRebuild {
    /// Standard as `new cad.Drawing(...)` already defines it; nothing to emit.
    DrawingDefault,
    /// Rebuilt by this `d.textStyle(...)` call, emitted before any entity.
    Emitted(String),
    /// Cannot be rebuilt losslessly; each entity on it is counted in loss_report.
    Lost,
}

const STANDARD_TEXT_STYLE_KEY: &str = "STANDARD";

/// DXF reads a missing or empty text style name as Standard.
fn is_standard_text_style(name: &str) -> bool {
    let name = name.trim();
    name.is_empty() || name.eq_ignore_ascii_case(STANDARD_TEXT_STYLE_KEY)
}

/// The file's Standard compared with the one `cad.Drawing` creates
/// (`drawing::settings::apply_default_standard_text_style`). A redefined
/// Standard (another font or bigfont, a width factor other than 1) is emitted
/// as `d.textStyle("Standard", ...)`, which updates the Drawing's Standard in
/// place; one `d.textStyle` cannot express (TrueType, oblique, fixed height,
/// ...) is `Lost`. A Standard with neither SHX nor TrueType font gets the same
/// fallback the loaders give it (`restore_default_standard_text_style_if_empty`).
fn standard_text_style_rebuild(doc: &CadDocument) -> TextStyleRebuild {
    use crate::drawing::settings::{DEFAULT_STANDARD_BIGFONT_FILE, DEFAULT_STANDARD_FONT_FILE};
    let Some(ts) = doc.text_styles.get("Standard") else {
        return TextStyleRebuild::DrawingDefault;
    };
    let (font, bigfont) = {
        let font = ts.font_file.trim();
        let bigfont = ts.big_font_file.trim();
        if font.is_empty() && ts.true_type_font.trim().is_empty() {
            let bigfont = if bigfont.is_empty() { DEFAULT_STANDARD_BIGFONT_FILE } else { bigfont };
            (DEFAULT_STANDARD_FONT_FILE, bigfont)
        } else {
            (font, bigfont)
        }
    };
    let Some(def) = text_style_def_from(ts, font, bigfont, true) else {
        return TextStyleRebuild::Lost;
    };
    let is_default = font.eq_ignore_ascii_case(DEFAULT_STANDARD_FONT_FILE)
        && bigfont.eq_ignore_ascii_case(DEFAULT_STANDARD_BIGFONT_FILE)
        && finite_parameter(ts.width_factor) == Some(1.0);
    if is_default {
        TextStyleRebuild::DrawingDefault
    } else {
        TextStyleRebuild::Emitted(def)
    }
}

/// `explicit_bigfont` writes `bigfont_file` even when empty, so updating an
/// existing style (Standard) clears a bigfont the replay Drawing set by default.
fn text_style_def_from(
    ts: &acadrust::tables::TextStyle,
    font_file: &str,
    bigfont: &str,
    explicit_bigfont: bool,
) -> Option<String> {
    if !crate::drawing::valid_name(&ts.name)
        || ts.is_shape_file
        || ts.xref_dependent
        || ts.is_vertical
        || ts.flags.backward
        || ts.flags.upside_down
        || ts.annotative
        || !ts.true_type_font.trim().is_empty()
        || !ts.height.is_finite()
        || ts.height != 0.0
        || !ts.oblique_angle.is_finite()
        || ts.oblique_angle != 0.0
    {
        return None;
    }
    if font_file.is_empty() {
        return None;
    }
    let wf = finite_parameter(ts.width_factor)?;
    if wf <= 0.0 {
        return None;
    }
    let mut fields = vec![format!("font_file: {}", js_str(font_file))];
    if explicit_bigfont || !bigfont.is_empty() {
        fields.push(format!("bigfont_file: {}", js_str(bigfont)));
    }
    if (wf - 1.0).abs() > 0.0 {
        fields.push(format!("width_factor: {}", fmt_num(wf)));
    }
    Some(format!(
        "d.textStyle({}, {{ {} }});",
        js_str(&ts.name),
        fields.join(", ")
    ))
}

fn entity_text_style_names<'a>(
    doc: &'a CadDocument,
    entities: &[&'a EntityType],
    scene: &NormalizedScene,
    include_hidden: bool,
) -> Vec<&'a str> {
    let style_of = |e: &'a EntityType| -> Option<&'a str> {
        match e {
            EntityType::Text(t) => Some(t.style.trim()),
            EntityType::MText(m) => Some(m.style.trim()),
            EntityType::AttributeDefinition(ad) => Some(ad.text_style.trim()),
            _ => None,
        }
        .map(|s| if is_standard_text_style(s) { "Standard" } else { s })
    };
    let mut names: Vec<&str> = entities.iter().filter_map(|e| style_of(e)).collect();
    let referenced: HashSet<String> =
        collect_referenced_blocks_ordered(doc, entities, scene, include_hidden)
            .into_iter()
            .collect();
    for br in doc
        .block_records
        .iter()
        .filter(|br| referenced.contains(&br.name.to_ascii_lowercase()))
    {
        names.extend(
            br.entity_handles
                .iter()
                .filter_map(|&h| doc.get_entity(h))
                .filter(|e| block_member_visible(e, scene, include_hidden))
                .filter_map(style_of),
        );
    }
    // Standard first, so the style cap never drops it.
    names.sort_unstable_by_key(|s| (!is_standard_text_style(s), *s));
    names.dedup();
    names
}

fn emit_text_styles(
    doc: &CadDocument,
    names: &[&str],
    code: &mut String,
    include_code: bool,
) -> Vec<(String, TextStyleRebuild)> {
    let mut defs: Vec<(String, TextStyleRebuild)> = Vec::new();
    let mut emitted = 0usize;
    for &name in names {
        let key = name.to_ascii_uppercase();
        if defs.iter().any(|(k, _)| *k == key) {
            continue;
        }
        let rebuild = if is_standard_text_style(name) {
            standard_text_style_rebuild(doc)
        } else {
            text_style_def_js(doc, name).map_or(TextStyleRebuild::Lost, TextStyleRebuild::Emitted)
        };
        let rebuild = match rebuild {
            TextStyleRebuild::Emitted(def) if emitted < MAX_EMITTED_TEXT_STYLES => {
                emitted += 1;
                if include_code {
                    let _ = writeln!(code, "{def}");
                }
                TextStyleRebuild::Emitted(def)
            }
            TextStyleRebuild::Emitted(_) => TextStyleRebuild::Lost,
            other => other,
        };
        defs.push((key, rebuild));
    }
    defs
}

fn emit_attdef_in_block(
    doc: &CadDocument,
    ad: &acadrust::entities::AttributeDefinition,
    block_key: &str,
    ctx: &mut EmitCtx,
    body: &mut String,
) -> bool {
    if ad.is_constant() {
        return false;
    }
    let reject_block = ad.is_multiline
        || ad.normal != acadrust::types::Vector3::UNIT_Z
        || ad.insertion_point.z != 0.0
        || !crate::drawing::valid_name(&ad.tag)
        || ad.tag.contains(char::is_whitespace)
        || !ad.height.is_finite()
        || ad.height <= 0.0
        || !ad.insertion_point.x.is_finite()
        || !ad.insertion_point.y.is_finite();
    if reject_block {
        ctx.bad_attdef_blocks.insert(block_key.to_owned());
        return false;
    }
    let tag_upper = ad.tag.to_ascii_uppercase();
    if ctx
        .block_attdefs
        .get(block_key)
        .is_some_and(|defs| defs.contains_key(&tag_upper))
    {
        ctx.bad_attdef_blocks.insert(block_key.to_owned());
        return false;
    }
    let default_clean = if ad.default_value.is_empty() {
        String::new()
    } else if let Some(clean) = sanitize_single_line_text(&ad.default_value) {
        clean
    } else {
        ctx.bad_attdef_blocks.insert(block_key.to_owned());
        return false;
    };
    let prompt_clean = sanitize_single_line_text(&ad.prompt).unwrap_or_else(|| ad.tag.clone());
    let (Some(x), Some(y), Some(h)) = (
        finite_parameter(ad.insertion_point.x),
        finite_parameter(ad.insertion_point.y),
        finite_parameter(ad.height),
    ) else {
        ctx.bad_attdef_blocks.insert(block_key.to_owned());
        return false;
    };
    let rot = if ad.rotation.is_finite() { ad.rotation.to_degrees() } else { 0.0 };
    let layer = ctx.safe_layer(&ad.common.layer);
    let style_opt = ctx.entity_text_style_opt(doc, &EntityType::AttributeDefinition(Box::new(ad.clone())));
    let lt = ctx.entity_linetype_opt(doc, &ad.common);
    let app = Appearance::new(&ad.common, None).js() + fmt_lineweight_opt(ad.common.line_weight).as_str() + &lt;
    let inv_opt = if ad.flags.invisible { ", invisible: true" } else { "" };
    let def_opt = if default_clean.is_empty() {
        String::new()
    } else {
        format!(", default: {}", js_str(&default_clean))
    };
    let _ = writeln!(
        body,
        "b.attdef({}, {}, {}, {{ layer: {}, height: {}, prompt: {}, rotation_deg: {}{def_opt}{inv_opt}{style_opt}{app} }});",
        js_str(&ad.tag),
        fmt_num(x),
        fmt_num(y),
        js_str(&layer),
        fmt_num(h),
        js_str(&prompt_clean),
        fmt_num(rot),
    );
    // Mirror what `b.attdef` builds from exactly the options written above.
    let mut replayed = acadrust::entities::AttributeDefinition::new(ad.tag.clone(), String::new(), String::new())
        .with_position(acadrust::types::Vector3::new(x, y, 0.0))
        .with_height(h)
        .with_rotation_degrees(rot.rem_euclid(360.0));
    replayed.alignment_point = acadrust::types::Vector3::ZERO;
    ctx.block_attdefs
        .entry(block_key.to_owned())
        .or_default()
        .insert(tag_upper, replayed);
    true
}

fn emit_block_member(
    doc: &CadDocument,
    ent: &EntityType,
    block_key: &str,
    ctx: &mut EmitCtx,
    body: &mut String,
) -> bool {
    let ec = ent.common();
    let layer = ctx.safe_layer(&ec.layer);
    let lt = ctx.entity_linetype_opt(doc, ec);
    let mut refused: Option<&'static str> = None;
    let width = polyline_width_opt(ent);
    let curve_extra = lt.clone() + width.as_deref().unwrap_or("");
    let curve = emit_curve_js(ent, "b", &layer, &curve_extra, body);
    if matches!(curve, Ok(true)) {
        ctx.count_polyline_width(&width);
    }
    let mut emitted = match curve {
        Ok(done) => done,
        Err(reason) => {
            refused = Some(reason);
            false
        }
    } || {
        let extra = || format!("{}{}{}{}", ctx.entity_text_style_opt(doc, ent), lt, ctx.text_format_opt(ent), ctx.mtext_layout_opt(ent));
        match emit_text_js(ent, "b", &layer, extra, body) {
            Ok(done) => done,
            Err(reason) => {
                refused = Some(reason);
                false
            }
        }
    };
    if !emitted && refused.is_none() {
        let style = super::decompiler_ext::ExtStyle {
            target: "b",
            color: explicit_entity_aci(ec),
            stroke: &ctx.extended_stroke_opt(doc, ent),
        };
        let handle = format!("{:X}", ec.handle.value());
        emitted = match super::decompiler_ext::try_emit_extended(
            ent,
            super::decompiler_ext::ExtSource {
                doc, handle: &handle, raw_layer: &ec.layer, safe_layer: &layer,
            },
            &style,
            &mut None,
            body,
        ) {
            Ok(Some(losses)) => {
                ctx.record_extended_losses(losses);
                true
            }
            Ok(None) => false,
            Err(reason) => {
                refused = Some(reason);
                false
            }
        };
    }
    if !emitted && refused.is_none() {
        if let EntityType::AttributeDefinition(ad) = ent {
            emitted = emit_attdef_in_block(doc, ad, block_key, ctx, body);
        } else if cad_kernel::as_insert(ent).is_some() {
            let mut none_json = None;
            let stroke = ctx.extended_stroke_opt(doc, ent);
            let mut target = EmitTarget {
                entities_json: &mut none_json,
                code: body,
            };
            return emit_insert_or_skip(
                ent,
                &EntityMeta {
                    target: "b",
                    handle: "",
                    raw_layer: &ec.layer,
                    appearance: Appearance::new(ec, explicit_entity_aci(ec)),
                    is_top_level: false,
                    stroke: &stroke,
                },
                ctx,
                &mut target,
            ) > 0;
        }
    }
    if emitted {
        if loses_transparency(ec.transparency) {
            ctx.skip("ENTITY_TRANSPARENCY");
        }
        true
    } else if let Some(reason) = refused {
        ctx.skip(reason);
        false
    } else {
        ctx.skip(&entity_type_label(ent));
        false
    }
}

fn emit_referenced_blocks(
    doc: &CadDocument,
    entities: &[&EntityType],
    scene: &NormalizedScene,
    ctx: &mut EmitCtx,
    mut out: BlockEmitOut<'_>,
) -> Vec<Value> {
    let ordered_refs = collect_referenced_blocks_ordered(doc, entities, scene, out.include_hidden);
    let mut blocks_json = Vec::new();
    for br in doc.block_records.iter() {
        if br.is_model_space() || br.is_paper_space() || br.entity_handles.is_empty() {
            continue;
        }
        if !br.name.starts_with('*') {
            blocks_json.push(json!({
                "name": br.name,
                "entity_count": br.entity_handles.len(),
            }));
        }
    }
    let mut used_lower: HashSet<String> = HashSet::new();
    for key in ordered_refs {
        if ctx.emitted_blocks.len() >= MAX_EMITTED_BLOCKS {
            break;
        }
        let Some(br) = doc.block_records.iter().find(|b| b.name.eq_ignore_ascii_case(&key)) else {
            continue;
        };
        if br.is_model_space() || br.is_paper_space() || br.entity_handles.is_empty() {
            continue;
        }
        let mut body = String::new();
        let mut count = 0usize;
        for &h in &br.entity_handles {
            let Some(ent) = doc.get_entity(h) else { continue };
            if !block_member_visible(ent, scene, out.include_hidden) {
                continue;
            }
            if emit_block_member(doc, ent, &key, ctx, &mut body) {
                count += 1;
            }
        }
        if count == 0 {
            continue;
        }
        let safe = sanitize_cad_name(&br.name, &mut used_lower, "BLK");
        let bp = cad_kernel::block_base_point(doc, &br.name);
        ctx.block_bases.insert(key.clone(), acadrust::types::Vector3::new(bp.x, bp.y, 0.0));
        ctx.block_map.insert(key, safe.clone());
        ctx.emitted_blocks.insert(safe.clone());
        if let Some(code_out) = out.code.as_deref_mut() {
            let (bx, by) = (fmt_num(bp.x), fmt_num(bp.y));
            let base_opt = if bx == "0" && by == "0" { String::new() } else { format!(", {{ base_point: [{bx}, {by}] }}") };
            let _ = writeln!(code_out, "d.block({}, (b) => {{\n{body}}}{base_opt});", js_str(&safe));
        }
    }
    blocks_json
}

fn emit_single_entity(
    doc: &CadDocument,
    e: &EntityType,
    scene: &NormalizedScene,
    ctx: &mut EmitCtx,
    target: &mut EmitTarget<'_>,
) {
    let entities_json = &mut *target.entities_json;
    let code = &mut *target.code;
    let c = e.common();
    let handle = format!("{:X}", c.handle.value());
    let raw_layer = scene.layers.canonical_name(&c.layer);
    let safe_layer = ctx.safe_layer(raw_layer);
    let color = explicit_entity_aci(c);
    let appearance = Appearance::new(c, color);
    if loses_transparency(c.transparency) {
        ctx.skip("ENTITY_TRANSPARENCY");
    }
    if ctx.emitted_count >= MAX_EMITTED_ENTITIES {
        ctx.skip("entity_cap_exceeded");
        return;
    }

    if let Some(j) = curve_to_json(e, &handle, raw_layer) {
        if let Some(list) = entities_json.as_mut() {
            list.push(j);
        }
        let width = polyline_width_opt(e);
        let lt = ctx.entity_linetype_opt(doc, c) + width.as_deref().unwrap_or("");
        match emit_curve_js(e, "d", &safe_layer, &lt, code) {
            Ok(true) => {
                ctx.emitted_count += 1;
                ctx.count_polyline_width(&width);
            }
            Ok(false) => ctx.skip(&entity_type_label(e)),
            Err(reason) => ctx.skip(reason),
        }
        return;
    }

    match e {
        EntityType::Text(t) => {
            if let Some(list) = entities_json.as_mut() {
                let mut rec = text_to_json(t, &handle, raw_layer);
                let st = t.style.trim();
                if !st.is_empty() && !st.eq_ignore_ascii_case("standard") {
                    rec["style"] = json!(doc.text_styles.get(st).map_or(st, |ts| ts.name.as_str()));
                }
                appearance.record(&mut rec);
                list.push(rec);
            }
            let extra = || format!("{}{}{}", ctx.entity_text_style_opt(doc, e), ctx.entity_linetype_opt(doc, c), ctx.text_format_opt(e));
            match emit_text_js(e, "d", &safe_layer, extra, code) {
                Ok(true) => ctx.emitted_count += 1,
                Err(reason @ "Text(tilted_ocs)") => ctx.skip(reason),
                _ => ctx.skip("Text(invalid)"),
            }
        }
        EntityType::MText(m) => {
            if let Some(list) = entities_json.as_mut() {
                let mut rec = json!({
                    "handle": handle, "type": "mtext", "layer": raw_layer,
                    "at": [m.insertion_point.x, m.insertion_point.y],
                    "value": m.value, "height": m.height, "width": m.rectangle_width,
                    "rotation_deg": cad_kernel::mtext_rotation_deg(m),
                });
                // A tilted MTEXT is refused by `emit_text_js`; its record keeps
                // the stored values and carries its `normal`, like `curve_to_json`.
                if ocs_mirrored(m.normal).is_none() {
                    rec["normal"] = json!([m.normal.x, m.normal.y, m.normal.z]);
                }
                let st = m.style.trim();
                if !st.is_empty() && !st.eq_ignore_ascii_case("standard") {
                    rec["style"] = json!(doc.text_styles.get(st).map_or(st, |ts| ts.name.as_str()));
                }
                appearance.record(&mut rec);
                list.push(rec);
            }
            let extra = || format!("{}{}{}", ctx.entity_text_style_opt(doc, e), ctx.entity_linetype_opt(doc, c), ctx.mtext_layout_opt(e));
            match emit_text_js(e, "d", &safe_layer, extra, code) {
                Ok(true) => ctx.emitted_count += 1,
                Err(reason @ "MText(tilted_ocs)") => ctx.skip(reason),
                _ => ctx.skip("MText(invalid)"),
            }
        }
        EntityType::Dimension(d) => {
            let mut tmp = Vec::new();
            let stroke = ctx.extended_stroke_opt(doc, e);
            let ok = decompile_dimension_entity(
                d.as_ref(),
                &handle,
                &safe_layer,
                &super::decompiler_ext::ExtStyle { target: "d", color, stroke: &stroke },
                &mut tmp,
                code,
            );
            if let Some(list) = entities_json.as_mut() {
                list.extend(tmp);
            }
            match ok {
                Ok(()) => {
                    ctx.emitted_count += 1;
                    let mut lost = dimension_text(d.as_ref()).lost;
                    // `dimension_text` already counts a style other than
                    // Standard; one on Standard is checked against replay's.
                    if !lost.contains(&"DIMENSION_STYLE") && !ctx.standard_dim_style.rebuilds(doc, d.as_ref()) {
                        lost.push("DIMENSION_STYLE");
                    }
                    for reason in lost {
                        ctx.skip(reason);
                    }
                }
                Err(reason) => ctx.skip(reason),
            }
        }
        other => {
            let stroke = ctx.extended_stroke_opt(doc, other);
            match super::decompiler_ext::try_emit_extended(
            other,
            super::decompiler_ext::ExtSource { doc, handle: &handle, raw_layer, safe_layer: &safe_layer },
            &super::decompiler_ext::ExtStyle { target: "d", color, stroke: &stroke },
            entities_json,
            code,
        ) {
            Ok(Some(losses)) => {
                ctx.record_extended_losses(losses);
                ctx.emitted_count += 1;
            }
            Err(reason) => ctx.skip(reason),
            Ok(None) => {
                ctx.emitted_count += emit_insert_or_skip(
                    other,
                    &EntityMeta {
                        target: "d",
                        handle: &handle,
                        raw_layer,
                        appearance,
                        is_top_level: true,
                        stroke: &stroke,
                    },
                    ctx,
                    target,
                );
            }
        }
        }
    }
}

/// Relative rounding budget between a source ATTRIB and its replayed
/// derivation (IEEE-754 epsilon × 1024 ≈ 2.27e-13): far above deg/rad and
/// affine transform round-trip noise (~1e-15), tight enough at geodetic
/// coordinates (1e7 → ~2.3e-6) to catch small grip edits (#1013).
const ATTRIB_LAYOUT_REL_TOL: f64 = 1024.0 * f64::EPSILON;

/// What replaying `d.insert(..., { attrs })` does with the ATTRIBs of `ins`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttribReplay {
    /// Every ATTRIB comes back where the source has it.
    InPlace,
    /// The values replay, but some ATTRIB comes back at its derived placement.
    Misplaced,
    /// `attach` refuses the transformed text frame, so emitting `attrs` would
    /// fail the whole replay.
    Refused,
}

/// Replays `attach` for `ins` as the emitted call writes it. `attrs` carries
/// values only, so replay re-derives every ATTRIB from each emitted ATTDEF,
/// the INSERT transform and the emitted value (`drawing::derived_attribute`);
/// an instance moved by grips, mirrored under another MIRRTEXT or restyled
/// apart from its definition comes back reset (#1013). The value is part of
/// the derivation: a reflection that keeps text readable shifts the start
/// point by the text's own advance width. `attach` derives one ATTRIB per
/// ATTDEF, so a frame any ATTDEF cannot take refuses the whole INSERT.
fn attributes_replay(
    ins: &acadrust::entities::Insert,
    attrs: &BTreeMap<String, String>,
    block_key: &str,
    at: [f64; 2],
    rot_deg: f64,
    scale: [f64; 2],
    ctx: &EmitCtx,
) -> AttribReplay {
    let (Some(defs), Some(&base)) = (ctx.block_attdefs.get(block_key), ctx.block_bases.get(block_key)) else {
        return AttribReplay::Misplaced;
    };
    let replayed = acadrust::entities::Insert::new(
        ins.block_name.clone(),
        acadrust::types::Vector3::new(at[0], at[1], 0.0),
    )
    .with_scale(scale[0], scale[1], 1.0)
    .with_rotation(rot_deg.rem_euclid(360.0).to_radians());
    // `attach` takes each ATTDEF's value from `attrs` by tag, case-blind, and
    // falls back to the definition's default for a tag `attrs` leaves out.
    let values: HashMap<String, &str> =
        attrs.iter().map(|(tag, value)| (tag.to_ascii_uppercase(), value.as_str())).collect();
    let mut derived = BTreeMap::new();
    for (tag, d) in defs {
        let value = values.get(tag.as_str()).map(|v| (*v).to_owned());
        let mirror = ctx.replay_mirror_text;
        match crate::drawing::derived_attribute(d, value, base, &replayed, mirror, ctx.replay_text.source()) {
            Ok(attr) => {
                derived.insert(tag.as_str(), attr);
            }
            Err(_) => return AttribReplay::Refused,
        }
    }
    let in_place = ins.attributes.iter().all(|a| {
        derived
            .get(a.tag.to_ascii_uppercase().as_str())
            .is_some_and(|want| same_attribute_layout(a, want))
    });
    if in_place {
        AttribReplay::InPlace
    } else {
        AttribReplay::Misplaced
    }
}

/// Compares what a reader sees of an ATTRIB's placement: position, alignment,
/// rotation, height, width, obliquing, mirror flags and extrusion. The length
/// tolerance scales with the coordinates and text height involved.
fn same_attribute_layout(
    src: &acadrust::entities::AttributeEntity,
    want: &acadrust::entities::AttributeEntity,
) -> bool {
    use std::f64::consts::TAU;
    let (p, q) = (src.insertion_point, want.insertion_point);
    // Use each point's own coordinate magnitude (never height) for IEEE-754
    // rotation round-trip slack on x and y separately from alignment_point.
    let pt_near = |a: acadrust::types::Vector3, b: acadrust::types::Vector3| {
        let mag = [a.x, a.y, b.x, b.y]
            .iter()
            .fold(1.0_f64, |m, v| m.max(v.abs()));
        let tol = ATTRIB_LAYOUT_REL_TOL * mag;
        (a.x - b.x).abs() <= tol && (a.y - b.y).abs() <= tol
    };
    let ratio = |a: f64, b: f64| (a - b).abs() <= ATTRIB_LAYOUT_REL_TOL * a.abs().max(b.abs());
    let angle = |a: f64, b: f64| {
        let d = (a - b).rem_euclid(TAU);
        d.min(TAU - d) <= ATTRIB_LAYOUT_REL_TOL
    };
    let aligned = |e: &acadrust::entities::AttributeEntity| {
        e.horizontal_alignment.to_value() != 0 || e.vertical_alignment.to_value() != 0
    };
    let (sa, wa) = (src.alignment_point, want.alignment_point);
    let (sn, wn) = (src.normal, want.normal);
    pt_near(p, q)
        && src.horizontal_alignment.to_value() == want.horizontal_alignment.to_value()
        && src.vertical_alignment.to_value() == want.vertical_alignment.to_value()
        && (!(aligned(src) || aligned(want)) || pt_near(sa, wa))
        && angle(src.rotation, want.rotation)
        && ratio(src.height, want.height)
        && ratio(src.width_factor, want.width_factor)
        && angle(src.oblique_angle, want.oblique_angle)
        && src.text_generation_flags & 6 == want.text_generation_flags & 6
        && [(sn.x, wn.x), (sn.y, wn.y), (sn.z, wn.z)]
            .iter()
            .all(|(a, b)| (a - b).abs() <= ATTRIB_LAYOUT_REL_TOL)
}

/// The `attrs` option `emit_insert_or_skip` writes for `ins`, the loss replay
/// of it reports, if any, and whether replay also adds default ATTRIBs. The
/// losses are counted only once the INSERT is actually emitted.
fn insert_attrs_option(
    ins: &acadrust::entities::Insert,
    attrs: &BTreeMap<String, String>,
    attr_upper: &HashSet<String>,
    attrs_valid: bool,
    block_key: &str,
    (at, rot_deg, scale): ([f64; 2], f64, [f64; 2]),
    ctx: &EmitCtx,
) -> (String, Option<&'static str>, bool) {
    let attdefs = ctx.block_attdefs.get(block_key);
    let (attrs_opt, attr_loss) = if attrs.is_empty() {
        (String::new(), None)
    } else if attrs_valid
        && !ctx.bad_attdef_blocks.contains(block_key)
        && attdefs.is_some_and(|defs| attr_upper.iter().all(|t| defs.contains_key(t)))
    {
        // `attrs` carries values only; replay re-derives each ATTRIB from its
        // ATTDEF, so one the source placed elsewhere comes back moved (#1013).
        match attributes_replay(ins, attrs, block_key, at, rot_deg, scale, ctx) {
            AttribReplay::InPlace => (format!(", attrs: {}", json!(attrs)), None),
            AttribReplay::Misplaced => (
                format!(", attrs: {}", json!(attrs)),
                Some("Insert(attribute_placement)"),
            ),
            AttribReplay::Refused => (String::new(), Some("Insert(attributes)")),
        }
    } else {
        (String::new(), Some("Insert(attributes)"))
    };
    // Replay attaches one ATTRIB per emitted non-constant ATTDEF, even
    // without an attrs option. Accepted tags are a unique subset, so a
    // shorter set means replay adds defaults. Dropped attrs are already a
    // loss; misplaced ones still replay, so added defaults are a second one.
    let set_loss = attr_loss != Some("Insert(attributes)")
        && attdefs.is_some_and(|defs| defs.len() > attr_upper.len());
    (attrs_opt, attr_loss, set_loss)
}

fn emit_insert_or_skip(
    e: &EntityType,
    meta: &EntityMeta<'_>,
    ctx: &mut EmitCtx,
    target: &mut EmitTarget<'_>,
) -> usize {
    let EntityMeta { target: receiver, handle, raw_layer, appearance, is_top_level, stroke } = meta;
    let color_opt = appearance.js() + stroke;
    let Some(ins) = cad_kernel::as_insert(e) else {
        ctx.skip(&entity_type_label(e));
        return 0;
    };
    let mirrored = ocs_mirrored(ins.normal);
    // In the -Z plane, reflecting world X reverses rotation and reflects local
    // X (including column spacing). Row spacing and local Y do not change.
    let sign = if mirrored == Some(true) { -1.0 } else { 1.0 };
    let x = sign * ins.insert_point.x;
    let y = ins.insert_point.y;
    let angle = ins.rotation.to_degrees();
    let rot_deg = if sign < 0.0 { wrap_deg(-angle) } else { angle };
    let (sx, sy) = (sign * ins.x_scale(), ins.y_scale());
    let mut attrs: BTreeMap<String, String> = BTreeMap::new();
    let mut attr_upper: HashSet<String> = HashSet::new();
    let mut attrs_valid = mirrored == Some(false);
    for a in &ins.attributes {
        if a.tag.is_empty() {
            attrs_valid = false;
            continue;
        }
        if !attr_upper.insert(a.tag.to_ascii_uppercase()) {
            attrs_valid = false;
        }
        if (!a.value.is_empty() && sanitize_single_line_text(&a.value).as_deref() != Some(a.value.as_str()))
            || a.value.encode_utf16().count() > 255
        {
            attrs_valid = false;
        }
        // Same first-wins rule as `cad_kernel::fold_insert_attribs`; a repeated tag already
        // cleared `attrs_valid`, so replay refuses it and reports the loss.
        attrs.entry(a.tag.clone()).or_insert_with(|| a.value.clone());
    }
    if *is_top_level {
        if let Some(list) = target.entities_json.as_mut() {
            let mut rec = json!({
                "handle": handle, "type": "insert", "layer": raw_layer,
                "block": ins.block_name, "at": [x, y], "rotation_deg": rot_deg,
                "scale_x": sx, "scale_y": sy, "attributes": attrs,
            });
            if cad_kernel::minsert_raw_cell_count(ins) > 1 {
                rec["row_count"] = json!(ins.row_count.max(1));
                rec["column_count"] = json!(ins.column_count.max(1));
                rec["row_spacing"] = json!(ins.row_spacing);
                rec["column_spacing"] = json!(sign * ins.column_spacing);
            }
            if mirrored.is_none() {
                rec["normal"] = json!([ins.normal.x, ins.normal.y, ins.normal.z]);
                rec["elevation"] = json!(ins.insert_point.z);
            }
            appearance.record(&mut rec);
            list.push(rec);
        }
    }
    if mirrored.is_none() {
        ctx.skip("Insert(tilted_ocs)");
        return 0;
    }
    let block_key = ins.block_name.to_ascii_lowercase();
    let Some(safe_blk) = ctx.block_map.get(&block_key).cloned() else {
        ctx.skip("Insert(unresolved_block)");
        return 0;
    };
    if !sx.is_finite()
        || !sy.is_finite()
        || sx.abs() < MIN_WRITER_SCALE
        || sy.abs() < MIN_WRITER_SCALE
        || !rot_deg.is_finite()
        || !cad_kernel::coord_is_valid(x)
        || !cad_kernel::coord_is_valid(y)
    {
        ctx.skip("Insert(invalid_transform)");
        return 0;
    }
    // The generated block already carries its base point. A zero base yields
    // the per-cell insertion points without applying the base offset twice.
    let Some(cells) = cad_kernel::expander::grid_cells(ins, acadrust::types::Vector3::ZERO) else {
        ctx.skip("Insert(array_limit)");
        return 0;
    };
    let count = cells.len();
    if count > MAX_EMITTED_ENTITIES.saturating_sub(ctx.emitted_count) {
        ctx.skip("entity_cap_exceeded");
        return 0;
    }
    let (attrs_opt, attr_loss, set_loss) = insert_attrs_option(
        ins,
        &attrs,
        &attr_upper,
        attrs_valid,
        &block_key,
        ([x, y], rot_deg, [sx, sy]),
        ctx,
    );
    let block = js_str(&safe_blk);
    let opts = format!(
        "{{ layer: {}, rotation_deg: {}, scale_x: {}, scale_y: {}{attrs_opt}{color_opt} }}",
        js_str(&ctx.safe_layer(raw_layer)),
        fmt_num(rot_deg),
        fmt_num(sx),
        fmt_num(sy),
    );
    let code = &mut *target.code;
    if count == 1 {
        let _ = writeln!(code, "{receiver}.insert({block}, {}, {}, {opts});", fmt_num(x), fmt_num(y));
    } else {
        // Drawing has no MINSERT primitive. Share the options once, and never
        // leave a partial grid in the output if a later cell is out of bounds.
        let start = code.len();
        code.push('[');
        for (i, cell) in cells.enumerate() {
            let [cx, cy] = cell.cell_origin;
            if !cad_kernel::coord_is_valid(cx) || !cad_kernel::coord_is_valid(cy) {
                code.truncate(start);
                ctx.skip("Insert(invalid_transform)");
                return 0;
            }
            if i != 0 {
                code.push(',');
            }
            let _ = write!(code, "[{},{}]", fmt_num(cx), fmt_num(cy));
        }
        let _ = writeln!(code, "].forEach(p => {receiver}.insert({block}, p[0], p[1], {opts}));");
        ctx.skip("Insert(array_flattened)");
    }
    // Attribute loss exists only for an INSERT that replay actually creates;
    // a grid dropped above keeps its single invalid_transform reason.
    if let Some(reason) = attr_loss {
        ctx.skip(reason);
    }
    if set_loss {
        ctx.skip("Insert(attribute_set)");
    }
    count
}

/// O(n log n) spatial point clustering using `rstar::RTree` and `petgraph::unionfind::UnionFind`.
fn cluster_points_rtree(points: &[[f64; 2]], tol: f64) -> Vec<Vec<usize>> {
    let n = points.len();
    if n == 0 {
        return Vec::new();
    }
    let items: Vec<GeomWithData<[f64; 2], usize>> = points
        .iter()
        .enumerate()
        .map(|(i, &p)| GeomWithData::new(p, i))
        .collect();
    let tree = RTree::bulk_load(items);
    let mut uf = UnionFind::new(n);
    let tol_sq = tol * tol;
    for (i, &pt) in points.iter().enumerate() {
        for nbr in tree.locate_within_distance(pt, tol_sq) {
            uf.union(i, nbr.data);
        }
    }
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for i in 0..n {
        let root = uf.find(i);
        groups.entry(root).or_default().push(i);
    }
    groups.into_values().collect()
}

/// O(n log n) circle pattern inference (sort-by-radius equal-radius grouping + R-tree concentricity).
fn infer_circle_patterns(
    circles: &[(String, [f64; 2], f64)],
    tol: f64,
) -> (Vec<Value>, Vec<Value>, Vec<Value>) {
    let mut order: Vec<usize> = (0..circles.len()).collect();
    order.sort_by(|&a, &b| circles[a].2.total_cmp(&circles[b].2));

    let mut equal_radius_groups: Vec<Value> = Vec::new();
    let mut polar_patterns: Vec<Value> = Vec::new();
    let mut start = 0usize;
    while start < order.len() {
        let r0 = circles[order[start]].2;
        let mut end = start + 1;
        while end < order.len() && (circles[order[end]].2 - r0).abs() <= tol.max(1e-5 * r0) {
            end += 1;
        }
        let grp = &order[start..end];
        if grp.len() >= 2 {
            let handles: Vec<&str> = grp.iter().map(|&i| circles[i].0.as_str()).collect();
            equal_radius_groups.push(json!({ "radius": r0, "handles": handles }));
        }
        if grp.len() >= 3 {
            let cx = grp.iter().map(|&i| circles[i].1[0]).sum::<f64>() / (grp.len() as f64);
            let cy = grp.iter().map(|&i| circles[i].1[1]).sum::<f64>() / (grp.len() as f64);
            let dists: Vec<f64> = grp
                .iter()
                .map(|&i| (circles[i].1[0] - cx).hypot(circles[i].1[1] - cy))
                .collect();
            let mean_d = dists.iter().sum::<f64>() / (dists.len() as f64);
            if mean_d > tol && dists.iter().all(|&d| (d - mean_d).abs() <= tol.max(1e-4 * mean_d)) {
                let mut angs: Vec<f64> = grp
                    .iter()
                    .map(|&i| (circles[i].1[1] - cy).atan2(circles[i].1[0] - cx).to_degrees().rem_euclid(360.0))
                    .collect();
                angs.sort_by(f64::total_cmp);
                let step = 360.0 / (angs.len() as f64);
                if angs.windows(2).all(|w| ((w[1] - w[0]) - step).abs() <= 0.5) {
                    let handles: Vec<&str> = grp.iter().map(|&i| circles[i].0.as_str()).collect();
                    polar_patterns.push(json!({
                        "center": [cx, cy],
                        "pcd_radius": mean_d,
                        "hole_radius": r0,
                        "count": grp.len(),
                        "step_deg": step,
                        "handles": handles,
                    }));
                }
            }
        }
        start = end;
    }

    let center_pts: Vec<[f64; 2]> = circles.iter().map(|c| c.1).collect();
    let concentric_groups: Vec<Value> = cluster_points_rtree(&center_pts, tol)
        .into_iter()
        .filter(|grp| grp.len() >= 2)
        .map(|grp| {
            let center = circles[grp[0]].1;
            let handles: Vec<&str> = grp.iter().map(|&i| circles[i].0.as_str()).collect();
            json!({ "center": center, "handles": handles })
        })
        .collect();
    (equal_radius_groups, concentric_groups, polar_patterns)
}

#[derive(Default)]
struct StructureAcc {
    min_x: f64,
    max_x: f64,
    min_y: f64,
    max_y: f64,
    has_pts: bool,
    endpoints: Vec<[f64; 2]>,
    horizontal_lines: Vec<String>,
    vertical_lines: Vec<String>,
    circles: Vec<(String, [f64; 2], f64)>,
}

impl StructureAcc {
    fn extend_pt(&mut self, x: f64, y: f64) {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        if !self.has_pts {
            self.min_x = x;
            self.max_x = x;
            self.min_y = y;
            self.max_y = y;
            self.has_pts = true;
        } else {
            self.min_x = self.min_x.min(x);
            self.max_x = self.max_x.max(x);
            self.min_y = self.min_y.min(y);
            self.max_y = self.max_y.max(y);
        }
    }

    fn record_entity(&mut self, e: &EntityType, handle: &str) {
        match e {
            EntityType::Line(l) => {
                self.extend_pt(l.start.x, l.start.y);
                self.extend_pt(l.end.x, l.end.y);
                self.endpoints.push([l.start.x, l.start.y]);
                self.endpoints.push([l.end.x, l.end.y]);
                let len = (l.end.x - l.start.x).hypot(l.end.y - l.start.y);
                if len > 1e-9 {
                    if (l.end.y - l.start.y).abs() <= 1e-4 * len {
                        self.horizontal_lines.push(handle.to_owned());
                    } else if (l.end.x - l.start.x).abs() <= 1e-4 * len {
                        self.vertical_lines.push(handle.to_owned());
                    }
                }
            }
            EntityType::Circle(ci) if ci.radius.is_finite() && ci.radius > 0.0 => {
                self.extend_pt(ci.center.x, ci.center.y);
                self.circles.push((handle.to_owned(), [ci.center.x, ci.center.y], ci.radius));
            }
            _ => {}
        }
    }

    fn finish(self) -> Value {
        let diag = if self.has_pts {
            (self.max_x - self.min_x).hypot(self.max_y - self.min_y).max(1.0)
        } else {
            1.0
        };
        let tol = (diag * 1e-5).max(1e-4);
        let coincident_groups = cluster_points_rtree(&self.endpoints, tol)
            .iter()
            .filter(|g| g.len() >= 2)
            .count();
        let (equal_radius_groups, concentric_groups, polar_patterns) =
            infer_circle_patterns(&self.circles, tol);
        json!({
            "tolerance": tol,
            "coincident_groups": coincident_groups,
            "horizontal_lines": self.horizontal_lines,
            "vertical_lines": self.vertical_lines,
            "equal_radius_groups": equal_radius_groups,
            "concentric_groups": concentric_groups,
            "polar_patterns": polar_patterns,
        })
    }
}

#[cfg(test)]
pub(super) fn infer_sketch_structure(entities: &[Value]) -> Value {
    let mut acc = StructureAcc::default();
    for e in entities {
        let Some(ty) = e.get("type").and_then(Value::as_str) else { continue };
        let h = e.get("handle").and_then(Value::as_str).unwrap_or("");
        if ty == "line" {
            if let (Some(a), Some(b)) = (e.get("from").and_then(Value::as_array), e.get("to").and_then(Value::as_array)) {
                if let (Some(x0), Some(y0), Some(x1), Some(y1)) = (a.first().and_then(Value::as_f64), a.get(1).and_then(Value::as_f64), b.first().and_then(Value::as_f64), b.get(1).and_then(Value::as_f64)) {
                    let mut line = acadrust::entities::Line::default();
                    line.start = acadrust::Vector3::new(x0, y0, 0.0);
                    line.end = acadrust::Vector3::new(x1, y1, 0.0);
                    acc.record_entity(&EntityType::Line(line), h);
                }
            }
        } else if ty == "circle" {
            if let (Some(c), Some(r)) = (e.get("center").and_then(Value::as_array), e.get("radius").and_then(Value::as_f64)) {
                if let (Some(cx), Some(cy)) = (c.first().and_then(Value::as_f64), c.get(1).and_then(Value::as_f64)) {
                    let mut ci = acadrust::entities::Circle::default();
                    ci.center = acadrust::Vector3::new(cx, cy, 0.0);
                    ci.radius = r;
                    acc.record_entity(&EntityType::Circle(ci), h);
                }
            }
        }
    }
    acc.finish()
}

pub(super) fn decompile_document(
    doc: &CadDocument,
    scene: &NormalizedScene,
    snapshot_version: &str,
    include_hidden: bool,
) -> Value {
    decompile_document_with_opts(
        doc,
        scene,
        snapshot_version,
        DecompileOpts {
            include_hidden,
            ..DecompileOpts::default()
        },
    )
}

pub(super) fn decompile_document_with_opts(
    doc: &CadDocument,
    scene: &NormalizedScene,
    snapshot_version: &str,
    opts: DecompileOpts,
) -> Value {
    let units = scene.units.name.clone();
    let code_units = super::construction_ir::normalize_ir_units(&units);
    let mut code = String::new();
    // Where `new cad.Drawing` takes an option known only once every entity is
    // emitted (`dimension_height`).
    let mut drawing_opts_at = None;
    if opts.include_code {
        let _ = write!(code, "const d = new cad.Drawing({{ units: {}", js_str(&code_units));
        drawing_opts_at = Some(code.len());
        let _ = writeln!(code, " }});");
    }
    let visible_entities: Vec<&EntityType> = collect_layout_entities(doc, &scene.active_layout)
        .into_iter()
        .filter(|e| {
            let c = e.common();
            !c.invisible && (opts.include_hidden || !scene.is_layer_hidden(&c.layer))
        })
        .collect();
    let entity_linetypes = entity_linetype_names(doc, &visible_entities, scene, opts.include_hidden);
    let layers = emit_layers(doc, scene, &mut code, opts.include_code, &entity_linetypes);
    let (layers_json, layer_map, lost_linetypes) = (layers.json, layers.map, layers.lost_linetypes);
    let text_styles = entity_text_style_names(doc, &visible_entities, scene, opts.include_hidden);
    let text_style_defs = emit_text_styles(doc, &text_styles, &mut code, opts.include_code);

    let mut ctx = EmitCtx {
        layer_map,
        block_map: HashMap::new(),
        block_attdefs: HashMap::new(),
        block_bases: HashMap::new(),
        replay_mirror_text: crate::drawing::created_mirror_text(),
        replay_text: crate::drawing::created_text(),
        bad_attdef_blocks: HashSet::new(),
        emitted_blocks: HashSet::new(),
        skipped_by_type: BTreeMap::new(),
        skipped_count: 0,
        emitted_count: 0,
        linetype_defs: layers.linetype_defs,
        text_style_defs,
        standard_dim_style: StandardDimStyle::of(doc),
    };
    for _ in 0..layers.lost_transparency {
        ctx.skip("LAYER_TRANSPARENCY");
    }
    for _ in 0..lost_linetypes {
        ctx.skip("LAYER_LINETYPE");
    }
    let blocks_json = emit_referenced_blocks(
        doc,
        &visible_entities,
        scene,
        &mut ctx,
        BlockEmitOut {
            include_hidden: opts.include_hidden,
            code: if opts.include_code { Some(&mut code) } else { None },
        },
    );

    let mut entities_json = if opts.include_entities { Some(Vec::new()) } else { None };
    let mut struct_acc = StructureAcc::default();
    let mut scratch_code = String::new();
    for e in visible_entities {
        let handle = format!("{:X}", e.common().handle.value());
        struct_acc.record_entity(e, &handle);
        let dst_code = if opts.include_code { &mut code } else { &mut scratch_code };
        let mut target = EmitTarget {
            entities_json: &mut entities_json,
            code: dst_code,
        };
        let before = target.entities_json.as_ref().map_or(0, Vec::len);
        emit_single_entity(doc, e, scene, &mut ctx, &mut target);
        if let Some(list) = target.entities_json.as_mut() {
            for rec in &mut list[before..] {
                super::decompiler_ext::record_stroke(e, rec);
            }
        }
        if !opts.include_code {
            scratch_code.clear();
        }
    }
    if let (Some(at), Some(opt)) = (drawing_opts_at, ctx.standard_dim_style.drawing_opt()) {
        code.insert_str(at, &opt);
    }
    let structure = struct_acc.finish();
    let lossy = ctx.skipped_count > 0;
    let replayable = ctx.emitted_count > 0 && ctx.emitted_count <= MAX_EMITTED_ENTITIES;

    json!({
        "snapshot_version": snapshot_version,
        "layout": scene.active_layout,
        "units": units,
        "layers": layers_json,
        "blocks": blocks_json,
        "entities": entities_json.unwrap_or_default(),
        "code": code,
        "structure": structure,
        "loss_report": {
            "lossy": lossy,
            "replayable": replayable,
            "emitted_entity_count": ctx.emitted_count,
            "emitted_block_count": ctx.emitted_blocks.len(),
            "skipped_count": ctx.skipped_count,
            "skipped_by_type": ctx.skipped_by_type,
        },
    })
}

#[cfg(test)]
mod name_sanitize_tests {
    use super::sanitize_cad_name;
    use std::collections::HashSet;

    #[test]
    fn sanitized_names_pass_the_drawing_symbol_name_rule_1300() {
        let mut used = HashSet::from(["0".to_owned()]);
        let quotes = "'".repeat(300);
        let raw = ["Owner's", "A,B", "A_B", "x`y", "云 墙-1", "$P#1", "''", "  ", "a\tb", quotes.as_str()];
        let got: Vec<String> = raw.iter().map(|r| sanitize_cad_name(r, &mut used, "LAYER")).collect();
        // The apostrophe is a legal extended-name character and stays as is.
        assert_eq!(&got[..7], ["Owner's", "A_B", "A_B_2", "x_y", "云 墙-1", "$P#1", "''"]);
        assert_eq!(got[7], "LAYER");
        // Symbol-table names compare case-insensitively, so "a_b" collides with
        // the earlier "A_B" and "A_B_2" and takes the next free suffix.
        assert_eq!(got[8], "a_b_3");
        assert_eq!(got[9], "'".repeat(240));
        let mut seen = HashSet::new();
        for name in &got {
            assert!(crate::drawing::valid_name(name), "{name:?}");
            assert!(seen.insert(name.to_ascii_lowercase()), "duplicate {name:?}");
        }
    }
}
