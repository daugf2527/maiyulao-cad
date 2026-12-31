//! `set` on an existing polyline or spline (AutoCAD PEDIT and SPLINEDIT): close, open, widths,
//! bulges, vertices, fit and control points, direction. Everything not named stays, and vertex
//! numbers count from 0 in the order the object has before the request.
mod polyline;
mod spline;

use super::{replace, Appearance, Applied};
use crate::drawing::{
    batch::{handle, hex, Batch},
    properties::{self, Weight},
    schema::Point,
    transforms::{unlocked_on_layout, validate_owner},
};
use crate::CadError;
use acadrust::{CadDocument, EntityType, Vector3};
use cad_kernel::ScaleContext;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

const FIELDS: [&str; 8] = [
    "closed",
    "reverse",
    "constant_width",
    "plinegen",
    "vertex_edits",
    "fit_point_edits",
    "control_point_edits",
    "fit_tolerance",
];

/// PEDIT and SPLINEDIT options that are not built.
const UNSUPPORTED: [&str; 5] = [
    "smooth",
    "curve_fit",
    "spline_fit",
    "to_polyline",
    "precision",
];

/// Arrays longer than this are cut short in the before and after facts of the impact report.
const FACT_LIMIT: usize = 32;

/// The share of the extent of a curve within which two places of it count as one.
///
/// This is not the read-back bound of `writeback::conservation`. `close` there asks whether one
/// stored number came back (64 ULP of the value, at least of 1), and `SPLINE_SOLVE_REL` (the same
/// 1e-9, but of the absolute coordinate) whether two solves of one fit gave one curve. This asks
/// whether two places of one drawing are meant as one, so it follows the size of the object:
/// 1e-9 of the coordinate would be 0.1 unit at 1e8, more than a small curve there.
const SAME: f64 = 1e-9;
/// The floor for that, the round-off `writeback::close` allows a value of its magnitude: far from
/// the origin it is 1.4e-6 at 1e8, below which two places cannot be told apart. A solve can be
/// off by more, see `spline::solved_by_writer`.
const ROUND_OFF: f64 = 64.0 * f64::EPSILON;

/// Sameness of the coordinates of one curve or polyline, or of the values of one knot vector.
/// The tolerance follows the extent of what is compared rather than its distance from 0, so a
/// curve far from the origin keeps its fine detail and a tiny curve is not judged at the size of
/// one unit.
#[derive(Clone, Copy)]
struct Coincide(f64);

impl Coincide {
    /// For values that run over `span`.
    fn over(span: f64) -> Self {
        Self(ScaleContext::relative_span_eps(span, SAME))
    }

    /// For points given by their coordinates: the longest side of their bounding box.
    fn spanning<const N: usize>(points: impl IntoIterator<Item = [f64; N]>) -> Self {
        let mut low = [f64::INFINITY; N];
        let mut high = [f64::NEG_INFINITY; N];
        for p in points {
            for (axis, v) in p.into_iter().enumerate() {
                if v.is_finite() {
                    low[axis] = low[axis].min(v);
                    high[axis] = high[axis].max(v);
                }
            }
        }
        let span = (0..N)
            .map(|axis| high[axis] - low[axis])
            .filter(|side| side.is_finite())
            .fold(0.0, f64::max);
        Self::over(span)
    }

    /// For points in space: the longest side of their bounding box.
    fn of<'a>(points: impl IntoIterator<Item = &'a Vector3>) -> Self {
        Self::spanning(points.into_iter().map(|p| [p.x, p.y, p.z]))
    }

    /// The stricter of two judgements, for an edit judged before and after it changes the
    /// extent. A point moved far away widens the extent, and the other points, which the edit
    /// never touched, keep the detail they had: judged at the new extent alone they would become
    /// one place. Before and after are judged alike, so a count or a match between them holds.
    fn finer(self, other: Self) -> Self {
        Self(self.0.min(other.0))
    }

    fn value(self, a: f64, b: f64) -> bool {
        a.is_finite()
            && b.is_finite()
            && (a - b).abs() <= self.0.max(ROUND_OFF * a.abs().max(b.abs()))
    }

    fn point(self, a: &Vector3, b: &Vector3) -> bool {
        self.value(a.x, b.x) && self.value(a.y, b.y) && self.value(a.z, b.z)
    }

    /// Whether two points in the plane of a polyline are at the same place.
    fn at(self, a: [f64; 2], b: [f64; 2]) -> bool {
        self.value(a[0], b[0]) && self.value(a[1], b[1])
    }
}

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
struct FitEdit {
    index: usize,
    #[serde(rename = "move")]
    moved: Option<Point>,
    insert: Option<Point>,
    #[serde(default)]
    remove: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ControlEdit {
    index: usize,
    #[serde(rename = "move")]
    moved: Option<Point>,
    weight: Option<f64>,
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
    #[serde(default)]
    fit_point_edits: Vec<FitEdit>,
    #[serde(default)]
    control_point_edits: Vec<ControlEdit>,
    fit_tolerance: Option<f64>,
}

/// What an edit did besides the values it was given.
#[derive(Default)]
struct Outcome {
    /// The curve or the order of its points changed, so linked objects have to follow.
    reshaped: bool,
    removed_closing_vertex: bool,
    fit_data_dropped: bool,
    /// A new curve from the fit points took the place of a stored curve that differed.
    replaced_stored_curve: bool,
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

/// Whether this `set` names a field that only a polyline or a spline has.
pub(super) fn requested(raw: &Value) -> bool {
    raw["op"] == "set"
        && FIELDS
            .iter()
            .chain(&UNSUPPORTED)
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
            "{field} is not supported: PEDIT fit and spline smoothing and SPLINEDIT convert to polyline are not available"
        )));
    }
    // JSON.stringify writes NaN and Infinity as null, which would read as "not given".
    if let Some(field) = FIELDS.iter().find(|f| raw.get(**f).is_some_and(has_null)) {
        return Err(invalid(format!(
            "{field} must not contain null (NaN and Infinity become null in JSON)"
        )));
    }
    if raw.get("expected_old").is_some() {
        return Err(invalid("a polyline or spline geometry set takes no expected_old (it guards value, text_override and attributes); snapshot_version guards the drawing"));
    }
    serde_json::from_value(raw).map_err(|e| invalid(e.to_string()))
}

/// The points to take out and to put in, checked against the `count` points before the request.
struct Splice<T> {
    removed: BTreeSet<usize>,
    /// New points before the point with this number; `count` appends.
    inserts: BTreeMap<usize, Vec<T>>,
}

/// One entry of `vertex_edits` or `fit_point_edits`.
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
    fn for_polyline(&self) -> bool {
        self.constant_width.is_some() || self.plinegen.is_some() || !self.vertex_edits.is_empty()
    }

    fn for_spline(&self) -> bool {
        self.fit_tolerance.is_some()
            || !self.fit_point_edits.is_empty()
            || !self.control_point_edits.is_empty()
    }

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
        let kind = e.as_entity().entity_type();
        match e {
            EntityType::LwPolyline(_) | EntityType::Polyline2D(_) if !self.for_spline() => {
                polyline::apply(doc, e, self)
            }
            EntityType::Spline(sp) if !self.for_polyline() => spline::apply(sp, self),
            EntityType::LwPolyline(_) | EntityType::Polyline2D(_) | EntityType::Spline(_) => Err(
                invalid(format!("some of these fields do not apply to {kind}")),
            ),
            _ => Err(invalid(format!(
                "these fields require an LWPOLYLINE, a 2D POLYLINE or a SPLINE, not {kind}"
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
    if outcome.replaced_stored_curve {
        batch
            .losses
            .push(format!("spline_refit_replaced_stored_curve({})", hex(id)));
    }
    let mut receipt = json!({"op":"set","handle_hex":hex(id)});
    if outcome.removed_closing_vertex {
        receipt["removed_closing_vertex"] = json!(true);
    }
    if outcome.fit_data_dropped {
        receipt["fit_data_dropped"] = json!(true);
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

/// The before and after values of a polyline or a spline in the impact report.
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
        EntityType::Spline(s) => {
            v["closed"] = json!(s.flags.closed || s.flags.periodic);
            v["control_point_count"] = json!(s.control_points.len());
            v["fit_point_count"] = json!(s.fit_points.len());
            v["control_points"] = listed(&s.control_points, |p| json!([p.x, p.y, p.z]));
            v["fit_points"] = listed(&s.fit_points, |p| json!([p.x, p.y, p.z]));
            v["weights"] = listed(&s.weights, |w| json!(w));
            v["fit_tolerance"] = json!(s.fit_tolerance);
        }
        _ => {}
    }
}
