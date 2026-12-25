//! Repartition native paths only when both surviving endpoint snaps
//! can be proved against the same dimension witnesses.
use super::{clean_support, derive, dim_links, geometry, Batch};
use crate::drawing::path::{Path, EPS};
use acadrust::{CadDocument, EntityType, Handle};
use kurbo::Point;
use std::f64::consts::TAU;

pub(super) fn same_geometry(a: &EntityType, b: &EntityType) -> bool {
    match (a, b) {
        (EntityType::LwPolyline(x), EntityType::LwPolyline(y)) => {
            x.vertices == y.vertices
                && x.normal == y.normal
                && x.elevation == y.elevation
                && x.is_closed == y.is_closed
                && x.plinegen == y.plinegen
                && x.thickness == y.thickness
                && x.constant_width == y.constant_width
        }
        (EntityType::Arc(x), EntityType::Arc(y)) => {
            x.center == y.center
                && x.radius == y.radius
                && x.normal == y.normal
                && x.thickness == y.thickness
                && x.start_angle == y.start_angle
                && x.end_angle == y.end_angle
        }
        (EntityType::Line(x), EntityType::Line(y)) => {
            x.start == y.start && x.end == y.end && x.normal == y.normal && x.thickness == y.thickness
        }
        _ => matches!((geometry::line(a), geometry::line(b)), (Ok(x),Ok(y)) if x==y),
    }
}

pub(super) fn partition(
    doc: &mut CadDocument,
    batch: &mut Batch,
    first: Handle,
    other: Option<Handle>,
    at: Point,
) -> Result<(Handle, Option<i32>), String> {
    let mut source = clean_support(doc, first)?;
    if matches!(source, EntityType::LwPolyline(_)) {
        let (second, offset) = polyline(doc, batch, source, other, at)?;
        return Ok((second, Some(offset)));
    }
    let path = Path::new(&source)?;
    let EntityType::Arc(a) = &mut source else {
        return Err("expected an ARC".into());
    };
    dim_links::arc_end(a)?;
    if let Some(second) = other {
        let mut next = clean_support(doc, second)?;
        Path::new(&next)?;
        let EntityType::Arc(b) = &mut next else {
            return Err("expected another ARC".into());
        };
        dim_links::arc_end(b)?;
        b.common.handle = first;
        if first == second
            || a.common != b.common
            || a.center != b.center
            || a.radius != b.radius
            || a.end_angle != b.start_angle
            || a.sweep_angle() + b.sweep_angle() >= TAU
        {
            return Err("join requires ordered, contiguous arcs on the same circle".into());
        }
        a.end_angle = b.end_angle;
        dim_links::arc_end(a)?;
        Path::new(&source)?;
        derive::replace(doc, first, source)?;
        return Ok((second, None));
    }
    let (t, point) = path.nearest(at)?;
    if !(0. ..1.).contains(&t) || t == 0. || !at.is_finite() || at.distance(point) > EPS * a.radius
    {
        return Err("break requires an interior point on the ARC".into());
    }
    let end = a.end_angle;
    let mut tail = derive::cut::slice(&source, &path, t, 1.)?;
    let (EntityType::Arc(a), EntityType::Arc(b)) = (&mut source, &mut tail) else {
        return Err("lost native ARC".into());
    };
    // Re-evaluating the outer angle modulo a turn can move the witness by one ULP.
    b.end_angle = end;
    a.end_angle = b.start_angle;
    dim_links::arc_end(a)?;
    dim_links::arc_end(b)?;
    Path::new(&source)?;
    Path::new(&tail)?;
    batch.reserve(1, 1)?;
    let second = derive::insert(doc, tail)?;
    derive::replace(doc, first, source)?;
    Ok((second, None))
}

fn open_path(e: &EntityType) -> Result<Path, String> {
    let EntityType::LwPolyline(p) = e else {
        return Err("expected LWPOLYLINE".into());
    };
    derive::cut::simple(p)?;
    if p.is_closed
        || p.plinegen
        || p.constant_width != 0.
        || p.vertices.last().is_none_or(|v| v.bulge != 0.)
    {
        return Err("expected an open, unweighted polyline without a trailing bulge".into());
    }
    Path::new(e)
}

fn polyline(
    doc: &mut CadDocument,
    batch: &mut Batch,
    mut source: EntityType,
    other: Option<Handle>,
    at: Point,
) -> Result<(Handle, i32), String> {
    let first = source.common().handle;
    let path = open_path(&source)?;
    let n = path.spans.len();
    let offset = |count| i32::try_from(count).map_err(|_| "vertex marker overflow");
    if let Some(second) = other {
        let mut next = clean_support(doc, second)?;
        open_path(&next)?;
        next.common_mut().handle = first;
        let (EntityType::LwPolyline(a), EntityType::LwPolyline(b)) = (&mut source, next) else {
            return Err("expected two polylines".into());
        };
        if first == second
            || a.common != b.common
            || a.vertices.last().map(|v| v.location) != b.vertices.first().map(|v| v.location)
        {
            return Err("join requires compatible end-to-start polylines".into());
        }
        // Keep the first path's last vertex as a junction with the outgoing bulge.
        a.vertices.pop();
        a.vertices.extend(b.vertices);
        offset(a.vertices.len() - 1)?;
        derive::replace(doc, first, source)?;
        return Ok((second, offset(n)?));
    }
    let (t, point) = path.nearest(at)?;
    let index = t.floor() as usize;
    let span = path.spans.get(index).ok_or("cut is outside the path")?;
    if t <= 0. || !at.is_finite() || at.distance(point) > EPS * span.length() {
        return Err("break requires an interior point on the polyline".into());
    }
    let prefix = derive::cut::slice(&source, &path, 0., t)?;
    let suffix = derive::cut::slice(&source, &path, t, n as f64)?;
    Path::new(&prefix)?;
    Path::new(&suffix)?;
    batch.reserve(1, n)?;
    let second = derive::insert(doc, suffix)?;
    derive::replace(doc, first, prefix)?;
    Ok((second, offset(index)?))
}
