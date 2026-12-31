//! Bind the document decoder to the kernel's multi-leader projection.

use crate::decode_ctx::DocDecodeCtx;
use crate::geometry_core::{attribute_corners_2d, TextSource};
use acadrust::entities::{AttributeEntity, MultiLeader};
use acadrust::{EntityType, Handle};
pub use cad_kernel::entity_geom::leader::ExtractedMultiLeader;
use std::collections::HashMap;

/// Extract canonical 2D geometry, bounding box, arrowheads, landings, and content anchor
/// for a `MultiLeader` entity under an arbitrary planar projection `apply(x, y) -> (wx, wy)`.
pub fn extract_multileader(
    ml: &MultiLeader,
    decode_ctx: &DocDecodeCtx,
    mat_scale: f64,
    apply: impl Fn(f64, f64) -> (f64, f64),
) -> Option<ExtractedMultiLeader> {
    cad_kernel::entity_geom::leader::extract_multileader_with_decoder(
        ml,
        mat_scale,
        |raw| decode_ctx.strip_mtext(raw, ""),
        apply,
    )
}

/// Placement of the leader's content block, before subtracting its definition base point.
/// Group 15 is the WCS anchor. Group 47 can still be identity, or hold a stale translation.
pub fn block_content_placement<'a>(
    doc: &'a acadrust::CadDocument,
    ml: &MultiLeader,
) -> Option<(&'a str, crate::transform::Mat4)> {
    use crate::transform::Mat4;

    if !matches!(
        ml.content_type,
        acadrust::entities::LeaderContentType::Block
    ) {
        return None;
    }
    let content = &ml.context;
    let handle = content
        .block_content_handle
        .filter(|h| !h.is_null())
        .or(ml.block_content_handle)
        .filter(|h| !h.is_null())?;
    let record = doc
        .block_records
        .iter()
        .find(|br| br.handle == handle && !br.is_layout())?;
    if !cad_kernel::transform::ocs_normal_is_defined(&content.block_content_normal) {
        return None;
    }
    let p = content.block_content_location;
    let s = content.block_content_scale;
    let mat = Mat4::translation(p.x, p.y, p.z)
        .mul(&Mat4::from_ocs_arbitrary_axis(content.block_content_normal))
        .mul(&Mat4::rotation_z(content.block_rotation))
        .mul(&Mat4::scale(s.x, s.y, s.z));
    mat.0
        .iter()
        .all(|v| v.is_finite())
        .then_some((record.name.as_str(), mat))
}

/// Resolve instance values the same way for framing and rendering. The last
/// override for each definition wins.
pub fn block_attribute_values(ml: &MultiLeader) -> HashMap<Handle, &str> {
    ml.block_attributes
        .iter()
        .filter_map(|a| {
            let h = a.attribute_definition_handle?;
            (!h.is_null()).then_some((h, a.text.as_str()))
        })
        .collect()
}

/// Instantiate only direct, nonconstant ATTDEFs of the content block.
pub fn block_attribute_value(child: &EntityType, value: &str) -> Option<Box<EntityType>> {
    let EntityType::AttributeDefinition(def) = child else {
        return None;
    };
    if def.flags.constant {
        return None;
    }
    let mut att = AttributeEntity::from_definition(def, Some(value.to_owned()));
    att.common = def.common.clone();
    Some(Box::new(EntityType::AttributeEntity(att)))
}

/// Frame of a MULTILEADER: its leader lines and landings, plus its content.
/// The kernel box always holds the content anchor (group 15). For block content
/// that is only where the block's base point lands, which need not lie on any
/// drawn geometry, so once the block resolves its own bounds replace the anchor,
/// as an INSERT's extents leave out its insertion point. An unresolved block keeps
/// the anchor as its stand-in.
pub(crate) fn multileader_bounds(
    source: TextSource<'_>,
    ml: &MultiLeader,
    blocks: &HashMap<String, (f64, f64, f64, f64)>,
    parent: &crate::transform::Mat4,
    apply: impl Fn(f64, f64) -> (f64, f64),
) -> Option<[f64; 4]> {
    let ex = extract_multileader(ml, source.decode, 1.0, apply);
    if block_content_placement(source.doc, ml).is_none() {
        return ex.map(|ex| ex.bbox);
    }
    let lines = ex.as_ref().and_then(leader_bounds);
    match (lines, block_content_bounds(source, ml, blocks, parent)) {
        (Some(a), Some(b)) => Some(cad_kernel::geom2d::union_box(a, b)),
        (a, b) => a.or(b),
    }
}

/// Leader lines and landings alone. With neither, the kernel's only point is the anchor.
fn leader_bounds(ex: &ExtractedMultiLeader) -> Option<[f64; 4]> {
    let anchor_only = ex.geom.leaders.is_empty()
        && matches!(ex.points[..], [p] if Some(p) == ex.geom.content_at);
    if anchor_only {
        return None;
    }
    cad_kernel::geom2d::bbox_from_points(&ex.points)
}

/// A value can extend beyond the balloon. A block made of only attribute
/// definitions may not have a cached geometry box at all.
pub(crate) fn block_content_bounds(
    source: TextSource<'_>,
    ml: &MultiLeader,
    blocks: &HashMap<String, (f64, f64, f64, f64)>,
    parent: &crate::transform::Mat4,
) -> Option<[f64; 4]> {
    let doc = source.doc;
    let (name, placement) = block_content_placement(doc, ml)?;
    let base = cad_kernel::block_base_point(doc, name);
    let world = parent
        .mul(&placement)
        .mul(&crate::transform::Mat4::translation(
            -base.x, -base.y, -base.z,
        ));
    let bounds = |pts: [(f64, f64); 4]| {
        let corners = pts.map(|(x, y)| world.apply_xy(x, y).into());
        cad_kernel::geom2d::bbox_from_points(&corners)
    };
    let mut bbox = blocks
        .get(name)
        .and_then(|&(l, b, r, t)| bounds([(l, b), (l, t), (r, t), (r, b)]));
    if ml.block_attributes.is_empty() {
        return bbox;
    }
    let Some(record) = cad_kernel::resolve_block_record(doc, name) else {
        return bbox;
    };
    let mut values = block_attribute_values(ml);
    for &h in &record.entity_handles {
        if values.is_empty() {
            break;
        }
        let Some(value) = values.remove(&h) else {
            continue;
        };
        let Some(entity) = doc
            .get_entity(h)
            .and_then(|e| block_attribute_value(e, value))
        else {
            continue;
        };
        let EntityType::AttributeEntity(att) = entity.as_ref() else {
            continue;
        };
        // Measurement ignores attribute flags (#1482), so apply the display policy here,
        // the same one the render path applies to the instantiated value.
        let layer = cad_kernel::effective_child_layer(&att.common.layer, &ml.common.layer, 1);
        if !cad_kernel::attrib_display_visible(att, doc.header.attribute_visibility)
            || doc
                .layers
                .get(layer)
                .is_some_and(|l| l.is_off() || l.is_frozen() || !l.is_visible())
        {
            continue;
        }
        if let Some(bb) = attribute_corners_2d(att, source).and_then(bounds) {
            bbox = Some(bbox.map_or(bb, |b| cad_kernel::geom2d::union_box(b, bb)));
        }
    }
    bbox
}
