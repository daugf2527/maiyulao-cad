use super::{
    entities::{positive, valid_name},
    schema::{HatchGradientSpec, HatchLineSpec, LineTypeSpec, Point},
};
use acadrust::{
    entities::{
        hatch::{Hatch, HatchGradientPattern, HatchPattern, HatchPatternLine, HatchStyleType},
        TextHorizontalAlignment as H, TextVerticalAlignment as V,
    },
    tables::{AppId, LineType, LineTypeElement},
    types::{LineWeight, Transparency},
    CadDocument, Color, EntityType, Text, Vector2,
};
use serde::Deserialize;
use serde_json::Value;

#[derive(Clone)]
pub(super) enum Weight {
    Hundredths(i16),
    Millimeters(String),
}

const WEIGHT_EXPECTED: &str =
    "a lineweight as an integer in hundredths of mm (50) or a string in mm (\"0.50mm\")";

impl<'de> Deserialize<'de> for Weight {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct WeightVisitor;

        impl serde::de::Visitor<'_> for WeightVisitor {
            type Value = Weight;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str(WEIGHT_EXPECTED)
            }

            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Weight, E> {
                i16::try_from(v).map(Weight::Hundredths).map_err(|_| {
                    E::custom(format!(
                        "lineweight {v} is out of range; expected {WEIGHT_EXPECTED}"
                    ))
                })
            }

            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Weight, E> {
                i64::try_from(v)
                    .map_err(|_| {
                        E::custom(format!(
                            "lineweight {v} is out of range; expected {WEIGHT_EXPECTED}"
                        ))
                    })
                    .and_then(|v| self.visit_i64(v))
            }

            fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Weight, E> {
                if v.is_finite()
                    && v.fract() == 0.0
                    && v >= f64::from(i16::MIN)
                    && v <= f64::from(i16::MAX)
                {
                    return Ok(Weight::Hundredths(v as i16));
                }
                if Weight::Millimeters(v.to_string()).native().is_err() {
                    return Err(E::custom(allowed_weights()));
                }
                Err(E::custom(format!(
                    "lineweight {v} is not a whole number of hundredths of mm; pass {} or \"{v}mm\"",
                    (v * 100.0).round()
                )))
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Weight, E> {
                Ok(Weight::Millimeters(v.to_owned()))
            }
        }

        deserializer.deserialize_any(WeightVisitor)
    }
}

fn allowed_weights() -> String {
    let values = (0..=LineWeight::Default.to_dwg_index())
        .filter_map(|idx| LineWeight::from_dwg_index(idx).millimeters())
        .map(|mm| format!("{mm:.2}mm"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("expected a standard CAD lineweight in hundredths of mm (50) or a string such as \"0.50mm\". Allowed: {values}")
}

pub(crate) fn check_lineweight(raw: &Value, layer: bool) -> Result<(), crate::CadError> {
    let weight = Weight::deserialize(raw).map_err(|e| crate::CadError::invalid_args(e.to_string()))?;
    if !layer && weight.named().is_some() {
        return Ok(());
    }
    weight.native().map(|_| ()).map_err(crate::CadError::invalid_args)
}

impl Weight {
    pub fn native(self) -> Result<LineWeight, String> {
        let n = match self {
            Self::Hundredths(n) => n,
            Self::Millimeters(s) => {
                let v = s
                    .strip_suffix("mm")
                    .unwrap_or(&s)
                    .trim()
                    .parse::<f64>()
                    .map_err(|_| "invalid lineweight")?
                    * 100.;
                if !v.is_finite() || (v - v.round()).abs() > 1e-8 {
                    return Err("invalid lineweight precision".into());
                }
                v.round() as i16
            }
        };
        let w = LineWeight::Value(n);
        if LineWeight::from_dwg_index(w.to_dwg_index()) != w {
            return Err(allowed_weights());
        }
        Ok(w)
    }

    /// The names an entity accepts in addition to `native`. A layer cannot follow a layer or block.
    fn named(&self) -> Option<LineWeight> {
        let Self::Millimeters(name) = self else {
            return None;
        };
        [LineWeight::ByLayer, LineWeight::ByBlock, LineWeight::Default]
            .into_iter()
            .find(|w| name.trim().eq_ignore_ascii_case(&w.to_string()))
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RgbColor {
    rgb: [u8; 3],
}

/// Color of an entity: an ACI number, a name to follow its layer or block, or TrueColor RGB.
#[derive(Clone, Deserialize)]
#[serde(untagged)]
pub(super) enum EntityColor {
    Index(serde_json::Number),
    Name(String),
    Rgb(RgbColor),
}

impl EntityColor {
    fn native(&self) -> Option<Color> {
        match self {
            Self::Index(n) => {
                let index = u8::try_from(n.as_u64()?).ok()?;
                (index != 0).then_some(Color::Index(index))
            }
            Self::Name(s) if s.trim().eq_ignore_ascii_case("ByLayer") => Some(Color::ByLayer),
            Self::Name(s) if s.trim().eq_ignore_ascii_case("ByBlock") => Some(Color::ByBlock),
            Self::Name(_) => None,
            Self::Rgb(RgbColor { rgb: [r, g, b] }) => Some(Color::from_rgb(*r, *g, *b)),
        }
    }
}

/// Transparency of an entity or layer: AutoCAD percentage 0..=90 (or "0%".."90%"),
/// plus "ByLayer"/"ByBlock" for entities only.
#[derive(Clone, Deserialize)]
#[serde(untagged)]
pub(super) enum EntityTransparency {
    Percent(f64),
    Name(String),
}

fn parse_transparency_percent(p: f64) -> Result<Transparency, crate::CadError> {
    if !p.is_finite() || !(0.0..=90.0).contains(&p) || (p - p.round()).abs() > 1e-8 {
        return Err(crate::CadError::invalid_args(
            "transparency must be an integer percent 0..90 (0 = opaque, 90 = most transparent). Fix: pass e.g. transparency: 50 or \"50%\"",
        ));
    }
    Ok(Transparency::from_percent_points(p.round()))
}

impl EntityTransparency {
    pub(super) fn native_layer(self) -> Result<Transparency, crate::CadError> {
        match self {
            Self::Percent(p) => parse_transparency_percent(p),
            Self::Name(s) => {
                let trimmed = s.trim();
                let num = trimmed
                    .strip_suffix('%')
                    .ok_or_else(|| {
                        crate::CadError::invalid_args(
                            "layer transparency must be an integer percent 0..90 (layers cannot use \"ByLayer\"/\"ByBlock\"). Fix: pass e.g. transparency: 50 or \"50%\"",
                        )
                    })?
                    .trim()
                    .parse::<f64>()
                    .map_err(|_| {
                        crate::CadError::invalid_args(
                            "layer transparency must be an integer percent 0..90 (layers cannot use \"ByLayer\"/\"ByBlock\"). Fix: pass e.g. transparency: 50 or \"50%\"",
                        )
                    })?;
                parse_transparency_percent(num)
            }
        }
    }

    fn native_entity(self) -> Result<Transparency, crate::CadError> {
        match self {
            Self::Percent(p) => parse_transparency_percent(p),
            Self::Name(s) => {
                let trimmed = s.trim();
                if trimmed.eq_ignore_ascii_case("ByLayer") {
                    return Ok(Transparency::ByLayer);
                }
                if trimmed.eq_ignore_ascii_case("ByBlock") {
                    return Ok(Transparency::ByBlock);
                }
                let num = trimmed
                    .strip_suffix('%')
                    .ok_or_else(|| {
                        crate::CadError::invalid_args(
                            "transparency must be 0..90, \"0%\"..\"90%\", \"ByLayer\", or \"ByBlock\". Fix: pass e.g. transparency: 50 or transparency: \"ByLayer\"",
                        )
                    })?
                    .trim()
                    .parse::<f64>()
                    .map_err(|_| {
                        crate::CadError::invalid_args(
                            "transparency must be 0..90, \"0%\"..\"90%\", \"ByLayer\", or \"ByBlock\". Fix: pass e.g. transparency: 50 or transparency: \"ByLayer\"",
                        )
                    })?;
                parse_transparency_percent(num)
            }
        }
    }
}

pub(super) fn check_version_transparency(
    doc: &CadDocument,
    tr: Transparency,
    target: &str,
) -> Result<(), crate::CadError> {
    if doc.version < acadrust::DxfVersion::AC1024
        && crate::writeback::is_non_default_transparency(tr)
    {
        return Err(crate::CadError::invalid_args(format!(
            "{target} transparency requires AC1024 (2010)+ (target version is {}); remove transparency or upgrade version to AC1024/AC1027/AC1032",
            super::document::format_dwg_version(doc.version)
        )));
    }
    Ok(())
}

pub(super) fn check_doc_transparency_version(doc: &CadDocument) -> Result<(), crate::CadError> {
    if doc.version >= acadrust::DxfVersion::AC1024 {
        return Ok(());
    }
    for l in doc.layers.iter() {
        check_version_transparency(doc, l.transparency, &format!("Layer '{}'", l.name))?;
    }
    for e in doc.entities() {
        check_version_transparency(doc, e.common().transparency, "Entity")?;
    }
    Ok(())
}

pub(super) fn apply_layer_transparency(
    doc: &mut CadDocument,
    layer: &mut acadrust::Layer,
    tr: EntityTransparency,
) -> Result<(), crate::CadError> {
    let native = tr.native_layer()?;
    check_version_transparency(doc, native, &format!("Layer '{}'", layer.name))?;
    layer.transparency = native;
    if !layer.transparency.is_opaque() {
        ensure_transparency_app_id(doc)?;
    }
    Ok(())
}

pub(super) fn ensure_transparency_app_id(doc: &mut CadDocument) -> Result<(), crate::CadError> {
    if doc.app_ids.contains("AcCmTransparency") {
        return Ok(());
    }
    let mut app = AppId::new("AcCmTransparency");
    app.handle = doc.allocate_handle();
    doc.app_ids
        .add(app)
        .map_err(|e| crate::CadError::invalid_args(e.to_string()))
}

pub(super) fn layer_color(aci: u8, rgb: Option<[u8; 3]>) -> Result<Color, crate::CadError> {
    if let Some([r, g, b]) = rgb {
        return Ok(Color::from_rgb(r, g, b));
    }
    if aci == 0 {
        return Err(crate::CadError::invalid_args(
            "layer color must be 1..255 or rgb [r, g, b]. Fix: pass e.g. color: 1 or rgb: [255, 0, 0]",
        ));
    }
    Ok(Color::from_index(aci.into()))
}

#[derive(Default)]
pub(super) struct EntityProps {
    pub(super) lineweight: Option<Weight>,
    pub(super) color: Option<EntityColor>,
    pub(super) linetype: Option<String>,
    pub(super) transparency: Option<EntityTransparency>,
    /// Linetype scale of the object itself (DXF 48).
    pub(super) linetype_scale: Option<f64>,
}

/// Add the linetypes of an edit. A name the drawing already has keeps its
/// pattern, so the same request can be sent twice.
pub(super) fn add_linetypes(
    doc: &mut CadDocument,
    batch: &mut super::batch::Batch,
    specs: Vec<LineTypeSpec>,
) -> Result<(), crate::CadError> {
    let new: Vec<_> = specs
        .into_iter()
        .filter(|s| !doc.line_types.contains(&s.name))
        .collect();
    batch.new_linetypes = new.iter().map(|s| s.name.clone()).collect();
    linetypes(doc, new).map_err(crate::CadError::invalid_args)
}

pub(super) fn linetypes(doc: &mut CadDocument, specs: Vec<LineTypeSpec>) -> Result<(), String> {
    if specs.len() > 1024 {
        return Err("too many linetypes".into());
    }
    for spec in specs {
        if !valid_name(&spec.name)
            || doc.line_types.contains(&spec.name)
            || spec.pattern.len() > 12
            || !spec.pattern.iter().any(|v| *v != 0.)
            || spec.description.chars().any(char::is_control)
        {
            return Err("invalid or duplicate linetype (1..12 elements)".into());
        }
        let mut lt = LineType::new(spec.name);
        lt.handle = doc.allocate_handle();
        lt.description = spec.description;
        for length in spec.pattern {
            lt.add_element(LineTypeElement {
                length,
                complex: None,
            });
        }
        if !lt.pattern_length.is_finite() {
            return Err("invalid linetype length".into());
        }
        doc.line_types.add(lt).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub(super) fn line_type(doc: &CadDocument, name: &str) -> Result<String, String> {
    doc.line_types
        .get(name)
        .map(|l| l.name.clone())
        .ok_or_else(|| format!("unknown linetype {name}"))
}

pub(super) fn apply(
    doc: &CadDocument,
    e: &mut EntityType,
    props: EntityProps,
) -> Result<(), String> {
    let c = e.common_mut();
    if let Some(w) = props.lineweight {
        c.line_weight = match w.named() {
            Some(named) => named,
            None => w.native()?,
        };
    }
    if let Some(color) = props.color {
        c.color = color
            .native()
            .ok_or("color must be 1..255, \"ByLayer\", \"ByBlock\", or { rgb: [r, g, b] } (e.g. color: 1, \"ByLayer\", or { rgb: [255, 0, 0] })")?;
        // The DWG writer would otherwise store the color book entry again.
        c.color_name = None;
        c.color_book_handle = None;
    }
    if let Some(name) = props.linetype {
        let resolved = line_type(doc, &name)?;
        c.linetype = if resolved == "ByLayer" {
            String::new()
        } else {
            resolved
        };
        c.linetype_handle = None;
    }
    if let Some(s) = props.linetype_scale {
        if !(s.is_finite() && s > 0.) {
            return Err("linetype_scale must be a finite number > 0".into());
        }
        c.linetype_scale = s;
    }
    if let Some(tr) = props.transparency {
        let native = tr.native_entity().map_err(|e| e.message().to_owned())?;
        check_version_transparency(doc, native, "Entity")
            .map_err(|e| e.message().to_owned())?;
        c.transparency = native;
    }
    Ok(())
}

pub(crate) fn check_text(s: &str) -> Result<(), String> {
    if s.is_empty() || s.encode_utf16().count() > 255 || s.chars().any(char::is_control) {
        return Err("expected 1..255 printable UTF-16 units".into());
    }
    Ok(())
}

pub(super) fn check_optional_text(s: &str) -> Result<(), crate::CadError> {
    if s.is_empty() {
        return Ok(());
    }
    check_text(s).map_err(crate::CadError::invalid_args)
}

pub(super) fn justify(t: &mut Text, j: &str) -> Result<(), String> {
    let (h, v) = match j.to_ascii_uppercase().as_str() {
        "L" | "LEFT" => (H::Left, V::Baseline),
        "C" | "CENTER" => (H::Center, V::Baseline),
        "R" | "RIGHT" => (H::Right, V::Baseline),
        "MC" | "MIDDLE_CENTER" => (H::Center, V::Middle),
        "ML" | "MIDDLE_LEFT" => (H::Left, V::Middle),
        "MR" | "MIDDLE_RIGHT" => (H::Right, V::Middle),
        "TC" | "TOP_CENTER" => (H::Center, V::Top),
        "TL" | "TOP_LEFT" => (H::Left, V::Top),
        "TR" | "TOP_RIGHT" => (H::Right, V::Top),
        "BC" | "BOTTOM_CENTER" => (H::Center, V::Bottom),
        "BL" | "BOTTOM_LEFT" => (H::Left, V::Bottom),
        "BR" | "BOTTOM_RIGHT" => (H::Right, V::Bottom),
        _ => return Err("invalid text justification".into()),
    };
    t.horizontal_alignment = h;
    t.vertical_alignment = v;
    t.alignment_point = (h != H::Left || v != V::Baseline).then_some(t.insertion_point);
    Ok(())
}

#[derive(Default)]
pub(super) struct HatchStyleOpts<'a> {
    pub(super) name: Option<&'a str>,
    pub(super) scale: Option<f64>,
    pub(super) angle: Option<f64>,
    pub(super) origin: Option<Point>,
    pub(super) style: Option<&'a str>,
    pub(super) double: Option<bool>,
    pub(super) custom_lines: Option<&'a [HatchLineSpec]>,
    pub(super) gradient: Option<&'a HatchGradientSpec>,
}

/// Whether [`pattern`] can draw the fill named by the options of a `d.hatch`
/// call: its `pattern`, `scale`, `angleDeg`, `pattern_lines` and `gradient`.
/// Any other option is not about the fill and is left to its own check.
pub(crate) fn accepts_hatch_style(opts: &Value) -> bool {
    #[derive(Deserialize)]
    struct Fill {
        #[serde(default)]
        pattern: Option<String>,
        #[serde(default)]
        scale: Option<f64>,
        #[serde(default, rename = "angleDeg")]
        angle: Option<f64>,
        #[serde(default)]
        pattern_lines: Option<Vec<HatchLineSpec>>,
        #[serde(default)]
        gradient: Option<HatchGradientSpec>,
    }
    Fill::deserialize(opts).is_ok_and(|fill| {
        let opts = HatchStyleOpts {
            name: fill.pattern.as_deref(),
            scale: fill.scale,
            angle: fill.angle,
            custom_lines: fill.pattern_lines.as_deref(),
            gradient: fill.gradient.as_ref(),
            ..Default::default()
        };
        pattern(&mut Hatch::solid(), 0, opts).is_ok()
    })
}

/// [`pattern`] for a hatch of this drawing. HATCH gradient codes 450..470 are
/// new in AC1018: an older DXF would carry them anyway and the DWG writer drops
/// them. Only a gradient that is asked for is checked: a stored one (a
/// down-saved R2000 file) stays as it is.
pub(super) fn pattern_in(
    doc: &CadDocument,
    h: &mut Hatch,
    opts: HatchStyleOpts<'_>,
) -> Result<(), crate::CadError> {
    if opts.gradient.is_some() && doc.version < acadrust::DxfVersion::AC1018 {
        return Err(crate::CadError::invalid_args(format!(
            "HATCH gradient requires AC1018 (2004)+ (target version is {}); use a pattern or SOLID",
            super::document::format_dwg_version(doc.version)
        )));
    }
    pattern(h, doc.header.measurement, opts).map_err(crate::CadError::invalid_args)
}

pub(super) fn pattern(
    h: &mut Hatch,
    measurement: i16,
    opts: HatchStyleOpts<'_>,
) -> Result<(), String> {
    if let Some(style_str) = opts.style {
        h.style = match style_str.trim().to_ascii_lowercase().as_str() {
            "normal" => HatchStyleType::Normal,
            "outer" => HatchStyleType::Outer,
            "ignore" => HatchStyleType::Ignore,
            other => return Err(format!("invalid hatch style '{other}'; expected normal, outer, or ignore")),
        };
    }
    if let Some(grad) = opts.gradient {
        if opts.custom_lines.is_some() || opts.name.is_some_and(|n| !n.eq_ignore_ascii_case("SOLID")) {
            return Err("gradient hatch cannot be combined with a line pattern".into());
        }
        if !grad.angle_deg.is_finite() || !grad.shift.is_finite() || !(0.0..=1.0).contains(&grad.shift) {
            return Err("invalid hatch gradient parameters".into());
        }
        if grad.colors.len() != 2 {
            return Err(format!(
                "hatch gradient requires exactly 2 colors per DXF/DWG group code 453 specification (got {}); commercial CAD drops gradients with 3+ colors. Fix: pass 2 stops e.g. colors: [{{ pos: 0, rgb: [r0, g0, b0] }}, {{ pos: 1, rgb: [r1, g1, b1] }}] (for 3+ color effects, split into adjacent 2-stop gradient hatches)",
                grad.colors.len()
            ));
        }
        let grad_name = grad.name.trim().to_ascii_uppercase();
        if !matches!(grad_name.as_str(), "LINEAR" | "CYLINDER" | "SPHERICAL" | "HEMISPHERICAL" | "INVSPHERICAL" | "CURVED" | "INVCURVED" | "INVCYLINDER" | "INVHEMISPHERICAL") {
            return Err(format!("unsupported hatch gradient name '{grad_name}'"));
        }
        let mut gp = HatchGradientPattern::new();
        gp.enabled = true;
        gp.name = grad_name;
        gp.angle = grad.angle_deg.rem_euclid(360.0).to_radians();
        gp.shift = grad.shift;
        gp.is_single_color = false;
        for entry in &grad.colors {
            let color = match (entry.aci, entry.rgb) {
                (Some(aci @ 1..), None) => Color::from_index(aci.into()),
                (None, Some([r, g, b])) => Color::from_rgb(r, g, b),
                _ => return Err("gradient color entry requires either aci 1..255 or rgb [r, g, b]".into()),
            };
            if !entry.pos.is_finite() || !(0.0..=1.0).contains(&entry.pos) {
                return Err("gradient color entry requires 0..1 pos".into());
            }
            gp.add_color(entry.pos, color);
        }
        h.is_solid = true;
        h.gradient_color = gp;
        return Ok(());
    }
    // acadrust's setters transform the definition lines, including base points
    // and dash lengths. Supply unrotated lines at unit scale to both paths.
    let pat = if let Some(lines) = opts.custom_lines {
        if lines.is_empty() || lines.len() > 1024 {
            return Err("custom hatch pattern_lines must contain 1..1024 lines".into());
        }
        let mut pat = HatchPattern::new(opts.name.unwrap_or("USER"));
        for line in lines {
            if !line.angle_deg.is_finite() || !line.offset[0].is_finite() || !line.offset[1].is_finite() || line.dashes.iter().any(|d| !d.is_finite()) {
                return Err("custom hatch pattern line has non-finite values".into());
            }
            let [bx0, by0] = line.base.unwrap_or([0.0, 0.0]);
            if !bx0.is_finite() || !by0.is_finite() {
                return Err("custom hatch base point must be finite".into());
            }
            let [ox0, oy0] = line.offset;
            pat.add_line(HatchPatternLine {
                angle: line.angle_deg.to_radians(),
                base_point: Vector2::new(bx0, by0),
                offset: Vector2::new(ox0, oy0),
                dash_lengths: line.dashes.clone(),
            });
        }
        pat
    } else {
        let name_upper = opts.name.unwrap_or("SOLID").trim().to_ascii_uppercase();
        if name_upper == "SOLID" && opts.scale.is_none() && opts.angle.is_none() && opts.origin.is_none() {
            return Ok(());
        }
        // $MEASUREMENT selects the pattern library independently of $INSUNITS.
        let unit_scale = if measurement == 0 { 1.0 / 25.4 } else { 1.0 };
        let pat_lines = cad_kernel::hatch_patterns::builtin_pat_lines(&name_upper, unit_scale, 0.0)
            .ok_or_else(|| format!("unknown hatch pattern '{name_upper}'; pass SOLID, a standard acad.pat name, or pattern_lines"))?;
        let mut pat = HatchPattern::new(name_upper);
        for pl in pat_lines {
            pat.add_line(pl);
        }
        pat
    };
    let user_scale = positive(opts.scale.unwrap_or(1.0), "pattern_scale")?;
    h.is_solid = false;
    h.is_double = opts.double.unwrap_or(false);
    h.pattern = pat;
    h.set_pattern_scale(user_scale);
    h.set_pattern_angle(opts.angle.unwrap_or(0.0).rem_euclid(360.0).to_radians());
    // Keep an explicitly supplied origin (including [0, 0]) in native
    // HATCH metadata as well as applying it to the pattern-line geometry.
    if opts.origin.is_some_and(|[x, y]| !h.set_pattern_origin(Vector2::new(x, y))) {
        return Err("invalid hatch pattern origin".into());
    }
    Ok(())
}

#[cfg(test)]
mod weight_tests {
    use super::Weight;
    use acadrust::types::LineWeight;

    fn parse(v: serde_json::Value) -> Result<LineWeight, String> {
        serde_json::from_value::<Weight>(v)
            .map_err(|e| e.to_string())?
            .native()
    }

    #[test]
    fn lineweight_accepts_hundredths_and_millimetres() {
        assert_eq!(parse(serde_json::json!(50)), Ok(LineWeight::Value(50)));
        assert_eq!(parse(serde_json::json!(50.0)), Ok(LineWeight::Value(50)));
        assert_eq!(parse(serde_json::json!("0.5mm")), Ok(LineWeight::Value(50)));
    }

    #[test]
    fn lineweight_in_millimetres_as_a_number_says_what_to_pass() {
        let err = parse(serde_json::json!(0.5)).unwrap_err();
        assert!(err.contains("pass 50 or \"0.5mm\""), "{err}");
        assert!(!err.contains("untagged"), "{err}");
    }

    #[test]
    fn lineweight_of_another_type_names_the_accepted_forms() {
        let err = parse(serde_json::json!(true)).unwrap_err();
        assert!(err.contains("hundredths of mm (50)"), "{err}");
        let err = parse(serde_json::json!(70000)).unwrap_err();
        assert!(err.contains("out of range"), "{err}");
    }
}

#[cfg(test)]
mod hatch_style_tests {
    use super::accepts_hatch_style;
    use serde_json::{json, Value};

    fn lines(n: usize) -> Value {
        json!((0..n).map(|i| json!({ "angle_deg": 0, "base": [0, i], "offset": [0, 5], "dashes": [3, -1] })).collect::<Vec<_>>())
    }

    fn gradient() -> Value {
        json!({ "name": "LINEAR", "colors": [{ "pos": 0, "aci": 1 }, { "pos": 1, "rgb": [0, 0, 255] }] })
    }

    /// No create or conversion target is older than the first gradient
    /// version, so only a stored drawing can be below it.
    #[test]
    fn a_target_older_than_ac1018_cannot_be_asked_for() {
        for version in ["AC1015", "AC1018"] {
            assert!(crate::drawing::document::parse_target_dwg_version(Some(version)).is_err());
        }
    }

    #[test]
    fn fills_that_replay_are_accepted() {
        for opts in [
            json!({}),
            json!({ "layer": "0", "pattern": "SOLID", "style": "outer", "double": false }),
            json!({ "pattern": "ANSI31", "scale": 2, "angleDeg": 30 }),
            json!({ "pattern": "ansi31", "scale": 1e-9, "angleDeg": -720 }),
            // A pattern stored without a name is drawn by its lines.
            json!({ "pattern_lines": lines(1), "scale": 2, "angleDeg": 30 }),
            json!({ "pattern": "MINE", "pattern_lines": lines(1024) }),
            json!({ "gradient": gradient() }),
            json!({ "pattern": "SOLID", "gradient": gradient() }),
        ] {
            assert!(accepts_hatch_style(&opts), "{opts}");
        }
    }

    #[test]
    fn fills_that_cannot_replay_are_refused() {
        for opts in [
            // Neither a name nor lines: nothing tells replay what to draw.
            json!({ "scale": 1 }),
            json!({ "scale": 1, "angleDeg": 0 }),
            json!({ "pattern": "NOT_A_PAT", "scale": 1 }),
            json!({ "pattern": "ANSI31", "scale": 0 }),
            json!({ "pattern": "ANSI31", "scale": -1 }),
            json!({ "pattern_lines": [] }),
            json!({ "pattern": "MINE", "pattern_lines": lines(1025) }),
            json!({ "pattern_lines": [{ "angle_deg": 0, "offset": [0, 5], "dashes": [3, -1], "extra": 1 }] }),
            json!({ "pattern_lines": [{ "angle_deg": 0, "offset": [0, 5], "dashes": [null] }] }),
            json!({ "pattern": "ANSI31", "gradient": gradient() }),
            json!({ "pattern_lines": lines(1), "gradient": gradient() }),
            json!({ "gradient": { "name": "LINEAR", "colors": [{ "pos": 0, "aci": 1 }] } }),
            json!({ "pattern": 1 }),
        ] {
            assert!(!accepts_hatch_style(&opts), "{opts}");
        }
    }
}
