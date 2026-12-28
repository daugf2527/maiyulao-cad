//! Input primitives, limits, and geometry shape validation (`web/server/names.ts`,
//! `editing/checks.ts`, `editing/shape.ts`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MAX_NAME: usize = 255;
pub const MAX_TEXT: usize = 255;
pub const MAX_LONG_TEXT: usize = 16_384;
pub const MAX_FILL_POINTS: usize = 4096;
pub const MAX_FILL_HOLES: usize = 256;
pub const MAX_LEADER_POINTS: usize = 4096;
pub const MAX_POINTS: usize = 10_000;
pub const MAX_TARGETS: usize = 1024;
pub const MAX_CELLS: usize = 10_000;
pub const MAX_FIELDS: usize = 1000;
pub const MAX_NOTES: usize = 1000;

pub const LINE_WEIGHTS: &[i32] = &[
    0, 5, 9, 13, 15, 18, 20, 25, 30, 35, 40, 50, 53, 60, 70, 80, 90, 100, 106, 120, 140, 158, 200,
    211,
];

pub const JUSTIFIES: &[&str] = &[
    "L", "C", "R", "TL", "TC", "TR", "ML", "MC", "MR", "BL", "BC", "BR",
];

pub const HATCH_PATTERNS: &[&str] = &[
    "SOLID", "ANSI31", "ANSI32", "ANSI33", "ANSI34", "ANSI35", "ANSI36", "ANSI37", "ANSI38",
    "AR-CONC", "AR-SAND", "AR-BRSTD", "AR-HBONE", "GRAVEL", "EARTH", "CLAY", "PLAST", "DASH",
    "DOTS",
];

pub type Vec2 = [f64; 2];

/// Valid AutoCAD layer / layout / block name: non-blank, `<= 255` UTF-16 units, zero control chars.
pub fn is_name(value: &str) -> bool {
    !value.trim().is_empty()
        && value.encode_utf16().count() <= MAX_NAME
        && !value.chars().any(char::is_control)
}

/// Valid single-line text (`<= 255` UTF-16 units, zero control chars; empty string allowed).
pub fn is_line(value: &str) -> bool {
    value.encode_utf16().count() <= MAX_TEXT && !value.chars().any(char::is_control)
}

/// Valid multiline text (`<= 16,384` UTF-16 units, non-blank, only `\n` allowed as control char).
pub fn is_long_text(value: &str) -> bool {
    !value.trim().is_empty()
        && value.encode_utf16().count() <= MAX_LONG_TEXT
        && !value.chars().any(|c| c.is_control() && c != '\n')
}

/// Valid 1..=16 hex handle string.
pub fn is_handle(value: &str) -> bool {
    (1..=16).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn as_finite_f64(value: &Value) -> Option<f64> {
    value.as_f64().filter(|n| n.is_finite())
}

pub fn as_positive_f64(value: &Value) -> Option<f64> {
    as_finite_f64(value).filter(|&n| n > 0.0)
}

pub fn as_exact_int(value: &Value) -> Option<i64> {
    if let Some(i) = value.as_i64() {
        return Some(i);
    }
    if let Some(u) = value.as_u64() {
        return i64::try_from(u).ok();
    }
    let f = value.as_f64()?;
    if f.is_finite() && f.fract() == 0.0 && (-9_007_199_254_740_991.0..=9_007_199_254_740_991.0).contains(&f) {
        Some(f as i64)
    } else {
        None
    }
}

pub fn as_count(value: &Value) -> Option<u32> {
    let n = as_exact_int(value)?;
    if (1..=MAX_CELLS as i64).contains(&n) {
        Some(n as u32)
    } else {
        None
    }
}

pub fn as_vec2(value: &Value) -> Option<Vec2> {
    let arr = value.as_array()?;
    if arr.len() != 2 {
        return None;
    }
    Some([as_finite_f64(&arr[0])?, as_finite_f64(&arr[1])?])
}

pub fn as_pair(value: &Value) -> Option<[Vec2; 2]> {
    let arr = value.as_array()?;
    if arr.len() != 2 {
        return None;
    }
    Some([as_vec2(&arr[0])?, as_vec2(&arr[1])?])
}

pub fn as_one_of<'a>(value: &Value, choices: &[&'a str]) -> Option<&'a str> {
    let s = value.as_str()?;
    choices.iter().copied().find(|&c| c == s)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Shape {
    Line {
        from: Vec2,
        to: Vec2,
    },
    Polyline {
        points: Vec<Vec2>,
        bulges: Vec<f64>,
        closed: bool,
    },
    Circle {
        center: Vec2,
        radius: f64,
    },
    Arc {
        center: Vec2,
        radius: f64,
        start_deg: f64,
        end_deg: f64,
    },
    Text {
        at: Vec2,
        value: String,
        height: f64,
        rotation_deg: f64,
        #[serde(skip_serializing_if = "Option::is_none")]
        justify: Option<String>,
    },
    #[serde(rename = "mtext")]
    MText {
        at: Vec2,
        value: String,
        height: f64,
        width: f64,
    },
    Ellipse {
        center: Vec2,
        major_axis: Vec2,
        ratio: f64,
    },
    Dimension(DimensionShape),
    Hatch {
        points: Vec<Vec2>,
        bulges: Vec<f64>,
        holes: Vec<Vec<Vec2>>,
        hole_bulges: Vec<Vec<f64>>,
        pattern: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        pattern_scale: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pattern_angle: Option<f64>,
    },
    Leader {
        points: Vec<Vec2>,
        style: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
pub enum DimensionShape {
    Linear {
        from: Vec2,
        to: Vec2,
        text_middle_point: Vec2,
        style: String,
        axis: String,
        dim_line_point: Vec2,
    },
    Aligned {
        from: Vec2,
        to: Vec2,
        text_middle_point: Vec2,
        style: String,
        dim_line_point: Vec2,
    },
    Radius {
        from: Vec2,
        to: Vec2,
        text_middle_point: Vec2,
        style: String,
        offset: f64,
    },
    Diameter {
        from: Vec2,
        to: Vec2,
        text_middle_point: Vec2,
        style: String,
        offset: f64,
    },
    Angular {
        from: Vec2,
        to: Vec2,
        text_middle_point: Vec2,
        style: String,
        vertex: Vec2,
        offset: f64,
    },
}

fn parse_ring(points_val: &Value, bulges_val: &Value) -> Option<(Vec<Vec2>, Vec<f64>)> {
    let pts_arr = points_val.as_array()?;
    let bulges_arr = bulges_val.as_array()?;
    if pts_arr.len() <= 1 || pts_arr.len() > MAX_POINTS || bulges_arr.len() != pts_arr.len() {
        return None;
    }
    let points: Option<Vec<Vec2>> = pts_arr.iter().map(as_vec2).collect();
    let bulges: Option<Vec<f64>> = bulges_arr.iter().map(as_finite_f64).collect();
    Some((points?, bulges?))
}

fn parse_dimension(obj: &serde_json::Map<String, Value>) -> Option<DimensionShape> {
    let from = as_vec2(obj.get("from")?)?;
    let to = as_vec2(obj.get("to")?)?;
    let text_middle_point = as_vec2(obj.get("text_middle_point")?)?;
    let style = obj.get("style")?.as_str().filter(|s| is_name(s))?.to_string();
    let mode = obj.get("mode")?.as_str()?;
    match mode {
        "linear" => {
            let axis = as_one_of(obj.get("axis")?, &["x", "y"])?.to_string();
            let dim_line_point = as_vec2(obj.get("dim_line_point")?)?;
            Some(DimensionShape::Linear { from, to, text_middle_point, style, axis, dim_line_point })
        }
        "aligned" => {
            let dim_line_point = as_vec2(obj.get("dim_line_point")?)?;
            Some(DimensionShape::Aligned { from, to, text_middle_point, style, dim_line_point })
        }
        "radius" => {
            let offset = as_finite_f64(obj.get("offset")?).filter(|&v| v >= 0.0)?;
            Some(DimensionShape::Radius { from, to, text_middle_point, style, offset })
        }
        "diameter" => {
            let offset = as_finite_f64(obj.get("offset")?).filter(|&v| v >= 0.0)?;
            Some(DimensionShape::Diameter { from, to, text_middle_point, style, offset })
        }
        "angular" => {
            let vertex = as_vec2(obj.get("vertex")?)?;
            let offset = as_positive_f64(obj.get("offset")?)?;
            Some(DimensionShape::Angular { from, to, text_middle_point, style, vertex, offset })
        }
        _ => None,
    }
}

fn parse_hatch(obj: &serde_json::Map<String, Value>) -> Option<Shape> {
    let (points, bulges) = parse_ring(obj.get("points")?, obj.get("bulges")?)?;
    let holes_arr = obj.get("holes")?.as_array()?;
    let hole_bulges_arr = obj.get("hole_bulges")?.as_array()?;
    if holes_arr.len() > MAX_FILL_HOLES || hole_bulges_arr.len() != holes_arr.len() {
        return None;
    }
    let mut holes = Vec::with_capacity(holes_arr.len());
    let mut hole_bulges = Vec::with_capacity(hole_bulges_arr.len());
    let mut total_pts = points.len();
    for (hp, hb) in holes_arr.iter().zip(hole_bulges_arr.iter()) {
        let (p, b) = parse_ring(hp, hb)?;
        total_pts = total_pts.saturating_add(p.len());
        holes.push(p);
        hole_bulges.push(b);
    }
    if total_pts > MAX_FILL_POINTS {
        return None;
    }
    let pattern = as_one_of(obj.get("pattern")?, HATCH_PATTERNS)?.to_string();
    let (pattern_scale, pattern_angle) = if pattern == "SOLID" {
        (None, None)
    } else {
        let scale = as_positive_f64(obj.get("pattern_scale")?)?;
        let angle = as_finite_f64(obj.get("pattern_angle")?)?;
        (Some(scale), Some(angle))
    };
    Some(Shape::Hatch {
        points,
        bulges,
        holes,
        hole_bulges,
        pattern,
        pattern_scale,
        pattern_angle,
    })
}

/// Parse and sanitize a single new geometry shape, stripping unknown fields (`web/server/editing/shape.ts`).
pub fn parse_shape(raw: &Value) -> Option<Shape> {
    let obj = raw.as_object()?;
    let kind = obj.get("type")?.as_str()?;
    match kind {
        "line" => Some(Shape::Line {
            from: as_vec2(obj.get("from")?)?,
            to: as_vec2(obj.get("to")?)?,
        }),
        "polyline" => {
            let (points, bulges) = parse_ring(obj.get("points")?, obj.get("bulges")?)?;
            let closed = obj.get("closed").and_then(Value::as_bool).unwrap_or(false);
            Some(Shape::Polyline { points, bulges, closed })
        }
        "circle" => Some(Shape::Circle {
            center: as_vec2(obj.get("center")?)?,
            radius: as_positive_f64(obj.get("radius")?)?,
        }),
        "arc" => Some(Shape::Arc {
            center: as_vec2(obj.get("center")?)?,
            radius: as_positive_f64(obj.get("radius")?)?,
            start_deg: as_finite_f64(obj.get("start_deg")?)?,
            end_deg: as_finite_f64(obj.get("end_deg")?)?,
        }),
        "ellipse" => {
            let ratio = as_positive_f64(obj.get("ratio")?).filter(|&r| r <= 1.0)?;
            Some(Shape::Ellipse {
                center: as_vec2(obj.get("center")?)?,
                major_axis: as_vec2(obj.get("major_axis")?)?,
                ratio,
            })
        }
        "text" => {
            let at = as_vec2(obj.get("at")?)?;
            let height = as_positive_f64(obj.get("height")?)?;
            let rotation_deg = as_finite_f64(obj.get("rotation_deg")?)?;
            let value = obj.get("value")?.as_str().filter(|s| is_line(s) && !s.is_empty())?.to_string();
            let justify = match obj.get("justify") {
                None => None,
                Some(v) => Some(as_one_of(v, JUSTIFIES)?.to_string()),
            };
            Some(Shape::Text { at, value, height, rotation_deg, justify })
        }
        "mtext" => {
            let at = as_vec2(obj.get("at")?)?;
            let value = obj.get("value")?.as_str().filter(|s| is_long_text(s))?.to_string();
            let height = as_positive_f64(obj.get("height")?)?;
            let width = as_finite_f64(obj.get("width")?).filter(|&w| w >= 0.0)?;
            Some(Shape::MText { at, value, height, width })
        }
        "leader" => {
            let arr = obj.get("points")?.as_array()?;
            if arr.len() <= 1 || arr.len() > MAX_LEADER_POINTS {
                return None;
            }
            let points: Option<Vec<Vec2>> = arr.iter().map(as_vec2).collect();
            let style = obj.get("style")?.as_str().filter(|s| is_name(s))?.to_string();
            Some(Shape::Leader { points: points?, style })
        }
        "dimension" => Some(Shape::Dimension(parse_dimension(obj)?)),
        "hatch" => parse_hatch(obj),
        _ => None,
    }
}
