//! Repartition native paths only when both surviving endpoint snaps
//! can be proved against the same dimension witnesses.
use super::{clean_support, derive, dim_links, geometry, Batch};
use crate::drawing::path::{Path, EPS};
use acadrust::{CadDocument, EntityType, Handle};
use kurbo::Point;
use std::f64::consts::TAU;

pub(super) fn same_geometry(a: &EntityType, b: &EntityType) -> bool {
    match (a, b) {
        (EntityType::Arc(x), EntityType::Arc(y)) => {
            x.center == y.center
                && x.radius == y.radius
                && x.normal == y.normal
                && x.thickness == y.thickness
                && x.start_angle == y.start_angle
                && x.end_angle == y.end_angle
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
) -> Result<Handle, String> {
    let mut source = clean_support(doc, first)?;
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
        return Ok(second);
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
    Ok(second)
}
