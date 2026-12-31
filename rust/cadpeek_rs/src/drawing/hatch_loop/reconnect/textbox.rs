//! A TEXT clipping loop stores its own outline. It is not a list of LINE
//! supports and must never be regenerated from a font's approximate metrics.
use super::{invalid, BoundaryPath, CadDocument, CadError, EntityType, Flags, Handle, Plan};
use crate::drawing::hatch_loop::lines;
use geo::{
    line_intersection::{line_intersection, LineIntersection},
    Contains, Polygon, Relate,
};

pub(super) fn marked(path: &BoundaryPath) -> bool {
    path.flags.bits() & Flags::TEXTBOX.bits() != 0
}

pub(super) fn validate(
    doc: &CadDocument,
    id: Handle,
    path: &BoundaryPath,
) -> Result<Handle, CadError> {
    let &[source] = path.boundary_handles.as_slice() else {
        return Err(invalid("expected one HATCH textbox source"));
    };
    let Some(EntityType::Text(text)) = doc.get_entity(source) else {
        return Err(invalid("expected a TEXT source for HATCH textbox"));
    };
    let flags = Flags::from_bits(path.flags.bits() & !Flags::TEXTBOX.bits());
    let vertices = lines::vertices(path)?;
    if flags.bits() & !(Flags::POLYLINE.bits() | Flags::EXTERNAL.bits() | Flags::OUTERMOST.bits())
        != 0
        || flags.is_polyline() != path.is_polyline()
        || vertices.len() != 4
        || text.common.reactors.iter().filter(|&&r| r == id).count() != 1
    {
        return Err(invalid("invalid stationary HATCH textbox"));
    }
    let outline = lines::polygon(&vertices)?;
    let p = text.insertion_point;
    if !outline.contains(&geo::Point::new(p.x, p.y)) {
        return Err(invalid("TEXT origin outside HATCH textbox"));
    }
    Ok(source)
}

// A box can straddle a strip of hatch. Permit only proper crossings on the
// same pairs of edges. A changed side, tangency or coincident edge is unsafe.
pub(super) fn check(plan: &Plan, outline: &Polygon) -> Result<(), CadError> {
    if plan.before.relate(outline) != plan.after.relate(outline) {
        return Err(invalid("changed HATCH textbox topology"));
    }
    for (a, b) in plan
        .before
        .exterior()
        .lines()
        .zip(plan.after.exterior().lines())
    {
        for edge in outline.exterior().lines() {
            match (line_intersection(a, edge), line_intersection(b, edge)) {
                (None, None)
                | (
                    Some(LineIntersection::SinglePoint {
                        is_proper: true, ..
                    }),
                    Some(LineIntersection::SinglePoint {
                        is_proper: true, ..
                    }),
                ) => {}
                _ => return Err(invalid("changed or ambiguous HATCH textbox crossing")),
            }
        }
    }
    Ok(())
}
