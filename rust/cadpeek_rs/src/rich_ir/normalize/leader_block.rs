//! Block content is an instance attached to the leader. Its overrides belong
//! only to ATTDEFs directly inside that block, never to nested INSERTs.
use super::{resolve_entity_color, EmitCtx, RichBuildCtx, WalkCtx};
pub(super) use crate::entity_geom::leader::block_attribute_value as attribute_value;
use acadrust::entities::MultiLeader;

impl RichBuildCtx<'_> {
    pub(super) fn emit_leader_block(
        &mut self,
        ml: &MultiLeader,
        ctx: &EmitCtx<'_>,
        stack: &mut Vec<String>,
    ) {
        let Some((name, placement)) =
            crate::entity_geom::leader::block_content_placement(self.doc, ml)
        else {
            return self.skip_entity(ctx.e, "unresolved_block");
        };
        let world = ctx.world.mul(&placement);
        if !world.0.iter().all(|v| v.is_finite()) {
            return self.skip_entity(ctx.e, "nonfinite_projection");
        }
        let values = crate::entity_geom::leader::block_attribute_values(ml);
        let parent_color = resolve_entity_color(
            ml.context.block_content_color,
            &ctx.eff_layer_lower,
            &self.layer_states,
            ctx.eff_color,
        );
        let prev_alpha = std::mem::replace(&mut self.parent_alpha, ctx.alpha_u8);
        self.visit_block_with_values(
            name,
            WalkCtx {
                mat: &world,
                parent_color,
                parent_lt: &ctx.lt_name,
                parent_layer: ctx.eff_layer,
                clip_id: ctx.clip_id,
                depth: ctx.depth,
            },
            stack,
            &values,
        );
        self.parent_alpha = prev_alpha;
    }
}
