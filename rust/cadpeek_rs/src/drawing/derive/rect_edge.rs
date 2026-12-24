//! Stretch one side of an exact XY rectangle without replacing its vertices.
use super::{handle, replace, target, Batch};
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
) -> Result<Vec<Handle>, String> {
    let Request {
        handle_hex,
        axis,
        edge,
        destination,
    } = request;
    let h = handle(&handle_hex)?;
    let mut next = target(doc, h)?.clone();
    let EntityType::LwPolyline(poly) = &mut next else {
        return Err("stretch_rect_edge requires LWPOLYLINE".into());
    };
    let [a, b, c, d] = poly.vertices.as_slice() else {
        return Err("expected four rectangle vertices".into());
    };
    if !poly.is_closed
        || poly
            .vertices
            .iter()
            .any(|v| v.bulge != 0. || !v.location.x.is_finite() || !v.location.y.is_finite())
    {
        return Err("expected a closed, straight rectangle".into());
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
        return Err("expected a nondegenerate axis-aligned rectangle".into());
    }
    let (lo, hi) = match axis {
        Axis::X => (bounds.x0, bounds.x1),
        Axis::Y => (bounds.y0, bounds.y1),
    };
    if !destination.is_finite()
        || edge == destination
        || !((edge == lo && destination < hi) || (edge == hi && destination > lo))
    {
        return Err("missing, unchanged, collapsed or inverted rectangle edge".into());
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
    replace(doc, h, next)?;
    batch.modified.insert(h);
    Ok(vec![h])
}
