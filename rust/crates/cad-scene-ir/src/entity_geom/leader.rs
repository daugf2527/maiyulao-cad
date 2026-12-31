//! Bind the document decoder to the kernel's multi-leader projection.

use crate::decode_ctx::DocDecodeCtx;
use acadrust::entities::MultiLeader;
pub use cad_kernel::entity_geom::leader::ExtractedMultiLeader;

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

/// At the edge of an unframed drawing the anchor alone would clip the outer half
/// of a balloon. Reuse the prepared block bounds, including their visibility filters.
pub(crate) fn block_content_bounds(
    doc: &acadrust::CadDocument,
    ml: &MultiLeader,
    blocks: &std::collections::HashMap<String, (f64, f64, f64, f64)>,
    parent: &crate::transform::Mat4,
) -> Option<[f64; 4]> {
    let (name, placement) = block_content_placement(doc, ml)?;
    let &(l, b, r, t) = blocks.get(name)?;
    let base = cad_kernel::block_base_point(doc, name);
    let world = parent
        .mul(&placement)
        .mul(&crate::transform::Mat4::translation(
            -base.x, -base.y, -base.z,
        ));
    let corners = [(l, b), (l, t), (r, t), (r, b)].map(|(x, y)| world.apply_xy(x, y).into());
    cad_kernel::geom2d::bbox_from_points(&corners)
}
