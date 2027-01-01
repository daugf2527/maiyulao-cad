//! `set` on an existing polyline (AutoCAD PEDIT): close, open, widths, bulges, vertices and
//! direction. Everything not named stays, and vertex numbers count from 0 in the order the
//! object has before the request.
mod polyline;

use super::{replace, Appearance, Applied};
use crate::drawing::{
    batch::{handle, hex, Batch},
    properties::{self, Weight},
    schema::Point,
    transforms::{unlocked_on_layout, validate_owner},
};
use crate::CadError;
use acadrust::{CadDocument, EntityType};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

const FIELDS: [&str; 5] = [
    "closed",
    "reverse",
    "constant_width",
    "plinegen",
    "vertex_edits",
];

/// PEDIT options that are not built.
const UNSUPPORTED: [&str; 3] = ["smooth", "curve_fit", "spline_fit"];

/// SPLINEDIT is not built.
const SPLINE_FIELDS: [&str; 5] = [
    "fit_point_edits",
    "control_point_edits",
    "fit_tolerance",
    "to_polyline",
    "precision",
];

/// Arrays longer than this are cut short in the before and after facts of the impact report.
const FACT_LIMIT: usize = 32;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VertexEdit {
    index: usize,
    #[serde(rename = "move")]
    moved: Option<Point>,
    insert: Option<Point>,
    #[serde(default)]
    remove: bool,
    bulge: Option<f64>,
    width: Option<[f64; 2]>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    #[serde(rename = "op")]
    _op: String,
    handle_hex: String,
    layer: Option<String>,
    lineweight: Option<Weight>,
    color: Option<properties::EntityColor>,
    linetype: Option<String>,
    transparency: Option<properties::EntityTransparency>,
    linetype_scale: Option<f64>,
    closed: Option<bool>,
    #[serde(default)]
    reverse: bool,
    constant_width: Option<f64>,
    plinegen: Option<bool>,
    #[serde(default)]
    vertex_edits: Vec<VertexEdit>,
}

/// What an edit did besides the values it was given.
#[derive(Default)]
struct Outcome {
    /// The curve or the order of its points changed, so linked objects have to follow.
    reshaped: bool,
    removed_closing_vertex: bool,
}

fn invalid(why: impl Into<String>) -> CadError {
    CadError::invalid_args(why.into())
}

fn finite(values: &[f64]) -> Result<(), CadError> {
    if values.iter().all(|v| v.is_finite()) {
        Ok(())
    } else {
        Err(invalid("coordinates, bulges and widths must be finite"))
    }
}

/// Whether these `vertex_edits` change widths alone, so every point and bulge stays.
pub(in crate::drawing) fn only_widths(edits: &Value) -> bool {
    edits.as_array().is_some_and(|edits| {
        edits.iter().all(|edit| {
            edit.as_object()
                .is_some_and(|e| e.keys().all(|k| k == "index" || k == "width"))
        })
    })
}

/// Whether this `set` names a field of a polyline shape, or of a spline shape to refuse it.
pub(super) fn requested(raw: &Value) -> bool {
    raw["op"] == "set"
        && FIELDS
            .iter()
            .chain(&UNSUPPORTED)
            .chain(&SPLINE_FIELDS)
            .any(|field| raw.get(field).is_some())
}

fn has_null(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Array(items) => items.iter().any(has_null),
        Value::Object(map) => map.values().any(has_null),
        _ => false,
    }
}

fn request(raw: Value) -> Result<Request, CadError> {
    if let Some(field) = UNSUPPORTED.iter().find(|f| raw.get(**f).is_some()) {
        return Err(invalid(format!(
            "{field} is not supported: PEDIT fit and spline smoothing are not available"
        )));
    }
    if let Some(field) = SPLINE_FIELDS.iter().find(|f| raw.get(**f).is_some()) {
        return Err(invalid(format!(
            "{field} is not supported: editing a SPLINE (SPLINEDIT) is not available"
        )));
    }
    // JSON.stringify writes NaN and Infinity as null, which would read as "not given".
    if let Some(field) = FIELDS.iter().find(|f| raw.get(**f).is_some_and(has_null)) {
        return Err(invalid(format!(
            "{field} must not contain null (NaN and Infinity become null in JSON)"
        )));
    }
    if raw.get("expected_old").is_some() {
        return Err(invalid("a polyline geometry set takes no expected_old (it guards value, text_override and attributes); snapshot_version guards the drawing"));
    }
    serde_json::from_value(raw).map_err(|e| invalid(e.to_string()))
}

/// The points to take out and to put in, checked against the `count` points before the request.
struct Splice<T> {
    removed: BTreeSet<usize>,
    /// New points before the point with this number; `count` appends.
    inserts: BTreeMap<usize, Vec<T>>,
}

/// One entry of `vertex_edits`.
struct Action {
    index: usize,
    moved: bool,
    insert: bool,
    remove: bool,
    /// A bulge or a width.
    other: bool,
}

/// Each entry either inserts, removes, or changes one point, and a point changes once.
fn check_actions(actions: &[Action], count: usize) -> Result<(), CadError> {
    let mut changed = BTreeSet::new();
    for a in actions {
        let at = a.index;
        if a.insert && (a.remove || a.moved) {
            return Err(invalid("an insert entry cannot also move or remove"));
        }
        if a.remove && (a.moved || a.other) {
            return Err(invalid("a remove entry takes no other change"));
        }
        if !a.insert && !a.remove && !a.moved && !a.other {
            return Err(invalid(format!(
                "the entry for number {at} changes nothing"
            )));
        }
        if at >= count + usize::from(a.insert) {
            return Err(invalid(format!(
                "no point number {at}: numbers run from 0 to {}",
                count.saturating_sub(1)
            )));
        }
        if !a.insert && !changed.insert(at) {
            return Err(invalid(format!("point number {at} is changed twice")));
        }
    }
    Ok(())
}

fn editable(doc: &CadDocument, e: &EntityType, reshaped: bool) -> Result<(), CadError> {
    if reshaped {
        validate_owner(doc, e, true).map_err(invalid)
    } else {
        unlocked_on_layout(doc, e).map_err(invalid)
    }
}

impl Request {
    fn appearance(&mut self) -> Appearance {
        Appearance {
            layer: self.layer.take(),
            lineweight: self.lineweight.take(),
            color: self.color.take(),
            linetype: self.linetype.take(),
            transparency: self.transparency.take(),
            linetype_scale: self.linetype_scale.take(),
        }
    }

    fn edit(&self, doc: &mut CadDocument, e: &mut EntityType) -> Result<Outcome, CadError> {
        match e {
            EntityType::LwPolyline(_) | EntityType::Polyline2D(_) => polyline::apply(doc, e, self),
            _ => Err(invalid(format!(
                "these fields require an LWPOLYLINE or a 2D POLYLINE, not {}",
                e.as_entity().entity_type()
            ))),
        }
    }
}

pub(super) fn apply(
    doc: &mut CadDocument,
    batch: &mut Batch,
    raw: Value,
) -> Result<Applied, CadError> {
    let mut req = request(raw)?;
    let id = handle(&req.handle_hex).map_err(invalid)?;
    let before = doc
        .get_entity_arc(id)
        .ok_or_else(|| invalid("unknown edit target"))?;
    unlocked_on_layout(doc, &before).map_err(invalid)?;
    let mut next = (*before).clone();
    let outcome = req.edit(doc, &mut next)?;
    editable(doc, &before, outcome.reshaped)?;
    req.appearance().apply(doc, &mut next).map_err(invalid)?;
    if *before != next {
        replace(doc, id, next).map_err(invalid)?;
        if outcome.reshaped {
            batch.modified.insert(id);
        } else {
            // Like a restyle: the curve and its links stay, so nothing has to follow.
            batch.geometry_kept.insert(id);
        }
    }
    let mut receipt = json!({"op":"set","handle_hex":hex(id)});
    if outcome.removed_closing_vertex {
        receipt["removed_closing_vertex"] = json!(true);
    }
    Ok(Applied {
        receipt,
        handles: vec![id],
        existing: 1,
        appearance_only: !outcome.reshaped,
    })
}

fn listed<T>(items: &[T], row: impl Fn(&T) -> Value) -> Value {
    items.iter().take(FACT_LIMIT).map(row).collect()
}

/// The before and after values of a polyline in the impact report.
pub(in crate::drawing) fn facts(e: &EntityType, v: &mut Value) {
    match e {
        EntityType::LwPolyline(p) => {
            v["closed"] = json!(p.is_closed);
            v["plinegen"] = json!(p.plinegen);
            v["constant_width"] = json!(p.constant_width);
            v["vertex_count"] = json!(p.vertices.len());
            v["vertices"] = listed(&p.vertices, |u| {
                json!([
                    u.location.x,
                    u.location.y,
                    u.bulge,
                    u.start_width,
                    u.end_width
                ])
            });
        }
        EntityType::Polyline2D(p) => {
            v["closed"] = json!(p.is_closed());
            v["vertex_count"] = json!(p.vertices.len());
            v["vertices"] = listed(&p.vertices, |u| {
                json!([
                    u.location.x,
                    u.location.y,
                    u.bulge,
                    u.start_width,
                    u.end_width
                ])
            });
        }
        _ => {}
    }
}
