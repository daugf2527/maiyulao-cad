//! Operation lowering from validated [`EditRequest`] actions into CLI `--edit` JSON
//! operations (`web/server/editing/operations.ts`).

use super::checks::{Shape, Vec2};
use super::request::{AddAction, CurveAction, CutOp, EachAction, EditTarget};
use serde_json::{json, Map, Value};

/// Single CLI operation paired with the user target handle that owns it.
#[derive(Debug, Clone, PartialEq)]
pub struct OperationStep {
    pub owner: String,
    pub operation: Value,
}

#[derive(Debug, Clone, Copy)]
struct Matrix2d {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
}

impl Matrix2d {
    fn about(center: Vec2, a: f64, b: f64, c: f64, d: f64) -> Self {
        let [x, y] = center;
        Self {
            a,
            b,
            c,
            d,
            e: x - a * x - c * y,
            f: y - b * x - d * y,
        }
    }

    fn turn(center: Vec2, degrees: f64) -> Self {
        let rad = degrees.to_radians();
        let (sin, cos) = rad.sin_cos();
        Self::about(center, cos, sin, -sin, cos)
    }

    fn grow(center: Vec2, factor: f64) -> Self {
        Self::about(center, factor, 0.0, 0.0, factor)
    }

    fn apply(&self, [x, y]: Vec2) -> Vec2 {
        [self.a * x + self.c * y + self.e, self.b * x + self.d * y + self.f]
    }
}

fn supports_native_array(etype: &str) -> bool {
    matches!(etype, "LINE" | "ARC" | "CIRCLE" | "LWPOLYLINE" | "INSERT")
}

fn insert_target_kind(map: &mut Map<String, Value>, target: &EditTarget) {
    map.insert("etype".to_string(), Value::String(target.etype.clone()));
    if let Some(block) = &target.block {
        map.insert("block".to_string(), Value::String(block.clone()));
    }
}

fn placed(
    target: &EditTarget,
    id: &str,
    at: Vec2,
    place: Matrix2d,
    change: Map<String, Value>,
) -> Vec<Value> {
    let to = place.apply(at);
    let mut copy = Map::new();
    copy.insert("op".to_string(), Value::String("copy".to_string()));
    copy.insert("handle_hex".to_string(), Value::String(target.handle_hex.clone()));
    insert_target_kind(&mut copy, target);
    copy.insert("id".to_string(), Value::String(id.to_string()));
    copy.insert("delta".to_string(), json!([to[0] - at[0], to[1] - at[1]]));

    let mut second = Map::new();
    second.insert("ref".to_string(), Value::String(id.to_string()));
    insert_target_kind(&mut second, target);
    second.insert("center".to_string(), json!(to));
    for (k, v) in change {
        second.insert(k, v);
    }
    vec![Value::Object(copy), Value::Object(second)]
}

fn cut_up(cut: &CutOp, target: &EditTarget, id: &str) -> Vec<Value> {
    match cut {
        CutOp::Delete { .. } => {
            let mut map = Map::new();
            map.insert("op".to_string(), Value::String("delete".to_string()));
            map.insert("handle_hex".to_string(), Value::String(target.handle_hex.clone()));
            insert_target_kind(&mut map, target);
            vec![Value::Object(map)]
        }
        CutOp::Trim { handle_hex, across, pick } => {
            let [from, to] = *across;
            vec![
                json!({ "op": "add", "type": "line", "id": id, "from": from, "to": to }),
                json!({ "op": "trim", "handle_hex": handle_hex, "against": [id], "pick": pick }),
                json!({ "op": "delete", "ref": id, "etype": "LINE" }),
            ]
        }
        CutOp::Break { .. } | CutOp::Extend { .. } => {
            serde_json::to_value(cut).map_or_else(|_| Vec::new(), |v| vec![v])
        }
    }
}

fn for_one(action: &EachAction, target: &EditTarget, id: &str) -> Vec<Value> {
    match action {
        EachAction::Copy { delta } => {
            let mut map = Map::new();
            map.insert("op".to_string(), Value::String("copy".to_string()));
            map.insert("delta".to_string(), json!(delta));
            map.insert("handle_hex".to_string(), Value::String(target.handle_hex.clone()));
            insert_target_kind(&mut map, target);
            map.insert("id".to_string(), Value::String(id.to_string()));
            vec![Value::Object(map)]
        }
        EachAction::Rotate { center, angle_deg, copy_at } => match copy_at {
            Some(at) => {
                let mut change = Map::new();
                change.insert("op".to_string(), Value::String("rotate".to_string()));
                change.insert("angle_deg".to_string(), json!(angle_deg));
                placed(target, id, *at, Matrix2d::turn(*center, *angle_deg), change)
            }
            None => {
                let mut map = Map::new();
                map.insert("op".to_string(), Value::String("rotate".to_string()));
                map.insert("center".to_string(), json!(center));
                map.insert("angle_deg".to_string(), json!(angle_deg));
                map.insert("handle_hex".to_string(), Value::String(target.handle_hex.clone()));
                insert_target_kind(&mut map, target);
                vec![Value::Object(map)]
            }
        },
        EachAction::Scale { center, factor, copy_at } => match copy_at {
            Some(at) => {
                let mut change = Map::new();
                change.insert("op".to_string(), Value::String("scale".to_string()));
                change.insert("factor".to_string(), json!(factor));
                placed(target, id, *at, Matrix2d::grow(*center, *factor), change)
            }
            None => {
                let mut map = Map::new();
                map.insert("op".to_string(), Value::String("scale".to_string()));
                map.insert("center".to_string(), json!(center));
                map.insert("factor".to_string(), json!(factor));
                map.insert("handle_hex".to_string(), Value::String(target.handle_hex.clone()));
                insert_target_kind(&mut map, target);
                vec![Value::Object(map)]
            }
        },
        EachAction::Set(settings) => {
            let mut map = match serde_json::to_value(settings) {
                Ok(Value::Object(m)) => m,
                _ => Map::new(),
            };
            map.insert("op".to_string(), Value::String("set".to_string()));
            map.insert("handle_hex".to_string(), Value::String(target.handle_hex.clone()));
            vec![Value::Object(map)]
        }
        EachAction::Cuts { cuts } => cuts
            .iter()
            .filter(|cut| cut.handle_hex() == target.handle_hex)
            .enumerate()
            .flat_map(|(i, cut)| cut_up(cut, target, &format!("{id}.{i}")))
            .collect(),
        EachAction::Mirror { axis, keep_source } => {
            vec![json!({
                "op": "mirror",
                "axis": axis,
                "keep_source": keep_source,
                "handles": [target.handle_hex],
            })]
        }
        EachAction::Array { rows, cols, spacing: [dx, dy] } => {
            if supports_native_array(&target.etype) {
                return vec![json!({
                    "op": "array",
                    "rows": rows,
                    "cols": cols,
                    "spacing": [dx, dy],
                    "handle_hex": target.handle_hex,
                })];
            }
            let total = usize::try_from(*rows).unwrap_or(0).saturating_mul(usize::try_from(*cols).unwrap_or(0));
            let cols_usize = usize::try_from(*cols).unwrap_or(1).max(1);
            let cols_f = f64::from(*cols);
            (0..total.saturating_sub(1))
                .map(|i| {
                    let mut map = Map::new();
                    map.insert("op".to_string(), Value::String("copy".to_string()));
                    if i == 0 {
                        map.insert("handle_hex".to_string(), Value::String(target.handle_hex.clone()));
                    } else {
                        map.insert("ref".to_string(), Value::String(format!("{id}.{}", i - 1)));
                    }
                    insert_target_kind(&mut map, target);
                    map.insert("id".to_string(), Value::String(format!("{id}.{i}")));
                    let delta = if (i + 1) % cols_usize == 0 {
                        [(1.0 - cols_f) * dx, *dy]
                    } else {
                        [*dx, 0.0]
                    };
                    map.insert("delta".to_string(), json!(delta));
                    Value::Object(map)
                })
                .collect()
        }
        EachAction::Polar { center, items, step_deg } => {
            let axis_at = |degrees: f64| -> [Vec2; 2] {
                let pt = Matrix2d::turn(*center, degrees).apply([center[0] + 1.0, center[1]]);
                [*center, pt]
            };
            let count = usize::try_from(*items).unwrap_or(0);
            (0..count.saturating_sub(1))
                .flat_map(|i| {
                    let copy_id = format!("{id}.{i}");
                    let half_step = ((i + 1) as f64 * step_deg) * 0.5;
                    [
                        json!({
                            "op": "mirror",
                            "handles": [target.handle_hex],
                            "axis": axis_at(0.0),
                            "keep_source": true,
                            "id": copy_id,
                        }),
                        json!({
                            "op": "mirror",
                            "handles": [copy_id],
                            "axis": axis_at(half_step),
                            "keep_source": false,
                        }),
                    ]
                })
                .collect()
        }
        EachAction::Move { delta } => {
            let mut map = Map::new();
            map.insert("op".to_string(), Value::String("move".to_string()));
            map.insert("delta".to_string(), json!(delta));
            map.insert("handle_hex".to_string(), Value::String(target.handle_hex.clone()));
            insert_target_kind(&mut map, target);
            vec![Value::Object(map)]
        }
        EachAction::Delete => {
            let mut map = Map::new();
            map.insert("op".to_string(), Value::String("delete".to_string()));
            map.insert("handle_hex".to_string(), Value::String(target.handle_hex.clone()));
            insert_target_kind(&mut map, target);
            vec![Value::Object(map)]
        }
    }
}

/// Lower one target after the other, so a caller can stop before all of them exist.
fn operation_steps<'a>(
    action: &'a EachAction,
    targets: &'a [EditTarget],
) -> impl Iterator<Item = OperationStep> + 'a {
    targets.iter().enumerate().flat_map(move |(i, target)| {
        let id = format!("copy{i}");
        for_one(action, target, &id)
            .into_iter()
            .map(move |operation| OperationStep {
                owner: target.handle_hex.clone(),
                operation,
            })
    })
}

/// Expand an [`EachAction`] across `targets` into ordered [`OperationStep`] entries.
pub fn each_operation(action: &EachAction, targets: &[EditTarget]) -> Vec<OperationStep> {
    operation_steps(action, targets).collect()
}

/// Whether `action` needs more than `limit` operations, without lowering the targets
/// after the one that passes it: 1,024 texts in a 10,000-cell array are ten million
/// operations (`web/server/editing/operations.ts::needsMoreThan`).
pub fn needs_more_than(limit: usize, action: &EachAction, targets: &[EditTarget]) -> bool {
    operation_steps(action, targets).nth(limit).is_some()
}

/// Lower a [`CurveAction`] into a single CLI operation JSON object.
pub fn curve_operation(action: &CurveAction, targets: &[EditTarget]) -> Value {
    let mut map = match serde_json::to_value(action) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    };
    let handles: Vec<String> = targets.iter().map(|t| t.handle_hex.clone()).collect();
    if matches!(
        action,
        CurveAction::Join { .. }
            | CurveAction::Fillet { .. }
            | CurveAction::Chamfer { .. }
            | CurveAction::DrawOrder { .. }
    ) {
        map.insert("handles".to_string(), json!(handles));
    } else if let Some(first) = handles.first() {
        map.insert("handle_hex".to_string(), Value::String(first.clone()));
    }
    Value::Object(map)
}

/// Lower an [`AddAction`] into per-shape CLI `add` JSON operations, placing all
/// new hatches behind existing entities in one trailing `draw_order` step.
pub fn additions(action: &AddAction) -> Vec<Value> {
    additions_with_order(action, true)
}

/// Lower an [`AddAction`] into per-shape CLI `add` JSON operations, optionally
/// ordering new hatches behind existing entities when `can_order` is true.
pub fn additions_with_order(action: &AddAction, can_order: bool) -> Vec<Value> {
    let mut refs = Vec::new();
    let mut ops: Vec<Value> = action
        .shapes
        .iter()
        .enumerate()
        .map(|(i, shape)| {
            let mut map = Map::new();
            map.insert("op".to_string(), Value::String("add".to_string()));
            map.insert("layer".to_string(), Value::String(action.layer.clone()));
            if let Some(color) = action.look.color {
                map.insert("color".to_string(), json!(color));
            }
            if let Some(linetype) = &action.look.linetype {
                map.insert("linetype".to_string(), Value::String(linetype.clone()));
            }
            if let Some(lineweight) = action.look.lineweight {
                map.insert("lineweight".to_string(), json!(lineweight));
            }
            if can_order && matches!(shape, Shape::Hatch { .. }) {
                let id = format!("fill{i}");
                refs.push(id.clone());
                map.insert("id".to_string(), Value::String(id));
            }
            if let Ok(Value::Object(shape_map)) = serde_json::to_value(shape) {
                for (k, v) in shape_map {
                    map.insert(k, v);
                }
            }
            Value::Object(map)
        })
        .collect();
    if !refs.is_empty() {
        ops.push(json!({ "op": "draw_order", "refs": refs, "to": "back" }));
    }
    ops
}
