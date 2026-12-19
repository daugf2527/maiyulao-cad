//! Thin adapter forwarding canonical `MULTILEADER` geometry extraction to
//! `cad_kernel::entity_geom::leader` while binding `DocDecodeCtx::strip_mtext`
//! and preserving `crate::scene_ir::MultiLeaderGeometry` compatibility.

use crate::decode_ctx::DocDecodeCtx;
use crate::scene_ir::{MultiLeaderArrowhead, MultiLeaderGeometry, MultiLeaderRootGeometry};
use acadrust::entities::MultiLeader;

/// Canonical projected representation of a `MULTILEADER` in the caller's target 2D plane.
#[derive(Debug, Clone)]
pub(crate) struct ExtractedMultiLeader {
    pub text: String,
    pub has_text: bool,
    pub text_height: f64,
    pub points: Vec<[f64; 2]>,
    pub bbox: [f64; 4],
    pub total_length: f64,
    pub geom: MultiLeaderGeometry,
}

fn into_scene_multileader_geom(
    g: cad_kernel::entity_geom::leader::MultiLeaderGeometry,
) -> MultiLeaderGeometry {
    MultiLeaderGeometry {
        content_type: g.content_type,
        leaders: g.leaders,
        roots: g
            .roots
            .into_iter()
            .map(|r| MultiLeaderRootGeometry {
                leader_index: r.leader_index,
                connection_point: r.connection_point,
                landing_end: r.landing_end,
                landing_distance: r.landing_distance,
                lines: r.lines,
            })
            .collect(),
        arrowheads: g
            .arrowheads
            .into_iter()
            .map(|a| MultiLeaderArrowhead {
                tip: a.tip,
                direction: a.direction,
                size: a.size,
            })
            .collect(),
        content_at: g.content_at,
        attachment_point: g.attachment_point,
        text_height: g.text_height,
        arrowhead_size: g.arrowhead_size,
    }
}

/// Extract canonical 2D geometry, bounding box, arrowheads, landings, and content anchor
/// for a `MultiLeader` entity under an arbitrary planar projection `apply(x, y) -> (wx, wy)`.
pub(crate) fn extract_multileader(
    ml: &MultiLeader,
    decode_ctx: &DocDecodeCtx,
    mat_scale: f64,
    apply: impl Fn(f64, f64) -> (f64, f64),
) -> Option<ExtractedMultiLeader> {
    let ex = cad_kernel::entity_geom::leader::extract_multileader_with_decoder(
        ml,
        mat_scale,
        |raw| decode_ctx.strip_mtext(raw, ""),
        apply,
    )?;
    Some(ExtractedMultiLeader {
        text: ex.text,
        has_text: ex.has_text,
        text_height: ex.text_height,
        points: ex.points,
        bbox: ex.bbox,
        total_length: ex.total_length,
        geom: into_scene_multileader_geom(ex.geom),
    })
}
