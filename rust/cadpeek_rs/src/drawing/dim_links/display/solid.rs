//! Let acadrust lay out closed arrows. Rebuild only in an isolated document:
//! replacing the real anonymous block would invalidate its member handles.
use super::{CadDocument, Dimension, EntityType, Handle};
use crate::writeback::same_geometry_payload;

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

pub(super) fn refresh(
    doc: &CadDocument,
    before: &Dimension,
    after: &Dimension,
    parts: &mut [EntityType],
) -> Result<(), String> {
    let old = render(doc, before)?;
    let new = render(doc, after)?;
    if old.len() != parts.len() || new.len() != parts.len() {
        return Err("changed closed-arrow block topology".into());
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
