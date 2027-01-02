//! Native XY edits. Curves unsupported by an operation are never tessellated.
use super::{
    batch::{handle, hex, Batch},
    entities::{point, positive},
    lineage::Op,
    path::{Path, EPS},
    properties::{self, Weight},
    schema::Point,
    geometry::{coords, line},
    transforms::validate,
};
use acadrust::{xdata::XDataValue, CadDocument, EntityType, Handle, LwPolyline, Vector2};
use kurbo::{Line, Point as P};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;

mod arc_corner;
mod below;
mod construction;
pub(super) mod cut;
mod endpoint;
mod hatch_edit;
pub(in crate::drawing) use hatch_edit::FILL_FIELDS;
mod join;
mod line_poly;
pub(super) mod pedit;
mod poly_corner;
mod rect_edge;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    StretchRectEdge(rect_edge::Request),
    Break {
        handle_hex: String,
        #[serde(alias = "from")]
        at: Point,
        to: Option<Point>,
    },
    Fillet {
        #[serde(alias = "refs")]
        handles: Vec<String>,
        radius: f64,
        picks: Option<[Point; 2]>,
        all: Option<bool>,
        layer: Option<String>,
    },
    Chamfer {
        #[serde(alias = "refs")]
        handles: Vec<String>,
        distance: f64,
        distance2: Option<f64>,
        picks: Option<[Point; 2]>,
        all: Option<bool>,
        layer: Option<String>,
    },
    Mirror {
        #[serde(alias = "refs")]
        handles: Vec<String>,
        axis: [Point; 2],
        keep_source: Option<bool>,
    },
    Array {
        handle_hex: String,
        rows: usize,
        cols: usize,
        spacing: Point,
    },
    Offset {
        handle_hex: String,
        distance: f64,
        side: String,
        #[serde(default)]
        corners: Option<String>,
    },
    Trim {
        handle_hex: String,
        against: Vec<String>,
        pick: Point,
    },
    Extend {
        handle_hex: String,
        to: String,
        end: Option<String>,
    },
    Join {
        #[serde(alias = "refs")]
        handles: Vec<String>,
        #[serde(default)]
        tolerance: f64,
        #[serde(default, deserialize_with = "join::given")]
        result: Option<join::JoinResult>,
    },
    Set {
        handle_hex: String,
        attributes: Option<super::attributes::Values>,
        #[serde(default)]
        dynamic_params: Option<std::collections::BTreeMap<String, Value>>,
        layer: Option<String>,
        lineweight: Option<Weight>,
        color: Option<properties::EntityColor>,
        linetype: Option<String>,
        transparency: Option<properties::EntityTransparency>,
        linetype_scale: Option<f64>,
        value: Option<String>,
        raw_value: Option<String>,
        text_override: Option<String>,
        offset: Option<f64>,
        from: Option<Point>,
        to: Option<Point>,
        expected_old: Option<super::expected::ExpectedOld>,
    },
}

fn apply_text_field(
    entity: &mut EntityType,
    value: Option<String>,
    raw_value: Option<String>,
    result: &mut Value,
) -> Result<(), crate::CadError> {
    match (value, raw_value) {
        (Some(_), Some(_)) => Err(crate::CadError::invalid_args("use value or raw_value, not both")),
        (None, Some(raw)) => {
            let EntityType::MText(m) = entity else {
                return Err(crate::CadError::invalid_args("raw_value requires MTEXT"));
            };
            cad_kernel::mtext::validate_mtext_raw_value(&raw)
                .map_err(crate::CadError::invalid_args)?;
            m.value = raw;
            Ok(())
        }
        (Some(text), None) => {
            let had_formatting = matches!(entity, EntityType::MText(m) if cad_kernel::mtext::has_mtext_formatting(&m.value));
            replace_value(entity, text).map_err(crate::CadError::invalid_args)?;
            if had_formatting {
                result["formatting_removed"] = json!(true);
            }
            Ok(())
        }
        (None, None) => Ok(()),
    }
}

fn replace_value(entity: &mut EntityType, text: String) -> Result<(), String> {
    match entity {
        EntityType::Text(t) => {
            if t.common.xdictionary_handle.is_some() && text.contains("%<") {
                return Err("field expression in annotated text".into());
            }
            properties::check_text(&text)?;
            t.value = text;
        }
        EntityType::MText(m) => m.value = super::entities::encode_mtext_content(&text)?,
        EntityType::MultiLeader(m) => {
            let next = super::entities::encode_mtext_content(&text)?;
            if let Some(reason) = super::leaders::text_blocker(m, &next) {
                return Err(reason);
            }
            m.set_text(&next);
        }
        _ => return Err("value requires TEXT, MTEXT or MULTILEADER".into()),
    }
    Ok(())
}

// A value replacement leaves every coordinate untouched, including elevation.
fn text_target<'a>(
    doc: &'a CadDocument,
    h: Handle,
    batch: &mut super::batch::Batch,
) -> Result<&'a EntityType, String> {
    let e = doc.get_entity(h).ok_or("unknown edit target")?;
    if let Some(reason) = super::leaders::scale_blocker(e) {
        return Err(reason);
    }
    if matches!(e, EntityType::MText(_)) && crate::writeback::single_scale_label(doc, e).is_some() {
        batch.annotation_labels.insert(h);
    } else if !matches!(e, EntityType::Text(_))
        || crate::writeback::context_blocks(doc, e).is_none()
    {
        super::transforms::validate_owner(doc, e, false)?;
    }
    Ok(e)
}

fn target(doc: &CadDocument, h: Handle) -> Result<&EntityType, String> {
    let e = doc.get_entity(h).ok_or("unknown edit target")?;
    validate(
        doc,
        e,
        e.as_entity().entity_type(),
        cad_kernel::as_insert(e).map(|b| b.block_name.as_str()),
    )?;
    Ok(e)
}

/// A source of a corner between two objects. One drawn seen from below (see `below`) passes the
/// same checks as the object seen from above: only its object coordinates differ.
fn corner_target(doc: &CadDocument, h: Handle) -> Result<&EntityType, crate::CadError> {
    use crate::CadError;
    let e = doc.get_entity(h).ok_or_else(|| CadError::invalid_args("unknown edit target"))?;
    let Some(up) = below::from_above(e) else { return target(doc, h).map_err(CadError::invalid_args) };
    validate(doc, &up, up.as_entity().entity_type(), None).map_err(CadError::invalid_args)?;
    Ok(e)
}

pub(super) fn replace(doc: &mut CadDocument, h: Handle, mut e: EntityType) -> Result<(), String> {
    e.common_mut().raw_record = None;
    super::leaders::drop_stored_graphics(&mut e);
    if crate::text_decode::entity_has_invalid_coords(&e) {
        return Err("invalid derived coordinates".into());
    }
    *doc.get_entity_mut(h).ok_or("lost edit target")? = e;
    Ok(())
}

/// The layer named by `layer` for an object a corner adds: it must exist. Returns its name as
/// stored and its handle.
pub(super) fn existing_layer(
    doc: &CadDocument,
    name: &str,
) -> Result<(String, Handle), crate::CadError> {
    let layer = doc
        .layers
        .get(name)
        .ok_or_else(|| crate::CadError::invalid_args(format!("unknown layer {name}")))?;
    Ok((layer.name.clone(), layer.handle))
}

/// As `existing_layer`, and the layer must also be unlocked, as the sources of the corner must be.
pub(super) fn writable_layer(
    doc: &CadDocument,
    name: &str,
) -> Result<(String, Handle), crate::CadError> {
    if doc.layers.get(name).is_some_and(|l| l.is_locked()) {
        return Err(crate::CadError::invalid_args(format!("locked layer {name}")));
    }
    existing_layer(doc, name)
}

/// The part of `set` that changes how an object looks, not where it is or what it says.
struct Appearance {
    layer: Option<String>,
    lineweight: Option<Weight>,
    color: Option<properties::EntityColor>,
    linetype: Option<String>,
    transparency: Option<properties::EntityTransparency>,
    linetype_scale: Option<f64>,
}

impl Appearance {
    fn apply(self, doc: &CadDocument, e: &mut EntityType) -> Result<(), String> {
        if let Some(name) = self.layer {
            let layer = doc
                .layers
                .get(&name)
                .filter(|l| !l.is_locked())
                .ok_or("unknown or locked layer")?;
            e.common_mut().layer = layer.name.clone();
            e.common_mut().layer_handle = Some(layer.handle);
        }
        properties::apply(
            doc,
            e,
            properties::EntityProps {
                lineweight: self.lineweight,
                color: self.color,
                linetype: self.linetype,
                transparency: self.transparency,
                linetype_scale: self.linetype_scale,
            },
        )
    }

    /// Change only the appearance of `h`. Its geometry and links stay as they are, so the edit
    /// is not a touch that a linked hatch has to follow. Returns whether anything changed.
    fn restyle(self, doc: &mut CadDocument, batch: &mut Batch, h: Handle) -> Result<bool, String> {
        let before = doc.get_entity_arc(h).ok_or("unknown edit target")?;
        super::transforms::validate_appearance(doc, &before)?;
        let mut e = (*before).clone();
        self.apply(doc, &mut e)?;
        if *before == e {
            return Ok(false);
        }
        if e.common().layer != before.common().layer {
            super::dimensions::move_graphics_to_layer(doc, batch, &before, e.common())?;
        }
        replace(doc, h, e)?;
        batch.geometry_kept.insert(h);
        Ok(true)
    }
}

pub(super) fn segment(source: &EntityType, l: Line) -> Result<EntityType, String> {
    if !l.is_finite() || !l.length().is_finite() || l.length() == 0. {
        return Err("invalid derived line".into());
    }
    let mut e = source.clone();
    let EntityType::Line(ref mut v) = e else {
        return Err("expected LINE".into());
    };
    v.start = point(coords(l.p0));
    v.end = point(coords(l.p1));
    Ok(e)
}

/// A new object keeps the extended data of its source, as `copy` does. A handle in that data links
/// the source to another object, and only the application knows what a second link would mean.
fn check_xdata(e: &EntityType) -> Result<(), String> {
    let linked = |v: &XDataValue| matches!(v, XDataValue::Handle(h) if !h.is_null());
    let records = e.common().extended_data.records();
    match records.iter().find(|r| r.values.iter().any(linked)) {
        Some(r) => Err(format!(
            "cannot duplicate source XDATA: {} stores a handle (1005)",
            r.application_name
        )),
        None => Ok(()),
    }
}

pub(super) fn insert(doc: &mut CadDocument, mut e: EntityType) -> Result<Handle, String> {
    if crate::text_decode::entity_has_invalid_coords(&e) {
        return Err("invalid generated coordinates".into());
    }
    check_xdata(&e)?;
    if let Some(ins) = crate::expander::as_insert_mut(&mut e) {
        super::attributes::fresh_identity(doc, ins);
    } else {
        e.common_mut().handle = Handle::NULL;
    }
    doc.add_entity(e).map_err(|e| e.to_string())
}

impl Command {
    fn bevel(&self) -> Option<f64> {
        match self {
            Self::Chamfer {
                distance,
                distance2,
                ..
            } => Some(distance2.unwrap_or(*distance)),
            _ => None,
        }
    }
}

struct CornerRequest {
    handles: Vec<String>,
    radius: f64,
    bevel: Option<f64>,
    picks: Option<[Point; 2]>,
    all: bool,
    layer: Option<String>,
}

/// What a corner between two objects does with them.
enum CornerPair {
    /// Two LINEs, or a fillet with an ARC: both stay and a connector is added.
    Lines,
    Arcs,
    /// The polyline at this place in the request takes the LINE in.
    Merge(usize),
}

fn corner_pair(doc: &CadDocument, ids: [Handle; 2], chamfer: bool) -> Result<CornerPair, crate::CadError> {
    use EntityType::{Arc, Line, LwPolyline};
    let refuse = |message: String| Err(crate::CadError::invalid_args(message));
    let a = corner_target(doc, ids[0])?;
    let b = corner_target(doc, ids[1])?;
    if let Some(e) = [a, b].into_iter().find(|e| !matches!(e, Line(_) | Arc(_) | LwPolyline(_))) {
        return refuse(format!(
            "fillet/chamfer works on LINE, ARC and LWPOLYLINE objects, not on {}",
            e.as_entity().entity_type()
        ));
    }
    match (a, b) {
        (Line(_), Line(_)) => Ok(CornerPair::Lines),
        (LwPolyline(_), Line(_)) => Ok(CornerPair::Merge(0)),
        (Line(_), LwPolyline(_)) => Ok(CornerPair::Merge(1)),
        (LwPolyline(_), LwPolyline(_)) if ids[0] == ids[1] => {
            refuse("name one LWPOLYLINE handle for a corner of a single polyline".into())
        }
        (LwPolyline(_), LwPolyline(_)) => {
            refuse("fillet/chamfer cannot join two LWPOLYLINE objects; use join first".into())
        }
        (LwPolyline(_), _) | (_, LwPolyline(_)) => {
            refuse("fillet/chamfer cannot join an ARC with an LWPOLYLINE".into())
        }
        _ if chamfer => refuse("chamfer needs straight objects; an ARC can only be filleted".into()),
        _ => Ok(CornerPair::Arcs),
    }
}

fn dispatch_corner(
    doc: &mut CadDocument,
    batch: &mut Batch,
    req: CornerRequest,
    result: &mut Value,
) -> Result<(usize, Vec<Handle>), crate::CadError> {
    match req.handles.as_slice() {
        [only] => {
            let h = batch.reference(only).map_err(crate::CadError::invalid_args)?;
            result["source_handles"] = json!([hex(h)]);
            poly_corner::apply_polyline_corner(
                doc,
                batch,
                h,
                &poly_corner::PolyCornerOpts {
                    picks: req.picks,
                    radius: req.radius,
                    bevel: req.bevel,
                    all: req.all,
                },
            )?;
            Ok((1, vec![h]))
        }
        [first, second] => {
            if req.all {
                return Err(crate::CadError::invalid_args(
                    "all=true applies only to a single LWPOLYLINE",
                ));
            }
            let ids = [
                batch.reference(first).map_err(crate::CadError::invalid_args)?,
                batch.reference(second).map_err(crate::CadError::invalid_args)?,
            ];
            result["source_handles"] = json!(ids.map(hex));
            let opts = construction::CornerOpts {
                picks: req.picks,
                radius: req.radius,
                bevel: req.bevel,
                layer: req.layer.as_deref(),
            };
            let pair = corner_pair(doc, ids, req.bevel.is_some())?;
            // `layer` names the layer of the new connector, or of the polyline that takes a LINE in.
            // A sharp corner between two objects that stay adds nothing. Two LINEs have always
            // ignored `layer` there (unchecked, even an unknown name), so requests written for
            // them keep working; a corner with an ARC is new and refuses it instead of ignoring it.
            if req.radius == 0. && req.layer.is_some() && matches!(pair, CornerPair::Arcs) {
                return Err(crate::CadError::invalid_args(
                    "layer names the layer of the new ARC; a sharp corner (radius 0) adds none, so leave layer out",
                ));
            }
            let connector = match pair {
                CornerPair::Lines => construction::corner(doc, batch, ids, opts)
                    .map_err(crate::CadError::invalid_args)?,
                CornerPair::Arcs => arc_corner::fillet(doc, batch, ids, &opts)?,
                CornerPair::Merge(poly) => {
                    let h = line_poly::merge(doc, batch, ids, poly, &opts)?;
                    let gone = ids[1 - poly];
                    // Recorded as a join on purpose, not as `Fillet`/`Chamfer`: those events keep both
                    // sources alive and name a new connector as their output (`Event::retires` is
                    // false for them). Here the LINE ends, and the polyline goes on with its own handle,
                    // which is exactly a join whose output is its first input; a `Fillet` event would
                    // leave the removed LINE live in the lineage index.
                    batch.record_lineage(Op::Join, &[h, gone], &[h]);
                    result["handle_hex"] = json!(hex(h));
                    result["removed_handles"] = json!([hex(gone)]);
                    return Ok((1, vec![h]));
                }
            };
            if let Some(h) = connector {
                let op = if req.bevel.is_some() { Op::Chamfer } else { Op::Fillet };
                batch.record_lineage(op, &ids, &[h]);
                result["new_handle_hex"] = json!(hex(h));
                Ok((0, vec![h]))
            } else {
                Ok((2, ids.to_vec()))
            }
        }
        _ => Err(crate::CadError::invalid_args(
            "fillet/chamfer expects 1 LWPOLYLINE handle, or 2 handles: LINE with LINE, ARC or open LWPOLYLINE, or ARC with ARC",
        )),
    }
}

pub(super) struct Applied {
    pub receipt: Value,
    pub handles: Vec<Handle>,
    /// How many of `handles` were in the drawing before the command. They come first.
    pub existing: usize,
    /// `set` changed only the layer, color, linetype or lineweight.
    pub appearance_only: bool,
}

fn apply_break(
    doc: &mut CadDocument,
    batch: &mut Batch,
    handle_hex: &str,
    range: ([f64; 2], Option<[f64; 2]>),
    result: &mut Value,
) -> Result<Vec<Handle>, crate::CadError> {
    let (at, to) = range;
    let h = handle(handle_hex).map_err(crate::CadError::invalid_args)?;
    let path = Path::new(target(doc, h).map_err(crate::CadError::invalid_args)?)
        .map_err(crate::CadError::invalid_args)?;
    let a = path
        .nearest(P::new(at[0], at[1]))
        .map_err(crate::CadError::invalid_args)?
        .0;
    let b = if let Some(q) = to {
        path.nearest(P::new(q[0], q[1]))
            .map_err(crate::CadError::invalid_args)?
            .0
    } else {
        a
    };
    let n = path.spans.len() as f64;
    if (to.is_some() && (a - b).abs() <= EPS)
        || (path.closed && to.is_none())
        || (!path.closed && (a.min(b) <= 0. || a.max(b) >= n))
    {
        return Err(crate::CadError::invalid_args(
            "break requires distinct interior projections; omit to for a single cut",
        ));
    }
    let interval = if path.closed {
        (a, if b < a { b + n } else { b })
    } else {
        (a.min(b), a.max(b))
    };
    let parts = cut::split(doc, batch, h, &path, interval, result)
        .map_err(crate::CadError::invalid_args)?;
    batch.record_split(Op::Break, h, &parts);
    Ok(parts)
}

pub(super) fn apply(
    doc: &mut CadDocument,
    batch: &mut Batch,
    mut raw: Value,
    single_edit: bool,
) -> Result<Applied, String> {
    match (hatch_edit::requested(&raw), pedit::requested(&raw)) {
        (true, true) => {
            return Err(
                "one set takes HATCH fields or polyline and spline fields, not both".to_owned(),
            )
        }
        (true, false) => {
            return hatch_edit::apply(doc, batch, raw).map_err(|e| e.message().to_owned());
        }
        (false, true) => return pedit::apply(doc, batch, raw).map_err(|e| e.message().to_owned()),
        (false, false) => {}
    }
    let preserve = raw["on_association"] == "preserve";
    let mut driver = None;
    if preserve {
        if raw.get("result").is_some() {
            return Err("result cannot be used with on_association preserve, which already keeps the first LINE".into());
        }
        if !single_edit {
            return Err("preserve requires a single edit".into());
        }
        if !matches!(raw["op"].as_str(), Some("trim" | "extend")) {
            let (receipt, handles, existing) = super::relink::apply(doc, batch, raw)?;
            return Ok(Applied { receipt, handles, existing, appearance_only: false });
        }
        let fields = raw.as_object_mut().ok_or("expected operation")?;
        fields.remove("on_association");
        driver = fields.remove("reconnect_handle");
    }
    let mut result = json!({"op":raw["op"]});
    if let Some(v) = raw.get("handle_hex") {
        result["handle_hex"] = v.clone();
    }
    let cmd: Command = serde_json::from_value(raw).map_err(|e| e.to_string())?;
    let support = if preserve {
        result["on_association"] = json!("preserve");
        Some(endpoint::prepare(doc, batch, &cmd, driver)?)
    } else {
        None
    };
    let bevel = cmd.bevel();
    let mut existing = 1;
    let mut appearance_only = false;
    let handles = match cmd {
        Command::StretchRectEdge(request) => rect_edge::apply(doc, batch, request)?,
        Command::Array {
            handle_hex,
            rows,
            cols,
            spacing,
        } => construction::array(doc, batch, handle(&handle_hex)?, rows, cols, spacing)?,
        Command::Mirror {
            handles,
            axis,
            keep_source,
        } => {
            let keep = keep_source.unwrap_or(true);
            existing = if keep { 0 } else { handles.len() };
            let ids = handles
                .iter()
                .map(|s| batch.reference(s))
                .collect::<Result<Vec<_>, _>>()?;
            result["source_handles"] = json!(ids.iter().copied().map(hex).collect::<Vec<_>>());
            construction::mirror(doc, batch, ids, axis, keep)?
        }
        Command::Break { handle_hex, at, to } => {
            apply_break(doc, batch, &handle_hex, (at, to), &mut result)
                .map_err(|e| e.message().to_owned())?
        }
        Command::Fillet {
            handles,
            radius,
            picks,
            all,
            layer,
        }
        | Command::Chamfer {
            handles,
            distance: radius,
            distance2: _,
            picks,
            all,
            layer,
        } => {
            let (count, list) = dispatch_corner(
                doc,
                batch,
                CornerRequest {
                    handles,
                    radius,
                    bevel,
                    picks,
                    all: all.unwrap_or(false),
                    layer,
                },
                &mut result,
            )
            .map_err(|e| e.message().to_owned())?;
            existing = count;
            list
        }
        Command::Offset {
            handle_hex,
            distance,
            side,
            corners,
        } => {
            existing = 0;
            let parent = handle(&handle_hex)?;
            let source = target(doc, parent)?;
            let shifted = cut::offset(source, positive(distance, "distance")?, &side, corners.as_deref())?;
            batch.reserve(1, Path::new(&shifted)?.spans.len())?;
            let h = insert(doc, shifted)?;
            batch.record_lineage(Op::Offset, &[parent], &[h]);
            result["new_handle_hex"] = json!(hex(h));
            vec![h]
        }
        Command::Trim {
            handle_hex,
            against,
            pick,
        } => {
            let h = handle(&handle_hex)?;
            let source = endpoint::target(doc, batch, h)?;
            let path = Path::new(source)?;
            let interval =
                cut::trim_interval(doc, batch, &path, against, P::new(pick[0], pick[1]))?;
            if preserve && interval.0 > 0. && interval.1 < 1. {
                return Err("preserve cannot remove an interior interval".into());
            }
            let parts = cut::split(doc, batch, h, &path, interval, &mut result)?;
            batch.record_split(Op::Trim, h, &parts);
            parts
        }
        Command::Extend {
            handle_hex,
            to,
            end,
        } => {
            let h = handle(&handle_hex)?;
            let source = endpoint::target(doc, batch, h)?;
            let bounds = cut::edge_paths(doc, batch, &to).map_err(|e| e.message().to_owned())?;
            let extended = cut::extend(source, &bounds, end.as_deref())?;
            replace(doc, h, extended)?;
            batch.modified.insert(h);
            vec![h]
        }
        Command::Join { handles, tolerance, result: kind } => {
            existing = 0;
            if !(2..=1024).contains(&handles.len()) || !join::usable(tolerance) {
                return Err("join needs 2..1024 ordered lines and nonnegative tolerance".into());
            }
            let ids = handles
                .iter()
                .map(|k| batch.reference(k))
                .collect::<Result<Vec<_>, _>>()?;
            if ids.iter().collect::<HashSet<_>>().len() != ids.len() {
                return Err("duplicate join target".into());
            }
            if let Some(join::JoinResult::Line) = kind {
                join::into_line(doc, batch, &ids, tolerance).map_err(join::reason)?;
                batch.record_lineage(Op::Join, &ids, &[ids[0]]);
                result["handle_hex"] = json!(hex(ids[0]));
                result["removed_handles"] = json!(ids[1..].iter().copied().map(hex).collect::<Vec<_>>());
                return Ok(Applied { receipt: result, handles: vec![ids[0]], existing: 1, appearance_only });
            }
            let mut common = target(doc, ids[0])?.common().clone();
            let mut points: Vec<P> = Vec::new();
            let mut bulges = Vec::<f64>::new();
            for &id in &ids {
                let e = target(doc, id)?;
                let path = Path::new(e)?;
                if path.closed {
                    return Err("join requires open paths".into());
                }
                if let EntityType::LwPolyline(p) = e {
                    cut::simple(p)?;
                    if p.constant_width != 0. || p.plinegen {
                        return Err("unsupported join width or PLINEGEN".into());
                    }
                }
                let first_pt = path
                    .spans
                    .first()
                    .ok_or("join requires non-empty path")?
                    .chord
                    .p0;
                let mut pts = vec![first_pt];
                let mut bs = vec![];
                let mut last_pt = first_pt;
                for span in path.spans {
                    last_pt = span.chord.p1;
                    pts.push(last_pt);
                    bs.push(span.arc.map_or(0., |a| (a.sweep_angle / 4.).tan()));
                }
                let l = Line::new(first_pt, last_pt);
                if !join::compatible(&common, e) {
                    return Err("join requires compatible independent line properties".into());
                }
                if id == ids[1] {
                    if let (Some(&first_pt), Some(&last_pt)) = (points.first(), points.last()) {
                        if first_pt.distance(l.p0).min(first_pt.distance(l.p1)) <= tolerance
                            && last_pt.distance(l.p0).min(last_pt.distance(l.p1)) > tolerance
                        {
                            points.reverse();
                            bulges.reverse();
                            for b in &mut bulges {
                                *b = -*b;
                            }
                        }
                    }
                }
                if let Some(last) = points.last() {
                    match (
                        last.distance(l.p0) <= tolerance,
                        last.distance(l.p1) <= tolerance,
                    ) {
                        (true, false) => {}
                        (false, true) => {
                            pts.reverse();
                            bs.reverse();
                            for b in &mut bs {
                                *b = -*b;
                            }
                        }
                        _ => {
                            return Err(
                                "join needs an ordered chain with unique matching endpoints".into(),
                            )
                        }
                    }
                } else {
                    points.push(l.p0);
                }
                points.extend(pts.into_iter().skip(1));
                bulges.extend(bs);
                if points.len() > 4096 {
                    return Err("join exceeds 4096 vertices".into());
                }
            }
            batch.reserve(1, points.len())?;
            let closed = match (points.first(), points.last()) {
                (Some(&first_pt), Some(&last_pt)) => first_pt.distance(last_pt) <= tolerance,
                _ => false,
            };
            if closed {
                points.pop();
            }
            if points.len() < if closed { 3 } else { 2 }
                || points
                    .iter()
                    .enumerate()
                    .any(|(i, p)| points[..i].iter().any(|q| p.distance(*q) <= tolerance))
            {
                return Err("ambiguous or degenerate join".into());
            }
            let mut poly =
                LwPolyline::from_points(points.iter().map(|p| Vector2::new(p.x, p.y)).collect());
            for (v, b) in poly.vertices.iter_mut().zip(bulges) {
                v.bulge = b
            }
            if closed {
                poly.close();
            }
            common.handle = Handle::NULL;
            poly.common = common;
            let h = insert(doc, EntityType::LwPolyline(poly))?;
            for &id in &ids {
                doc.remove_entity(id).ok_or("missing join source")?;
                batch.deleted.insert(id);
                batch.modified.insert(id);
            }
            batch.record_lineage(Op::Join, &ids, &[h]);
            result["removed_handles"] = json!(ids.into_iter().map(hex).collect::<Vec<_>>());
            result["new_handle_hex"] = json!(hex(h));
            vec![h]
        }
        Command::Set {
            handle_hex, attributes, dynamic_params, layer, lineweight, color,
            linetype, transparency, linetype_scale, value, raw_value, text_override, offset, from, to, expected_old,
        } => {
            let h = handle(&handle_hex)?;
            if value.is_some() && raw_value.is_some() {
                return Err("use value or raw_value, not both".into());
            }
            if let Some(expected) = &expected_old {
                super::expected::check(
                    doc,
                    h,
                    expected,
                    super::expected::Declared {
                        value: value.is_some(),
                        text_override: text_override.is_some(),
                        attributes: attributes.as_ref(),
                    },
                )?;
            }
            if let Some(dyn_params) = dynamic_params {
                if [attributes.is_some(), layer.is_some(), lineweight.is_some(), color.is_some(), linetype.is_some(), transparency.is_some(), linetype_scale.is_some(), value.is_some(), raw_value.is_some(), text_override.is_some(), offset.is_some(), from.is_some(), to.is_some()].into_iter().any(|b| b) { return Err("set dynamic_params separately from other properties".into()); }
                super::dyn_block_eval::apply_dynamic_params(doc, batch, h, &dyn_params).map_err(|e| e.message().to_owned())?;
            } else if let Some(attributes) = attributes {
                if layer.is_some()
                    || lineweight.is_some()
                    || color.is_some()
                    || linetype.is_some()
                    || transparency.is_some() || linetype_scale.is_some()
                    || value.is_some()
                    || raw_value.is_some()
                    || text_override.is_some()
                    || offset.is_some()
                    || from.is_some()
                    || to.is_some()
                {
                    return Err("set attributes separately from other properties".into());
                }
                let next = super::attributes::updated_in_place(doc, h, attributes)
                    .map_err(|e| e.message().to_owned())?;
                replace(doc, h, next)?;
                batch.modified.insert(h);
            } else {
                let look = Appearance { layer, lineweight, color, linetype, transparency, linetype_scale };
                let dimension = matches!(doc.get_entity(h), Some(EntityType::Dimension(_)));
                if dimension && (value.is_some() || raw_value.is_some()) {
                    return Err("value requires TEXT or MTEXT".into());
                }
                if !dimension && (text_override.is_some() || offset.is_some()) {
                    return Err("expected DIMENSION".into());
                }
                let geometry = value.is_some()
                    || raw_value.is_some()
                    || text_override.is_some()
                    || offset.is_some()
                    || from.is_some()
                    || to.is_some();
                appearance_only = !geometry;
                if !geometry {
                    if !look.restyle(doc, batch, h)? {
                        return Err("set requires a change".into());
                    }
                } else if dimension {
                    super::dimensions::update(doc, batch, h, text_override, offset, from, to)?;
                    batch.modified.insert(h);
                    look.restyle(doc, batch, h)?;
                } else {
                    let content_only = (value.is_some() || raw_value.is_some()) && from.is_none() && to.is_none()
                        && look.layer.is_none() && look.lineweight.is_none()
                        && look.color.is_none() && look.linetype.is_none() && look.linetype_scale.is_none();
                    let leader = matches!(doc.get_entity(h), Some(EntityType::MultiLeader(_)));
                    let mut e = if content_only || leader {
                        text_target(doc, h, batch)?.clone()
                    } else {
                        target(doc, h)?.clone()
                    };
                    if from.is_some() || to.is_some() {
                        let l = line(&e)?;
                        let at = |[x, y]: Point| P::new(x, y);
                        e = segment(
                            &e,
                            Line::new(from.map(at).unwrap_or(l.p0), to.map(at).unwrap_or(l.p1)),
                        )?;
                    }
                    apply_text_field(&mut e, value, raw_value, &mut result)
                        .map_err(|err| err.message().to_owned())?;
                    look.apply(doc, &mut e)?;
                    if doc.get_entity(h) == Some(&e) {
                        return Err("set requires a change".into());
                    }
                    replace(doc, h, e)?;
                    batch.modified.insert(h);
                }
            }
            vec![h]
        }
    };
    if let Some(support) = support {
        support.finish(doc, batch, &handles, &mut result)?;
    }
    result["result_handles"] = json!(handles.iter().copied().map(hex).collect::<Vec<_>>());
    Ok(Applied { receipt: result, handles, existing, appearance_only })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc_with_mtext(raw: &str) -> (CadDocument, Handle) {
        let mut doc = CadDocument::new();
        let m = acadrust::entities::MText::with_value(raw.to_owned(), acadrust::Vector3::ZERO);
        let h = doc.add_entity(EntityType::MText(Box::new(m))).unwrap();
        (doc, h)
    }

    #[test]
    fn set_raw_value_preserves_codes_and_value_warns_when_stripping() {
        let formatted = r"{\C1;Red} and {\fArial|b1;Bold}";
        let (mut doc, h) = doc_with_mtext(formatted);
        let mut batch = Batch::new();

        // Both value and raw_value rejected.
        let both = json!({"op":"set","handle_hex":hex(h),"value":"x","raw_value":"y"});
        assert!(apply(&mut doc, &mut batch, both, true).is_err());

        // Unbalanced braces rejected without changing stored value.
        let bad = json!({"op":"set","handle_hex":hex(h),"raw_value":r"{\C1;Red"});
        assert!(apply(&mut doc, &mut batch, bad, true).is_err());

        // raw_value keeps formatting codes verbatim.
        let updated = r"{\C1;Red} and {\fArial|b1;Bold!}";
        let ok = json!({"op":"set","handle_hex":hex(h),"raw_value":updated});
        let res = apply(&mut doc, &mut batch, ok, true).unwrap();
        assert!(res.receipt.get("formatting_removed").is_none());
        let Some(EntityType::MText(m)) = doc.get_entity(h) else { panic!("expected MTEXT") };
        assert_eq!(m.value, updated);

        // Plain `value` warns when old MTEXT had formatting codes.
        let strip = json!({"op":"set","handle_hex":hex(h),"value":"Red and Bold!"});
        let res2 = apply(&mut doc, &mut batch, strip, true).unwrap();
        assert_eq!(res2.receipt.get("formatting_removed"), Some(&json!(true)));
        let Some(EntityType::MText(m)) = doc.get_entity(h) else { panic!("expected MTEXT") };
        assert_eq!(m.value, "Red and Bold!");

        // Plain `value` over plain MTEXT omits `formatting_removed`.
        let plain = json!({"op":"set","handle_hex":hex(h),"value":"Plain again"});
        let res3 = apply(&mut doc, &mut batch, plain, true).unwrap();
        assert!(res3.receipt.get("formatting_removed").is_none());
    }

    #[test]
    fn set_raw_value_rejects_text_entity() {
        let mut doc = CadDocument::new();
        let t = acadrust::entities::Text::with_value("Hello", acadrust::Vector3::ZERO);
        let h = doc.add_entity(EntityType::Text(Box::new(t))).unwrap();
        let mut batch = Batch::new();
        let bad = json!({"op":"set","handle_hex":hex(h),"raw_value":r"{\C1;Hello}"});
        assert!(apply(&mut doc, &mut batch, bad, true).is_err());
    }
}
