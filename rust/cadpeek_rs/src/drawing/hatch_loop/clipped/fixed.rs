//! Fixed polylines are read-only. Keep the selected source span, not just
//! the handle: separate edges can lie on different spans of one entity.
use super::{covers, identity, invalid};
use crate::CadError;
use acadrust::{entities::hatch::BoundaryPath, CadDocument, EntityType, Handle};
use kurbo::Line;

pub(super) fn sources(
    doc: &CadDocument,
    path: &BoundaryPath,
    count: usize,
) -> Result<Vec<(Handle, Line, bool)>, CadError> {
    let mut lines = Vec::new();
    for &h in &path.boundary_handles {
        if let Some(EntityType::LwPolyline(poly)) = doc.get_entity(h) {
            crate::drawing::path::check_pairs(
                count,
                lines.len().saturating_add(
                    poly.vertices
                        .len()
                        .saturating_sub(usize::from(!poly.is_closed)),
                ),
            )
            .map_err(CadError::invalid_args)?;
            let spans = super::super::polyline_fixed::spans(doc, h)?;
            if spans.is_empty() || spans.iter().any(|l| !l.length().is_finite()) {
                return Err(invalid());
            }
            lines.extend(spans.into_iter().map(|l| (h, l, true)));
        } else {
            lines.push((h, identity::support(doc, h)?, false));
        }
    }
    crate::drawing::path::check_pairs(count, lines.len()).map_err(CadError::invalid_args)?;
    Ok(lines)
}

// Preserve the exact finite interval on every varying coordinate. For
// an axial span the constant coordinate is an incidence constraint, not
// a parameter bound. Resolve must still certify both adjoining corners.
pub(super) fn candidate(line: Line, edge: Line) -> bool {
    let bounds = kurbo::Rect::from_points(line.p0, line.p1);
    [edge.p0, edge.p1].into_iter().all(|p| {
        (bounds.x0 == bounds.x1 || (bounds.x0..=bounds.x1).contains(&p.x))
            && (bounds.y0 == bounds.y1 || (bounds.y0..=bounds.y1).contains(&p.y))
            && (covers(line, p) || super::interior_candidate(line, p))
    })
}

pub(super) fn needs_crossing(fixed: &[(usize, Line)], index: usize, p: kurbo::Point) -> bool {
    lookup(index, fixed).is_some_and(|l| {
        (l.p0.x == l.p1.x && l.p0.x != p.x) || (l.p0.y == l.p1.y && l.p0.y != p.y) || !covers(l, p)
    })
}

fn lookup(index: usize, fixed: &[(usize, Line)]) -> Option<Line> {
    fixed
        .binary_search_by_key(&index, |&(i, _)| i)
        .ok()
        .map(|i| fixed[i].1)
}

pub(in crate::drawing::hatch_loop) fn support(
    doc: &CadDocument,
    h: Handle,
    index: usize,
    fixed: &[(usize, Line)],
) -> Result<Line, CadError> {
    match lookup(index, fixed) {
        Some(span) => Ok(span),
        None => identity::support(doc, h),
    }
}

pub(in crate::drawing::hatch_loop) fn adjust(
    doc: &CadDocument,
    h: Handle,
    (index, fixed): (usize, &[(usize, Line)]),
    previous: Line,
    new: Line,
) -> Result<Option<Line>, CadError> {
    if let Some(span) = lookup(index, fixed) {
        let direction = (previous.p1 - previous.p0).dot(new.p1 - new.p0);
        if !direction.is_finite() || direction <= 0. || !candidate(span, new) {
            return Err(CadError::invalid_args("cut leaves its fixed support span"));
        }
        return Ok(None);
    }
    super::neighbour(identity::support(doc, h)?, previous, new)
}
