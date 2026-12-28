//! Request validation and typed AST for `POST /api/docs/:id/edit`
//! (`web/server/editing/request.ts`).

use super::checks::{
    as_count, as_exact_int, as_finite_f64, as_one_of, as_pair, as_positive_f64, as_vec2,
    is_handle, is_line, is_name, parse_shape, Shape, Vec2, LINE_WEIGHTS, MAX_CELLS, MAX_FIELDS,
    MAX_LONG_TEXT, MAX_TARGETS,
};
use crate::backend::WebError;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditTarget {
    pub handle_hex: String,
    pub etype: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnLook {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub linetype: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lineweight: Option<i32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub linetype: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lineweight: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attributes: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtendSpec {
    pub to: String,
    pub end: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum CutOp {
    Delete {
        handle_hex: String,
    },
    Break {
        handle_hex: String,
        at: Vec2,
        to: Vec2,
    },
    Trim {
        handle_hex: String,
        across: [Vec2; 2],
        pick: Vec2,
    },
    Extend {
        handle_hex: String,
        to: String,
        end: String,
    },
}

impl CutOp {
    pub fn handle_hex(&self) -> &str {
        match self {
            Self::Delete { handle_hex }
            | Self::Break { handle_hex, .. }
            | Self::Trim { handle_hex, .. }
            | Self::Extend { handle_hex, .. } => handle_hex,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AddAction {
    pub layer: String,
    pub look: OwnLook,
    pub shapes: Vec<Shape>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum EachAction {
    Move { delta: Vec2 },
    Copy { delta: Vec2 },
    Delete,
    Set(Settings),
    Rotate {
        center: Vec2,
        angle_deg: f64,
        #[serde(skip_serializing_if = "Option::is_none")]
        copy_at: Option<Vec2>,
    },
    Scale {
        center: Vec2,
        factor: f64,
        #[serde(skip_serializing_if = "Option::is_none")]
        copy_at: Option<Vec2>,
    },
    Mirror {
        axis: [Vec2; 2],
        keep_source: bool,
    },
    Array {
        rows: u32,
        cols: u32,
        spacing: Vec2,
    },
    Polar {
        center: Vec2,
        items: u32,
        step_deg: f64,
    },
    Cuts {
        cuts: Vec<CutOp>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum CurveAction {
    Offset { distance: f64, side: String },
    Extend { to: String, end: String },
    Break {
        at: Vec2,
        #[serde(skip_serializing_if = "Option::is_none")]
        to: Option<Vec2>,
    },
    #[serde(rename = "draw_order")]
    DrawOrder {
        #[serde(skip_serializing_if = "Option::is_none")]
        to: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        below: Option<Vec<String>>,
    },
    Join { tolerance: f64 },
    Fillet { radius: f64, picks: [Vec2; 2] },
    Chamfer { distance: f64, distance2: f64, picks: [Vec2; 2] },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum EditAction {
    Add(AddAction),
    Each(EachAction),
    Curve(CurveAction),
}

#[derive(Debug, Clone, PartialEq)]
pub struct EditRequest {
    pub action: EditAction,
    pub targets: Vec<EditTarget>,
}

/// Validate and normalize an edit JSON body (`web/server/editing/request.ts::parseEdit`).
pub fn parse_edit(body: &Value) -> Result<EditRequest, WebError> {
    let bad_edit = || WebError::unprocessable("BAD_EDIT", "That change is not valid.");
    let Some(obj) = body.as_object() else {
        return Err(bad_edit());
    };
    let Some(action_obj) = obj.get("action").and_then(Value::as_object) else {
        return Err(bad_edit());
    };
    let op = action_obj.get("op").and_then(Value::as_str).unwrap_or("");
    let action = if op == "add" {
        EditAction::Add(parse_add(action_obj).ok_or_else(bad_edit)?)
    } else {
        parse_change(op, action_obj).ok_or_else(bad_edit)?
    };
    let targets = if matches!(action, EditAction::Add(_)) {
        Vec::new()
    } else {
        parse_targets(obj.get("targets")).ok_or_else(bad_edit)?
    };
    if !matches!(action, EditAction::Add(_)) && (targets.is_empty() || !is_about_targets(&action, &targets)) {
        return Err(bad_edit());
    }
    if count_of(&action, &targets) > MAX_TARGETS {
        return Err(WebError::unprocessable(
            "EDIT_TOO_MANY",
            "That is too many objects for one change.",
        ));
    }
    Ok(EditRequest { action, targets })
}

fn parse_look(obj: &Map<String, Value>) -> Option<OwnLook> {
    let color = match obj.get("color") {
        None => None,
        Some(v) => {
            let c = as_exact_int(v).filter(|&n| (1..=255).contains(&n))?;
            Some(c as u16)
        }
    };
    let linetype = match obj.get("linetype") {
        None => None,
        Some(v) => Some(v.as_str().filter(|s| is_name(s))?.to_string()),
    };
    let lineweight = match obj.get("lineweight") {
        None => None,
        Some(v) => {
            let lw = as_exact_int(v).and_then(|n| i32::try_from(n).ok())?;
            if !LINE_WEIGHTS.contains(&lw) {
                return None;
            }
            Some(lw)
        }
    };
    Some(OwnLook {
        color,
        linetype,
        lineweight,
    })
}

fn parse_add(obj: &Map<String, Value>) -> Option<AddAction> {
    let look = parse_look(obj)?;
    let layer = obj.get("layer")?.as_str().filter(|s| is_name(s))?.to_string();
    let arr = obj.get("shapes")?.as_array()?;
    if arr.is_empty() {
        return None;
    }
    let shapes: Option<Vec<Shape>> = arr.iter().map(parse_shape).collect();
    Some(AddAction {
        layer,
        look,
        shapes: shapes?,
    })
}

fn parse_fields(value: &Value) -> Option<BTreeMap<String, String>> {
    let map = value.as_object()?;
    if map.is_empty() || map.len() > MAX_FIELDS {
        return None;
    }
    let mut out = BTreeMap::new();
    for (tag, val) in map {
        let text = val.as_str()?;
        if !is_name(tag) || !is_line(text) {
            return None;
        }
        out.insert(tag.clone(), text.to_string());
    }
    Some(out)
}

fn parse_settings(obj: &Map<String, Value>) -> Option<Settings> {
    let look = parse_look(obj)?;
    let layer = match obj.get("layer") {
        None => None,
        Some(v) => Some(v.as_str().filter(|s| is_name(s))?.to_string()),
    };
    let value = match obj.get("value") {
        None => None,
        Some(v) => Some(
            v.as_str()
                .filter(|s| !s.trim().is_empty() && s.encode_utf16().count() <= MAX_LONG_TEXT)?
                .to_string(),
        ),
    };
    let attributes = match obj.get("attributes") {
        None => None,
        Some(v) => Some(parse_fields(v)?),
    };
    let count = usize::from(look.color.is_some())
        + usize::from(look.linetype.is_some())
        + usize::from(look.lineweight.is_some())
        + usize::from(layer.is_some())
        + usize::from(value.is_some())
        + usize::from(attributes.is_some());
    if count == 0 || (attributes.is_some() && count > 1) {
        return None;
    }
    Some(Settings {
        color: look.color,
        linetype: look.linetype,
        lineweight: look.lineweight,
        layer,
        value,
        attributes,
    })
}

fn parse_extend(obj: &Map<String, Value>) -> Option<ExtendSpec> {
    let to = obj.get("to")?.as_str().filter(|s| is_handle(s))?.to_string();
    let end = as_one_of(obj.get("end")?, &["start", "end"])?.to_string();
    Some(ExtendSpec { to, end })
}

fn parse_cut(raw: &Value) -> Option<CutOp> {
    let obj = raw.as_object()?;
    let handle_hex = obj.get("handle_hex")?.as_str().filter(|s| is_handle(s))?.to_string();
    match obj.get("op")?.as_str()? {
        "delete" => Some(CutOp::Delete { handle_hex }),
        "break" => Some(CutOp::Break {
            handle_hex,
            at: as_vec2(obj.get("at")?)?,
            to: as_vec2(obj.get("to")?)?,
        }),
        "trim" => Some(CutOp::Trim {
            handle_hex,
            across: as_pair(obj.get("across")?)?,
            pick: as_vec2(obj.get("pick")?)?,
        }),
        "extend" => {
            let ext = parse_extend(obj)?;
            Some(CutOp::Extend {
                handle_hex,
                to: ext.to,
                end: ext.end,
            })
        }
        _ => None,
    }
}

fn parse_change(op: &str, obj: &Map<String, Value>) -> Option<EditAction> {
    let copy_at = obj.get("copy_at").and_then(as_vec2);
    match op {
        "delete" => Some(EditAction::Each(EachAction::Delete)),
        "set" => Some(EditAction::Each(EachAction::Set(parse_settings(obj)?))),
        "move" => Some(EditAction::Each(EachAction::Move { delta: as_vec2(obj.get("delta")?)? })),
        "copy" => Some(EditAction::Each(EachAction::Copy { delta: as_vec2(obj.get("delta")?)? })),
        "rotate" => Some(EditAction::Each(EachAction::Rotate {
            center: as_vec2(obj.get("center")?)?,
            angle_deg: as_finite_f64(obj.get("angle_deg")?)?,
            copy_at,
        })),
        "scale" => Some(EditAction::Each(EachAction::Scale {
            center: as_vec2(obj.get("center")?)?,
            factor: as_positive_f64(obj.get("factor")?)?,
            copy_at,
        })),
        "mirror" => Some(EditAction::Each(EachAction::Mirror {
            axis: as_pair(obj.get("axis")?)?,
            keep_source: obj.get("keep_source").and_then(Value::as_bool) == Some(true),
        })),
        "array" => {
            let rows = as_count(obj.get("rows")?)?;
            let cols = as_count(obj.get("cols")?)?;
            if u64::from(rows).saturating_mul(u64::from(cols)) > MAX_CELLS as u64 {
                return None;
            }
            Some(EditAction::Each(EachAction::Array {
                rows,
                cols,
                spacing: as_vec2(obj.get("spacing")?)?,
            }))
        }
        "polar" => Some(EditAction::Each(EachAction::Polar {
            center: as_vec2(obj.get("center")?)?,
            items: as_count(obj.get("items")?)?,
            step_deg: as_finite_f64(obj.get("step_deg")?)?,
        })),
        "cuts" => {
            let arr = obj.get("cuts")?.as_array()?;
            if arr.is_empty() {
                return None;
            }
            let cuts: Option<Vec<CutOp>> = arr.iter().map(parse_cut).collect();
            Some(EditAction::Each(EachAction::Cuts { cuts: cuts? }))
        }
        "draw_order" => {
            let below_val = obj.get("below");
            let to_val = obj.get("to");
            match (below_val, to_val) {
                (None, Some(v)) => {
                    let to = as_one_of(v, &["front", "back"])?.to_string();
                    Some(EditAction::Curve(CurveAction::DrawOrder {
                        to: Some(to),
                        below: None,
                    }))
                }
                (Some(v), None) => {
                    let arr = v.as_array()?;
                    if arr.is_empty() {
                        return None;
                    }
                    let below: Option<Vec<String>> = arr
                        .iter()
                        .map(|item| item.as_str().filter(|s| is_handle(s)).map(ToString::to_string))
                        .collect();
                    Some(EditAction::Curve(CurveAction::DrawOrder {
                        to: None,
                        below: Some(below?),
                    }))
                }
                _ => None,
            }
        }
        "offset" => Some(EditAction::Curve(CurveAction::Offset {
            distance: as_positive_f64(obj.get("distance")?)?,
            side: as_one_of(obj.get("side")?, &["left", "right", "inside", "outside"])?.to_string(),
        })),
        "extend" => {
            let ext = parse_extend(obj)?;
            Some(EditAction::Curve(CurveAction::Extend { to: ext.to, end: ext.end }))
        }
        "break" => Some(EditAction::Curve(CurveAction::Break {
            at: as_vec2(obj.get("at")?)?,
            to: obj.get("to").and_then(as_vec2),
        })),
        "join" => Some(EditAction::Curve(CurveAction::Join {
            tolerance: as_finite_f64(obj.get("tolerance")?)?,
        })),
        "fillet" => {
            let radius = as_finite_f64(obj.get("radius")?).filter(|&r| r >= 0.0)?;
            Some(EditAction::Curve(CurveAction::Fillet {
                radius,
                picks: as_pair(obj.get("picks")?)?,
            }))
        }
        "chamfer" => Some(EditAction::Curve(CurveAction::Chamfer {
            distance: as_positive_f64(obj.get("distance")?)?,
            distance2: as_positive_f64(obj.get("distance2")?)?,
            picks: as_pair(obj.get("picks")?)?,
        })),
        _ => None,
    }
}

fn parse_targets(raw: Option<&Value>) -> Option<Vec<EditTarget>> {
    let arr = raw?.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let obj = item.as_object()?;
        let handle_hex = obj.get("handle_hex")?.as_str().filter(|s| is_handle(s))?.to_string();
        let etype = obj.get("etype")?.as_str().filter(|s| is_name(s))?.to_string();
        let block = match obj.get("block") {
            None => None,
            Some(v) => Some(v.as_str().filter(|s| is_name(s))?.to_string()),
        };
        out.push(EditTarget {
            handle_hex,
            etype,
            block,
        });
    }
    Some(out)
}

fn count_of(action: &EditAction, targets: &[EditTarget]) -> usize {
    match action {
        EditAction::Add(add) => add.shapes.len(),
        EditAction::Curve(CurveAction::DrawOrder {
            below: Some(refs), ..
        }) => refs.len().max(targets.len()),
        EditAction::Each(EachAction::Cuts { cuts }) => cuts.len().max(targets.len()),
        _ => targets.len(),
    }
}

fn is_about_targets(action: &EditAction, targets: &[EditTarget]) -> bool {
    match action {
        EditAction::Curve(CurveAction::DrawOrder { below, .. }) => {
            let extra = below.as_deref().unwrap_or(&[]);
            let total = targets.len() + extra.len();
            let mut seen = HashSet::with_capacity(total);
            for raw in targets.iter().map(|t| t.handle_hex.as_str()).chain(extra.iter().map(String::as_str)) {
                let upper = raw.to_ascii_uppercase();
                let normalized = upper.trim_start_matches('0').to_string();
                if !seen.insert(normalized) {
                    return false;
                }
            }
            true
        }
        EditAction::Each(EachAction::Cuts { cuts }) => {
            let chosen: HashSet<&str> = targets.iter().map(|t| t.handle_hex.as_str()).collect();
            cuts.iter().all(|c| chosen.contains(c.handle_hex()))
        }
        _ => true,
    }
}
