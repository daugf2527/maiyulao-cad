//! Bind the document decoder to the kernel's multi-leader projection.

use crate::decode_ctx::DocDecodeCtx;
use crate::geometry_core::{attribute_corners_2d, child_visible_with_layers, TextSource};
use acadrust::entities::{AttributeEntity, MultiLeader};
use acadrust::tables::BlockRecord;
use acadrust::{CadDocument, EntityType, Handle};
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

/// Why block content has no placement. The reason doubles as the trace reason code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockContentIssue {
    /// The content type is not a block.
    NotBlock,
    /// Neither block handle names a block definition.
    UnresolvedBlock,
    /// Group 11 (the block normal) cannot define an OCS.
    InvalidNormal,
    /// Location, rotation or scale overflow the placement.
    NonFinitePlacement,
}

impl BlockContentIssue {
    pub fn reason(self) -> &'static str {
        match self {
            Self::NotBlock => "not_block_content",
            Self::UnresolvedBlock => "unresolved_block",
            Self::InvalidNormal => "invalid_block_normal",
            Self::NonFinitePlacement => "nonfinite_projection",
        }
    }
}

/// Block definitions by handle. Content blocks are named only by handle, and a drawing
/// can hold thousands of (often anonymous) blocks, so a walk that measures many leaders
/// resolves them through one index instead of scanning every record per leader.
pub struct BlockHandles<'a>(HashMap<Handle, &'a BlockRecord>);

impl<'a> BlockHandles<'a> {
    pub fn new(doc: &'a CadDocument) -> Self {
        let mut map = HashMap::new();
        for br in doc.block_records.iter().filter(|br| !br.is_layout()) {
            // The first record with a handle wins, as a scan would find it.
            map.entry(br.handle).or_insert(br);
        }
        Self(map)
    }

    pub fn get(&self, handle: Handle) -> Option<&'a BlockRecord> {
        self.0.get(&handle).copied()
    }
}

/// Placement of the leader's content block, before subtracting its definition base point.
/// Group 15 is the WCS anchor. Group 47 can still be identity, or hold a stale translation.
pub fn block_content_placement<'a>(
    doc: &'a CadDocument,
    ml: &MultiLeader,
) -> Result<(&'a str, crate::transform::Mat4), BlockContentIssue> {
    placement_with(ml, |handle| {
        doc.block_records
            .iter()
            .find(|br| br.handle == handle && !br.is_layout())
    })
}

/// [`block_content_placement`] through a prebuilt index, for walks over many leaders.
pub fn block_content_placement_in<'a>(
    blocks: &BlockHandles<'a>,
    ml: &MultiLeader,
) -> Result<(&'a str, crate::transform::Mat4), BlockContentIssue> {
    placement_with(ml, |handle| blocks.get(handle))
}

fn placement_with<'a>(
    ml: &MultiLeader,
    record: impl FnOnce(Handle) -> Option<&'a BlockRecord>,
) -> Result<(&'a str, crate::transform::Mat4), BlockContentIssue> {
    use crate::transform::Mat4;

    if !matches!(
        ml.content_type,
        acadrust::entities::LeaderContentType::Block
    ) {
        return Err(BlockContentIssue::NotBlock);
    }
    let content = &ml.context;
    let record = content
        .block_content_handle
        .filter(|h| !h.is_null())
        .or(ml.block_content_handle)
        .filter(|h| !h.is_null())
        .and_then(record)
        .ok_or(BlockContentIssue::UnresolvedBlock)?;
    if !cad_kernel::transform::ocs_normal_is_defined(&content.block_content_normal) {
        return Err(BlockContentIssue::InvalidNormal);
    }
    let p = content.block_content_location;
    let s = content.block_content_scale;
    let mat = Mat4::translation(p.x, p.y, p.z)
        .mul(&Mat4::from_ocs_arbitrary_axis(content.block_content_normal))
        .mul(&Mat4::rotation_z(content.block_rotation))
        .mul(&Mat4::scale(s.x, s.y, s.z));
    if mat.0.iter().all(|v| v.is_finite()) {
        Ok((record.name.as_str(), mat))
    } else {
        Err(BlockContentIssue::NonFinitePlacement)
    }
}

/// A MULTILEADER whose content block resolves, with that block's name and placement:
/// the leaders that frame like an INSERT of their block.
pub fn placed_block_leader<'a, 'e>(
    doc: &'a CadDocument,
    e: &'e EntityType,
) -> Option<(&'e MultiLeader, (&'a str, crate::transform::Mat4))> {
    let EntityType::MultiLeader(ml) = e else {
        return None;
    };
    let ml: &'e MultiLeader = ml;
    let content = block_content_placement(doc, ml).ok()?;
    Some((ml, content))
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
///
/// `content` is the leader's resolved content block (name and placement), looked up once
/// by the caller; `None` means it does not resolve, so the anchor stands in for it.
/// `block_box` gives the content block's geometry bounds in definition coordinates,
/// the same box an INSERT of that block reads, so a leader framed at the top level and
/// one nested in an INSERT measure the same block. `layer_states` carries viewport
/// overrides for the instance values, as the render walk applies them.
pub(crate) fn multileader_bounds(
    source: TextSource<'_>,
    ml: &MultiLeader,
    content: Option<(&str, crate::transform::Mat4)>,
    block_box: impl FnOnce(&str) -> Option<(f64, f64, f64, f64)>,
    layer_states: Option<&HashMap<String, crate::LayerState>>,
    parent: &crate::transform::Mat4,
    apply: impl Fn(f64, f64) -> (f64, f64),
) -> Option<[f64; 4]> {
    let ex = extract_multileader(ml, source.decode, 1.0, apply);
    let Some(content) = content else {
        return ex.map(|ex| ex.bbox);
    };
    let lines = ex.as_ref().and_then(leader_bounds);
    match (lines, block_content_bounds(source, ml, content, block_box, layer_states, parent)) {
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
fn block_content_bounds(
    source: TextSource<'_>,
    ml: &MultiLeader,
    (name, placement): (&str, crate::transform::Mat4),
    block_box: impl FnOnce(&str) -> Option<(f64, f64, f64, f64)>,
    layer_states: Option<&HashMap<String, crate::LayerState>>,
    parent: &crate::transform::Mat4,
) -> Option<[f64; 4]> {
    let doc = source.doc;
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
    let mut bbox = block_box(name).and_then(|(l, b, r, t)| bounds([(l, b), (l, t), (r, t), (r, b)]));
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
        // the same one the render path applies to the instantiated value. Layer 0 follows
        // the leader, which the caller has already found visible; any other layer reads
        // the same viewport-aware states as the INSERT attributes beside it.
        if !cad_kernel::attrib_display_visible(att, doc.header.attribute_visibility)
            || !child_visible_with_layers(doc, &att.common, layer_states)
        {
            continue;
        }
        if let Some(bb) = attribute_corners_2d(att, source).and_then(bounds) {
            bbox = Some(bbox.map_or(bb, |b| cad_kernel::geom2d::union_box(b, bb)));
        }
    }
    bbox
}
