//! `join` with `"result": "line"`: several LINEs of one straight line become the first one.
use super::{replace, segment, target, Batch};
use crate::{drawing::geometry, CadError};
use acadrust::{entities::EntityCommon, CadDocument, EntityType, Handle};
use cad_kernel::ScaleContext;
use kurbo::{Line, Point, Vec2};
use serde::{Deserialize, Deserializer};

/// Without it a join gives an LWPOLYLINE.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum JoinResult {
    Line,
}

/// `null` is an unknown value too, not a join into a polyline.
pub(super) fn given<'de, D: Deserializer<'de>>(raw: D) -> Result<Option<JoinResult>, D::Error> {
    JoinResult::deserialize(raw).map(Some)
}

/// JSON cannot hold NaN or infinity; this guards callers inside the program.
pub(super) fn usable(tolerance: f64) -> bool {
    tolerance.is_finite() && tolerance >= 0.
}

/// The caller adds the error code and the number of the operation.
pub(super) fn reason(e: CadError) -> String {
    match e {
        CadError::InvalidArgs(message) => message,
        e => e.to_string(),
    }
}

/// A joined source loses its own properties, so they must equal those of the first one.
pub(super) fn compatible(first: &EntityCommon, e: &EntityType) -> bool {
    let c = e.common();
    c.layer == first.layer
        && c.line_weight == first.line_weight
        && c.linetype == first.linetype
        && c.linetype_scale == first.linetype_scale
        && c.invisible == first.invisible
        && c.material_handle == first.material_handle
        && c.plotstyle_handle == first.plotstyle_handle
        && c.color == first.color
        && c.transparency == first.transparency
        && c.extended_data.is_empty()
        && crate::geometry_core::extrusion_thickness(e) == 0.
}

/// Properties that a join into a polyline has always ignored.
pub(super) fn same_details(a: &EntityCommon, b: &EntityCommon) -> bool {
    a.color_name == b.color_name
        && a.color_book_handle == b.color_book_handle
        && a.material_flags == b.material_flags
        && a.plotstyle_flags == b.plotstyle_flags
        && a.shadow_flags == b.shadow_flags
        && a.full_visual_style_handle == b.full_visual_style_handle
        && a.face_visual_style_handle == b.face_visual_style_handle
        && a.edge_visual_style_handle == b.edge_visual_style_handle
}

fn sources(doc: &CadDocument, ids: &[Handle]) -> Result<Vec<Line>, CadError> {
    let mut out: Vec<Line> = Vec::with_capacity(ids.len());
    let first = target(doc, ids[0]).map_err(CadError::invalid_args)?.common();
    for &id in ids {
        let e = target(doc, id).map_err(CadError::invalid_args)?;
        if !matches!(e, EntityType::Line(_)) {
            return Err(CadError::invalid_args("join with result line takes only LINE objects"));
        }
        if !compatible(first, e) || !same_details(first, e.common()) {
            return Err(CadError::invalid_args("join requires compatible independent line properties"));
        }
        out.push(geometry::line(e).map_err(CadError::invalid_args)?);
    }
    Ok(out)
}

/// Turn each line so that it starts where the one before it ends.
fn chain(lines: &mut [Line], tolerance: f64) -> Result<(), CadError> {
    let broken = || CadError::invalid_args("join needs an ordered chain with unique matching endpoints");
    let near = |p: Point, q: Point| p.distance(q) <= tolerance;
    let second = lines[1];
    let meets = |p: Point| near(p, second.p0) || near(p, second.p1);
    if meets(lines[0].p0) && !meets(lines[0].p1) {
        lines[0] = lines[0].reversed();
    }
    for i in 1..lines.len() {
        let end = lines[i - 1].p1;
        match (near(end, lines[i].p0), near(end, lines[i].p1)) {
            (true, false) => {}
            (false, true) => lines[i] = lines[i].reversed(),
            _ => return Err(broken()),
        }
    }
    Ok(())
}

/// How far `l` may lead away from a straight line: the usual share of its length, or the
/// rounding of its coordinates where the drawing is far from the origin.
fn straight_tolerance(l: Line) -> f64 {
    let ends = [geometry::coords(l.p0), geometry::coords(l.p1)];
    let far = ends.iter().flatten().fold(0_f64, |m, v| m.max(v.abs()));
    ScaleContext::ring_close_eps(&ends).max(ScaleContext::relative_span_eps(far, 0.))
}

fn straight(lines: &[Line]) -> Result<Line, CadError> {
    let whole = Line::new(lines[0].p0, lines[lines.len() - 1].p1);
    let length = whole.length();
    if !length.is_finite() {
        return Err(CadError::invalid_args("join exceeds the coordinate range"));
    }
    let axis = whole.p1 - whole.p0;
    if lines.iter().any(|l| (l.p1 - l.p0).dot(axis) <= 0.) {
        return Err(CadError::invalid_args("join with result line cannot fold back or close"));
    }
    let across = |v: Vec2| v.cross(axis).abs() / length;
    let limit = straight_tolerance(whole);
    // A short piece never gets far from a long line, so compare its direction as well.
    let bent = |l: &Line| {
        across(l.p0 - whole.p0) > limit
            || across(l.p1 - whole.p0) > limit
            || across(l.p1 - l.p0) > straight_tolerance(*l)
    };
    if lines.iter().any(bent) {
        return Err(CadError::invalid_args(
            "join with result line needs LINEs on one straight line; omit result for a polyline",
        ));
    }
    Ok(whole)
}

/// Keep the first LINE with its handle and direction, and remove the others.
pub(super) fn into_line(
    doc: &mut CadDocument,
    batch: &mut Batch,
    ids: &[Handle],
    tolerance: f64,
) -> Result<(), CadError> {
    let mut lines = sources(doc, ids)?;
    let drawn = lines[0];
    chain(&mut lines, tolerance)?;
    let mut whole = straight(&lines)?;
    if lines[0] != drawn {
        whole = whole.reversed();
    }
    let source = doc.get_entity(ids[0]).ok_or_else(|| CadError::invalid_args("missing join source"))?;
    let next = segment(source, whole).map_err(CadError::invalid_args)?;
    replace(doc, ids[0], next).map_err(CadError::invalid_args)?;
    batch.modified.insert(ids[0]);
    for &id in &ids[1..] {
        doc.remove_entity(id).ok_or_else(|| CadError::invalid_args("missing join source"))?;
        batch.deleted.insert(id);
        batch.modified.insert(id);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::usable;

    #[test]
    fn join_tolerance_is_finite_and_not_negative() {
        for good in [0., -0., 0.5, f64::MAX] {
            assert!(usable(good), "{good}");
        }
        for bad in [-1., -f64::MIN_POSITIVE, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(!usable(bad), "{bad}");
        }
    }
}
