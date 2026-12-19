use super::{
    entities::{positive, valid_name},
    schema::{LineTypeSpec, Point},
};
use acadrust::{
    entities::{
        hatch::{Hatch, HatchPattern, HatchPatternLine},
        TextHorizontalAlignment as H, TextVerticalAlignment as V,
    },
    tables::{LineType, LineTypeElement},
    types::LineWeight,
    CadDocument, Color, EntityType, Text, Vector2,
};
use serde::Deserialize;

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
    color: Option<u8>,
    lt: Option<String>,
) -> Result<(), String> {
    let c = e.common_mut();
    if let Some(w) = w {
        c.line_weight = w.native()?;
    }
    if let Some(index) = color {
        if index == 0 {
            return Err("color must be 1..255".into());
        }
        c.color = Color::from_index(index.into());
        c.color_name = None;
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

pub(super) fn pattern(
    h: &mut Hatch,
    units: i16,
    name: Option<&str>,
    scale: Option<f64>,
    angle: Option<f64>,
    origin: Option<Point>,
) -> Result<(), String> {
    match name.unwrap_or("SOLID").to_ascii_uppercase().as_str() {
        "SOLID" if scale.is_none() && angle.is_none() && origin.is_none() => return Ok(()),
        "ANSI31" => {}
        _ => return Err("expected SOLID without pattern options, or ANSI31".into()),
    }
    // ANSI31 starts at 45 degrees; DXF pattern_angle is an additional rotation.
    let pitch = if matches!(units, 1 | 2) { 0.125 } else { 3.175 };
    let d = pitch * std::f64::consts::FRAC_1_SQRT_2;
    let mut pat = HatchPattern::new("ANSI31");
    pat.add_line(HatchPatternLine {
        angle: std::f64::consts::FRAC_PI_4,
        base_point: Vector2::ZERO,
        offset: Vector2::new(-d, d),
        dash_lengths: vec![],
    });
    h.is_solid = false;
    h.pattern = pat;
    h.set_pattern_scale(positive(scale.unwrap_or(1.), "pattern_scale")?);
    h.set_pattern_angle(angle.unwrap_or(0.).rem_euclid(360.).to_radians());
    // Keep an explicitly supplied origin (including [0, 0]) in native
    // HATCH metadata as well as applying it to the pattern-line geometry.
    if origin.is_some_and(|[x, y]| !h.set_pattern_origin(Vector2::new(x, y))) {
        return Err("invalid hatch pattern origin".into());
    }
    Ok(())
}
