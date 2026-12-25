//! Let acadrust lay out closed arrows. Rebuild only in an isolated document:
//! replacing the real anonymous block would invalidate its member handles.
use super::{CadDocument, Dimension, EntityType, Handle};
use crate::writeback::{close, near, same_geometry_payload};
use acadrust::Vector3;

fn render(source: &CadDocument, dim: &Dimension) -> Result<Vec<EntityType>, String> {
    let mut scratch = CadDocument::new();
    scratch.dim_styles = source.dim_styles.clone();
    scratch.text_styles = source.text_styles.clone();
    scratch.line_types = source.line_types.clone();
    let mut detached = dim.clone();
    detached.base_mut().block_name.clear();
    let common = &mut detached.base_mut().common;
    common.handle = Handle::NULL;
    common.owner_handle = Handle::NULL;
    common.reactors.clear();
    common.xdictionary_handle = None;
    common.raw_record = None;
    let id = scratch
        .add_entity(EntityType::Dimension(Box::new(detached)))
        .map_err(|e| e.to_string())?;
    let name = scratch
        .build_dimension_block(id)
        .map_err(|e| e.to_string())?;
    scratch
        .block_records
        .get(&name)
        .ok_or("missing generated dimension block")?
        .entity_handles
        .iter()
        .map(|&h| {
            scratch
                .get_entity(h)
                .cloned()
                .ok_or_else(|| "missing generated graphic".into())
        })
        .collect()
}

// A CAD host can measure the actual font instead of using the block
// builder's nominal width. Reconstruct that alternate *reference*, never
// snap an input vertex. The entire block still has to match the reference.
fn measured_split(
    doc: &CadDocument,
    dim: &Dimension,
    parts: &[EntityType],
    reference: &mut [EntityType],
) {
    use EntityType::{Line, MText, Point, Solid};
    let [Line(_), Line(_), Line(left), Line(right), Solid(_), Solid(arrow), MText(label), Point(_), Point(_), Point(_)] =
        reference
    else {
        return;
    };
    let Some(MText(text)) = parts.get(6) else {
        return;
    };
    let base = dim.base();
    let Some(style) = doc.dim_styles.get(&base.style_name) else {
        return;
    };
    let style = doc.dim_style_in_effect(style, &base.common.extended_data);
    let mid = label.insertion_point;
    let gap = style.dimgap * style.dimscale;
    let half = text.extents_width * 0.5 + gap;
    let start = mid - Vector3::UNIT_X * half;
    let end = mid + Vector3::UNIT_X * half;
    if style.annotative
        || style.dimtad != 0
        || style.dimtvp != 0.
        || style.dimscale <= 0.
        || gap < 0.
        || !half.is_finite()
        || text.extents_width <= 0.
        || text.rectangle_width != 0.
        || !close(text.extents_height, label.height)
        || text.rotation != 0.
        || text
            .dwg_x_direction
            .is_none_or(|v| !near(v, Vector3::UNIT_X))
        || !near(mid, (left.start + right.end) * 0.5)
        || !near(
            left.end,
            mid - Vector3::UNIT_X * (label.extents_width * 0.5 + gap),
        )
        || !near(
            right.start,
            mid + Vector3::UNIT_X * (label.extents_width * 0.5 + gap),
        )
        || left.start.x >= start.x
        || end.x >= right.end.x
        || arrow.third_corner != arrow.fourth_corner
    {
        return;
    }
    // Both bars run from the arrow base towards the label. The second
    // triangular SOLID has the opposite ordering of its two base corners.
    left.end = start;
    right.start = right.end;
    right.end = end;
    std::mem::swap(&mut arrow.first_corner, &mut arrow.second_corner);
}

pub(super) fn refresh(
    doc: &CadDocument,
    before: &Dimension,
    after: &Dimension,
    parts: &mut [EntityType],
) -> Result<(), String> {
    let mut old = render(doc, before)?;
    let new = render(doc, after)?;
    if old.len() != parts.len() || new.len() != parts.len() {
        return Err("changed closed-arrow block topology".into());
    }
    if !parts
        .iter()
        .zip(&old)
        .all(|(x, y)| same_geometry_payload(x, y))
    {
        measured_split(doc, before, parts, &mut old);
    }
    for (part, (a, b)) in parts.iter_mut().zip(old.iter().zip(new)) {
        if !same_geometry_payload(part, a) {
            return Err(format!(
                "stale closed-arrow graphic {}",
                part.common().handle
            ));
        }
        match (part, b) {
            (EntityType::Line(x), EntityType::Line(y)) => {
                x.start = y.start;
                x.end = y.end;
            }
            (EntityType::Solid(x), EntityType::Solid(y)) => {
                x.first_corner = y.first_corner;
                x.second_corner = y.second_corner;
                x.third_corner = y.third_corner;
                x.fourth_corner = y.fourth_corner;
            }
            (EntityType::Point(x), EntityType::Point(y)) => x.location = y.location,
            (EntityType::MText(x), EntityType::MText(y)) => {
                x.value = y.value;
                x.insertion_point = y.insertion_point;
                x.rotation = y.rotation;
                x.dwg_x_direction = y.dwg_x_direction;
                x.extents_height = y.extents_height;
                x.extents_width = y.extents_width;
                x.rectangle_width = y.rectangle_width;
            }
            _ => return Err("unsupported closed-arrow member change".into()),
        }
    }
    Ok(())
}
