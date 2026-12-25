use super::{
    entities::{positive, valid_name},
    schema::{HatchGradientSpec, HatchLineSpec, LineTypeSpec, Point},
};
use acadrust::{
    entities::{
        hatch::{Hatch, HatchGradientPattern, HatchPattern, HatchPatternLine, HatchStyleType},
        TextHorizontalAlignment as H, TextVerticalAlignment as V,
    },
    tables::{LineType, LineTypeElement},
    types::LineWeight,
    CadDocument, Color, EntityType, Text, Vector2,
};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum Weight {
    Hundredths(i16),
    Millimeters(String),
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
            return Err("expected a standard CAD lineweight in hundredths of mm".into());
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

/// Color of an entity: an ACI number, or a name to follow its layer or block.
#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum EntityColor {
    Index(serde_json::Number),
    Name(String),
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
        }
    }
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
    w: Option<Weight>,
    color: Option<EntityColor>,
    lt: Option<String>,
) -> Result<(), String> {
    let c = e.common_mut();
    if let Some(w) = w {
        c.line_weight = match w.named() {
            Some(named) => named,
            None => w.native()?,
        };
    }
    if let Some(color) = color {
        c.color = color
            .native()
            .ok_or("color must be 1..255, \"ByLayer\" or \"ByBlock\"")?;
        // The DWG writer would otherwise store the color book entry again.
        c.color_name = None;
        c.color_book_handle = None;
    }
    if let Some(name) = lt {
        let resolved = line_type(doc, &name)?;
        c.linetype = if resolved == "ByLayer" {
            String::new()
        } else {
            resolved
        };
        c.linetype_handle = None;
    }
    Ok(())
}

pub(super) fn check_text(s: &str) -> Result<(), String> {
    if s.is_empty() || s.encode_utf16().count() > 255 || s.chars().any(char::is_control) {
        return Err("expected 1..255 printable UTF-16 units".into());
    }
    Ok(())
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

/// Whether [`pattern`] can draw this gradient, written as the `gradient` of a hatch entity.
pub(crate) fn accepts_hatch_gradient(name: &str, gradient: &Value) -> bool {
    HatchGradientSpec::deserialize(gradient).is_ok_and(|spec| {
        let opts = HatchStyleOpts { name: Some(name), gradient: Some(&spec), ..Default::default() };
        pattern(&mut Hatch::solid(), 0, opts).is_ok()
    })
}

pub(super) fn pattern(
    h: &mut Hatch,
    units: i16,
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
        if !grad.angle_deg.is_finite() || !grad.shift.is_finite() || !(0.0..=1.0).contains(&grad.shift) || grad.colors.is_empty() || grad.colors.len() > 8 {
            return Err("invalid hatch gradient parameters".into());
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
        gp.is_single_color = grad.colors.len() == 1;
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
    if let Some(lines) = opts.custom_lines {
        if lines.is_empty() || lines.len() > 64 {
            return Err("custom hatch pattern_lines must contain 1..64 lines".into());
        }
        let mut pat = HatchPattern::new(opts.name.unwrap_or("USER"));
        let sc = positive(opts.scale.unwrap_or(1.0), "pattern_scale")?;
        let extra = opts.angle.unwrap_or(0.0).rem_euclid(360.0).to_radians();
        // Add the lines as given: the setters below scale and rotate them.
        for line in lines {
            if !line.angle_deg.is_finite() || !line.offset[0].is_finite() || !line.offset[1].is_finite() || line.dashes.iter().any(|d| !d.is_finite()) {
                return Err("custom hatch pattern line has non-finite values".into());
            }
            let [bx0, by0] = line.base.unwrap_or([0.0, 0.0]);
            if !bx0.is_finite() || !by0.is_finite() {
                return Err("custom hatch base point must be finite".into());
            }
            pat.add_line(HatchPatternLine {
                angle: line.angle_deg.to_radians(),
                base_point: Vector2::new(bx0, by0),
                offset: Vector2::new(line.offset[0], line.offset[1]),
                dash_lengths: line.dashes.clone(),
            });
        }
        h.is_solid = false;
        h.is_double = opts.double.unwrap_or(false);
        h.pattern = pat;
        h.set_pattern_scale(sc);
        h.set_pattern_angle(extra);
        if opts.origin.is_some_and(|[x, y]| !h.set_pattern_origin(Vector2::new(x, y))) {
            return Err("invalid hatch pattern origin".into());
        }
        return Ok(());
    }
    let name_upper = opts.name.unwrap_or("SOLID").trim().to_ascii_uppercase();
    if name_upper == "SOLID" && opts.scale.is_none() && opts.angle.is_none() && opts.origin.is_none() {
        return Ok(());
    }
    let user_scale = positive(opts.scale.unwrap_or(1.0), "pattern_scale")?;
    // Only convert the units here: `set_pattern_scale` below scales the lines.
    let unit_scale = if matches!(units, 1 | 2) { 1.0 / 25.4 } else { 1.0 };
    let pat_lines = cad_kernel::hatch_patterns::builtin_pat_lines(&name_upper, unit_scale, 0.0)
        .ok_or_else(|| format!("unknown hatch pattern '{name_upper}'; pass SOLID, a standard acad.pat name, or pattern_lines"))?;
    let mut pat = HatchPattern::new(name_upper);
    for pl in pat_lines {
        pat.add_line(pl);
    }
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
