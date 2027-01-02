//! Bind the document decoder to the kernel's multi-leader projection.

use crate::decode_ctx::DocDecodeCtx;
use crate::geometry_core::{attribute_corners_2d, block_child_shown, TextSource};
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

/// Why block content has no placement. The reason doubles as the trace reason code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockContentIssue {
    /// The content type is not a block.
    NotBlock,
    /// Neither block handle names a block definition.
    UnresolvedBlock,
    /// Group 11 (the block normal) cannot define an OCS.
    InvalidNormal,
    /// Group 47 (the block transformation matrix) contradicts the scale, rotation or
    /// normal of groups 11/16/46, or shears the block.
    UnsupportedBlockTransform,
    /// Location, rotation, scale or transform matrix overflow or contain non-finite values.
    NonFinitePlacement,
}

impl BlockContentIssue {
    pub fn reason(self) -> &'static str {
        match self {
            Self::NotBlock => "not_block_content",
            Self::UnresolvedBlock => "unresolved_block",
            Self::InvalidNormal => "invalid_block_normal",
            Self::UnsupportedBlockTransform => "unsupported_block_transform",
            Self::NonFinitePlacement => "nonfinite_projection",
        }
    }
}

fn matrix_approx_eq(a: &[f64; 16], b: &[f64; 16]) -> bool {
    a.iter().zip(b).all(|(&x, &y)| {
        x.is_finite()
            && y.is_finite()
            && (x - y).abs() <= 64.0 * f64::EPSILON * 1.0_f64.max(x.abs()).max(y.abs())
    })
}

/// The same row-major matrix with its translation column cleared.
fn without_translation(m: &[f64; 16]) -> [f64; 16] {
    let mut m = *m;
    for i in [3, 7, 11] {
        m[i] = 0.0;
    }
    m
}

/// Group 47 agrees with the placement when it is unset (all-zero), or when its linear part
/// (scale, rotation, normal) is the identity or equals the one composed from groups
/// 11/16/46. Its translation is never compared: AutoCAD leaves it stale after the content
/// moves (#1822), while group 15 always holds the current location, so group 15 wins. A
/// block base point only shifts the translation too, so matrices with or without `-base`
/// are both accepted, and an identity linear part passes with any translation, exactly as
/// the bare identity does.
///
/// The storage order is read from where the translation sits, and only that one reading
/// is compared: a column-major matrix (the transpose) carries it in `tm[12..15]`, which a
/// row-major affine matrix keeps zero. With nothing there the matrix is row-major, so a
/// transposed linear part (the reverse rotation) is rejected whatever its translation.
///
/// When the translation is zero in both slots (content stored at the WCS origin) the
/// storage order cannot be told apart, and the matrix is read row-major. A column-major
/// matrix with a non-zero rotation and exactly zero translation therefore reads as the
/// reverse rotation and is rejected (`UnsupportedBlockTransform`, a block skip). Before
/// #1822 it passed through the transposed comparison; it is refused on purpose, since
/// accepting it would also accept a row-major matrix carrying the reverse rotation, and
/// the two are bit-identical. The case is pinned by `transposed_linear_at_origin` in
/// `multileader_block_placement_validates_group_47_matrix`.
fn block_transform_matches_or_unset(tm: &[f64; 16], composed: &[f64; 16]) -> bool {
    if tm.iter().all(|&v| v == 0.0) {
        return true;
    }
    // An absolute bound (about 1.4e-14) that does not grow with the coordinates: the same
    // floor `matrix_approx_eq` uses against 0. It only picks the storage order, and a wrong
    // pick fails closed: noise in `tm[12..15]` of a row-major matrix moves its translation
    // (`tm[3]/[7]/[11]`) into the bottom row, where a non-zero value matches neither
    // comparison, so the leader is refused rather than silently misplaced. The caller has
    // already refused non-finite entries.
    let column_major = tm[12..15].iter().any(|&v| v.abs() > 64.0 * f64::EPSILON);
    let row_major: [f64; 16] = if column_major {
        std::array::from_fn(|i| tm[(i % 4) * 4 + i / 4])
    } else {
        *tm
    };
    // A bottom row still non-zero here means both translation slots were set: no affine
    // reading exists, and both comparisons fail on those entries.
    let linear = without_translation(&row_major);
    matrix_approx_eq(&linear, &crate::transform::Mat4::IDENTITY.0)
        || matrix_approx_eq(&linear, &without_translation(composed))
}

/// Placement of the leader's content block, before subtracting its definition base point.
/// Groups 11/15/16/46 place the block. Group 47 is only checked for contradictions: a
/// matrix whose scale, rotation or normal disagrees with them, or that shears, fails
/// loudly with `UnsupportedBlockTransform`; a stale translation alone does not.
pub fn block_content_placement<'a>(
    doc: &'a acadrust::CadDocument,
    ml: &MultiLeader,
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
        .and_then(|handle| {
            doc.block_records
                .iter()
                .find(|br| br.handle == handle && !br.is_layout())
        })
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
    if !mat.0.iter().all(|v| v.is_finite()) || !content.transform_matrix.iter().all(|v| v.is_finite()) {
        return Err(BlockContentIssue::NonFinitePlacement);
    }
    if !block_transform_matches_or_unset(&content.transform_matrix, &mat.0) {
        return Err(BlockContentIssue::UnsupportedBlockTransform);
    }
    Ok((record.name.as_str(), mat))
}

/// A MULTILEADER whose content block resolves, with that block's name: the leaders
/// that frame like an INSERT of their block.
pub fn placed_block_leader<'a, 'e>(
    doc: &'a acadrust::CadDocument,
    e: &'e EntityType,
) -> Option<(&'e MultiLeader, &'a str)> {
    let EntityType::MultiLeader(ml) = e else {
        return None;
    };
    let ml: &'e MultiLeader = ml;
    let (name, _) = block_content_placement(doc, ml).ok()?;
    Some((ml, name))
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
    Some(Box::new(EntityType::AttributeEntity(Box::new(att))))
}

/// Frame of a MULTILEADER: its leader lines and landings, plus its content.
/// The kernel box always holds the content anchor (group 15). For block content
/// that is only where the block's base point lands, which need not lie on any
/// drawn geometry, so once the block resolves its own bounds replace the anchor,
/// as an INSERT's extents leave out its insertion point. An unresolved block keeps
/// the anchor as its stand-in.
///
/// `block_box` gives the content block's geometry bounds in definition coordinates,
/// the same box an INSERT of that block reads, so a leader framed at the top level and
/// one nested in an INSERT measure the same block. `layer_states` carries viewport
/// overrides for the instance values, as the render walk applies them.
pub(crate) fn multileader_bounds(
    source: TextSource<'_>,
    ml: &MultiLeader,
    block_box: impl FnOnce(&str) -> Option<(f64, f64, f64, f64)>,
    layer_states: Option<&HashMap<String, crate::LayerState>>,
    parent: &crate::transform::Mat4,
    apply: impl Fn(f64, f64) -> (f64, f64),
) -> Option<[f64; 4]> {
    let ex = extract_multileader(ml, source.decode, 1.0, apply);
    if block_content_placement(source.doc, ml).is_err() {
        return ex.map(|ex| ex.bbox);
    }
    let lines = ex.as_ref().and_then(leader_bounds);
    match (lines, block_content_bounds(source, ml, block_box, layer_states, parent)) {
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
    block_box: impl FnOnce(&str) -> Option<(f64, f64, f64, f64)>,
    layer_states: Option<&HashMap<String, crate::LayerState>>,
    parent: &crate::transform::Mat4,
) -> Option<[f64; 4]> {
    let doc = source.doc;
    let (name, placement) = block_content_placement(doc, ml).ok()?;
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
            || block_child_shown(doc, &att.common, false, layer_states, false).is_none()
        {
            continue;
        }
        if let Some(bb) = attribute_corners_2d(att, source).and_then(bounds) {
            bbox = Some(bbox.map_or(bb, |b| cad_kernel::geom2d::union_box(b, bb)));
        }
    }
    bbox
}
