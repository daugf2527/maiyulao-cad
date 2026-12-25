//! Stretch one side of an exact XY rectangle without replacing its vertices.
use super::{handle, replace, target, Batch};
use crate::CadError;
use acadrust::{CadDocument, EntityType, Handle};
use kurbo::Rect;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Axis {
    X,
    Y,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    handle_hex: String,
    axis: Axis,
    edge: f64,
    destination: f64,
}

pub(super) fn apply(
    doc: &mut CadDocument,
    batch: &mut Batch,
    request: Request,
) -> Result<Vec<Handle>, CadError> {
    let Request {
        handle_hex,
        axis,
        edge,
        destination,
    } = request;
    let h = handle(&handle_hex).map_err(CadError::invalid_args)?;
    let mut next = target(doc, h).map_err(CadError::invalid_args)?.clone();
    let EntityType::LwPolyline(poly) = &mut next else {
        return Err(CadError::invalid_args(
            "stretch_rect_edge requires LWPOLYLINE",
        ));
    };
    let [a, b, c, d] = poly.vertices.as_slice() else {
        return Err(CadError::invalid_args("expected four rectangle vertices"));
    };
    if !poly.is_closed
        || poly
            .vertices
            .iter()
            .any(|v| v.bulge != 0. || !v.location.x.is_finite() || !v.location.y.is_finite())
    {
        return Err(CadError::invalid_args(
            "expected a closed, straight rectangle",
        ));
    }
    // Opposite corners fix both other vertices, in either winding.
    let xy = |p: acadrust::Vector2| (p.x, p.y);
    let (a, b, c, d) = (
        xy(a.location),
        xy(b.location),
        xy(c.location),
        xy(d.location),
    );
    let bounds = Rect::from_points(a, c);
    let corners = ((a.0, c.1), (c.0, a.1));
    if bounds.is_zero_area() || !bounds.is_finite() || ((b, d) != corners && (d, b) != corners) {
        return Err(CadError::invalid_args(
            "expected a nondegenerate axis-aligned rectangle",
        ));
    }
    let (lo, hi) = match axis {
        Axis::X => (bounds.x0, bounds.x1),
        Axis::Y => (bounds.y0, bounds.y1),
    };
    if !destination.is_finite()
        || edge == destination
        || !((edge == lo && destination < hi) || (edge == hi && destination > lo))
    {
        return Err(CadError::invalid_args(
            "missing, unchanged, collapsed or inverted rectangle edge",
        ));
    }
    for vertex in &mut poly.vertices {
        let ordinate = match axis {
            Axis::X => &mut vertex.location.x,
            Axis::Y => &mut vertex.location.y,
        };
        if *ordinate == edge {
            *ordinate = destination;
        }
    }
    replace(doc, h, next).map_err(CadError::invalid_args)?;
    batch.modified.insert(h);
    Ok(vec![h])
}
