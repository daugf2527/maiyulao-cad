//! General `stretch` operation (#495): moves points/vertices inside an
//! axis-aligned box by `delta`, keeping bulges on `LWPOLYLINE`, preserving
//! sagitta height on `ARC`, and delegating whole-entity moves to
//! `transforms::Change::move_entity` so association and protection rules match `move`.

use super::{
    associative::Similarity,
    batch::{hex, Batch},
    path::{Path, EPS},
    schema::Point,
    transforms::Change,
};
use crate::CadError;
use acadrust::{CadDocument, EntityType, Handle, Vector2, Vector3};
use kurbo::Vec2;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::f64::consts::TAU;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    #[allow(dead_code)]
    op: String,
    #[serde(alias = "refs")]
    handles: Vec<String>,
    #[serde(rename = "box")]
    window: [Point; 2],
    delta: Point,
}

#[derive(Clone, Copy)]
struct Box2d {
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
}

impl Box2d {
    fn new(a: Point, b: Point) -> Result<Self, CadError> {
        if !(a[0].is_finite() && a[1].is_finite() && b[0].is_finite() && b[1].is_finite()) {
            return Err(CadError::invalid_args("stretch box must be finite"));
        }
        Ok(Self {
            min_x: a[0].min(b[0]),
            min_y: a[1].min(b[1]),
            max_x: a[0].max(b[0]),
            max_y: a[1].max(b[1]),
        })
    }

    fn contains(self, x: f64, y: f64) -> bool {
        x >= self.min_x && x <= self.max_x && y >= self.min_y && y <= self.max_y
    }
}

enum StretchPlan {
    None,
    WholeMove,
    Partial(EntityType),
}

fn plan_line(l: &acadrust::entities::Line, win: Box2d, delta: Point) -> Result<StretchPlan, CadError> {
    if l.normal != Vector3::UNIT_Z || l.start.z != 0.0 || l.end.z != 0.0 {
        return Err(CadError::invalid_args("stretch LINE must lie in planar XY"));
    }
    let m0 = win.contains(l.start.x, l.start.y);
    let m1 = win.contains(l.end.x, l.end.y);
    if !m0 && !m1 {
        return Ok(StretchPlan::None);
    }
    if m0 && m1 {
        return Ok(StretchPlan::WholeMove);
    }
    let mut next = l.clone();
    if m0 {
        next.start.x += delta[0];
        next.start.y += delta[1];
    } else {
        next.end.x += delta[0];
        next.end.y += delta[1];
    }
    let scale = l.start.distance(&l.end).max(delta[0].hypot(delta[1])).max(1.0);
    if next.start.distance(&next.end) <= EPS * scale {
        return Err(CadError::invalid_args("stretch collapsed LINE to zero length"));
    }
    next.common.raw_record = None;
    Ok(StretchPlan::Partial(EntityType::Line(next)))
}

fn plan_lwpoly(lp: &acadrust::entities::LwPolyline, win: Box2d, delta: Point) -> Result<StretchPlan, CadError> {
    if lp.normal != Vector3::UNIT_Z || lp.elevation != 0.0 || lp.vertices.len() < 2 {
        return Err(CadError::invalid_args("stretch LWPOLYLINE must be planar XY with >=2 vertices"));
    }
    let flags: Vec<bool> = lp
        .vertices
        .iter()
        .map(|v| win.contains(v.location.x, v.location.y))
        .collect();
    let count = flags.iter().filter(|&&f| f).count();
    if count == 0 {
        return Ok(StretchPlan::None);
    }
    if count == flags.len() {
        return Ok(StretchPlan::WholeMove);
    }
    let mut next = lp.clone();
    let mut scale = delta[0].hypot(delta[1]).max(1.0);
    for (v, moved) in next.vertices.iter_mut().zip(flags) {
        if moved {
            v.location.x += delta[0];
            v.location.y += delta[1];
        }
        scale = scale.max(v.location.x.abs()).max(v.location.y.abs());
    }
    let n = next.vertices.len();
    let segs = if next.is_closed { n } else { n - 1 };
    for i in 0..segs {
        let a = next.vertices[i].location;
        let b = next.vertices[(i + 1) % n].location;
        if (b.x - a.x).hypot(b.y - a.y) <= EPS * scale {
            return Err(CadError::invalid_args("stretch collapsed LWPOLYLINE segment to zero length"));
        }
    }
    next.common.raw_record = None;
    let ent = EntityType::LwPolyline(next);
    Path::new(&ent).map_err(CadError::invalid_args)?;
    Ok(StretchPlan::Partial(ent))
}

fn plan_arc(a: &acadrust::entities::Arc, win: Box2d, delta: Point) -> Result<StretchPlan, CadError> {
    if a.normal != Vector3::UNIT_Z || a.center.z != 0.0 || !a.radius.is_finite() || a.radius <= 0.0 {
        return Err(CadError::invalid_args("stretch ARC must lie in planar XY"));
    }
    let c = Vec2::new(a.center.x, a.center.y);
    let p0 = c + Vec2::from_angle(a.start_angle) * a.radius;
    let p1 = c + Vec2::from_angle(a.end_angle) * a.radius;
    let m0 = win.contains(p0.x, p0.y);
    let m1 = win.contains(p1.x, p1.y);
    if !m0 && !m1 {
        return Ok(StretchPlan::None);
    }
    if m0 && m1 {
        return Ok(StretchPlan::WholeMove);
    }
    let sweep = (a.end_angle - a.start_angle).rem_euclid(TAU);
    if sweep <= 0.0 || sweep >= TAU {
        return Err(CadError::invalid_args("stretch ARC has degenerate sweep"));
    }
    // Preserve exact arc sagitta height h = r * (1 - cos(sweep / 2)).
    let height = a.radius * (1.0 - (sweep * 0.5).cos());
    let d = Vec2::new(delta[0], delta[1]);
    let (n0, n1) = if m0 { (p0 + d, p1) } else { (p0, p1 + d) };
    let chord = (n1 - n0).hypot();
    let scale = a.radius.max(chord).max(d.hypot()).max(1.0);
    if !chord.is_finite() || chord <= EPS * scale {
        return Err(CadError::invalid_args("stretch collapsed ARC chord to zero length"));
    }
    let bulge = (2.0 * height) / chord;
    let rebuilt = cad_kernel::curves::bulge_arc([n0.x, n0.y], [n1.x, n1.y], bulge)
        .ok_or_else(|| CadError::invalid_args("stretch could not reconstruct ARC with preserved height"))?;
    let mut next = a.clone();
    next.center = Vector3::new(rebuilt.center.x, rebuilt.center.y, 0.0);
    next.radius = rebuilt.radii.x;
    next.start_angle = rebuilt.start_angle.rem_euclid(TAU);
    next.end_angle = (rebuilt.start_angle + rebuilt.sweep_angle).rem_euclid(TAU);
    next.common.raw_record = None;
    let ent = EntityType::Arc(next);
    Path::new(&ent).map_err(CadError::invalid_args)?;
    Ok(StretchPlan::Partial(ent))
}

fn base_point(ent: &EntityType) -> Result<Vector2, CadError> {
    match ent {
        EntityType::Circle(c) => Ok(Vector2::new(c.center.x, c.center.y)),
        EntityType::Ellipse(e) => Ok(Vector2::new(e.center.x, e.center.y)),
        EntityType::Point(p) => Ok(Vector2::new(p.location.x, p.location.y)),
        EntityType::Text(t) => Ok(Vector2::new(t.insertion_point.x, t.insertion_point.y)),
        EntityType::MText(m) => Ok(Vector2::new(m.insertion_point.x, m.insertion_point.y)),
        other => {
            if let Some(i) = cad_kernel::as_insert(other) {
                return Ok(Vector2::new(i.insert_point.x, i.insert_point.y));
            }
            Err(CadError::invalid_args(format!(
                "unsupported entity type '{}' for stretch",
                other.as_entity().entity_type()
            )))
        }
    }
}

fn plan_entity(ent: &EntityType, win: Box2d, delta: Point) -> Result<StretchPlan, CadError> {
    match ent {
        EntityType::Line(l) => plan_line(l, win, delta),
        EntityType::LwPolyline(lp) => plan_lwpoly(lp, win, delta),
        EntityType::Arc(a) => plan_arc(a, win, delta),
        other => {
            let p = base_point(other)?;
            Ok(if win.contains(p.x, p.y) {
                StretchPlan::WholeMove
            } else {
                StretchPlan::None
            })
        }
    }
}

pub(super) fn apply(
    doc: &mut CadDocument,
    batch: &mut Batch,
    raw: Value,
) -> Result<(Value, Vec<Handle>, usize), CadError> {
    let req: Request = serde_json::from_value(raw).map_err(|e| CadError::invalid_args(e.to_string()))?;
    if req.handles.is_empty() {
        return Err(CadError::invalid_args("stretch requires at least one handle"));
    }
    if !(req.delta[0].is_finite() && req.delta[1].is_finite()) || req.delta == [0.0, 0.0] {
        return Err(CadError::invalid_args("stretch requires a non-zero finite delta"));
    }
    let win = Box2d::new(req.window[0], req.window[1])?;
    let mut seen = HashSet::new();
    let mut moved = Vec::new();
    for raw_h in &req.handles {
        let h = batch.reference(raw_h).map_err(CadError::invalid_args)?;
        if h.is_null() || !seen.insert(h) {
            return Err(CadError::invalid_args("null or repeated handle in stretch"));
        }
        let ent = doc
            .get_entity(h)
            .ok_or_else(|| CadError::invalid_args("unknown entity in stretch"))?;
        match plan_entity(ent, win, req.delta)? {
            StretchPlan::None => {}
            StretchPlan::WholeMove => {
                Change::move_entity(doc, h, req.delta)?;
                batch.modified.insert(h);
                batch.record_similarity_touch(h, Similarity::translate(req.delta));
                moved.push(h);
            }
            StretchPlan::Partial(next) => {
                Change::check_move_target(doc, h, req.delta)?;
                if crate::text_decode::entity_has_invalid_coords(&next) {
                    return Err(CadError::invalid_args("stretched coordinates exceed safe bounds"));
                }
                *doc.get_entity_mut(h)
                    .ok_or_else(|| CadError::invalid_args("lost stretch target"))? = next;
                batch.modified.insert(h);
                batch.bump_touch(h);
                moved.push(h);
            }
        }
    }
    if moved.is_empty() {
        return Err(CadError::invalid_args("stretch box matched no movable points"));
    }
    let count = moved.len();
    let receipt = json!({
        "op": "stretch",
        "handles": moved.iter().map(|&h| hex(h)).collect::<Vec<_>>(),
        "delta": req.delta,
    });
    Ok((receipt, moved, count))
}
