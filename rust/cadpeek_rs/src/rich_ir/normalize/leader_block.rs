//! Block content is an instance attached to the leader. Its overrides belong
//! only to ATTDEFs directly inside that block, never to nested INSERTs.
use super::{resolve_entity_color, EmitCtx, RichBuildCtx, WalkCtx};
pub(super) use crate::entity_geom::leader::block_attribute_value as attribute_value;
use crate::entity_geom::leader::BlockContentIssue;
use acadrust::entities::{LeaderContentType, MultiLeader};

impl RichBuildCtx<'_> {
    /// Draws the content block. MTEXT and no-content leaders have none, so they
    /// return here without a trace. When a block cannot be placed, only the block is
    /// left out: the leader lines are still drawn, so this is a block skip, never an
    /// entity skip.
    pub(super) fn emit_leader_block(
        &mut self,
        ml: &MultiLeader,
        ctx: &EmitCtx<'_>,
        stack: &mut Vec<String>,
    ) {
        if !matches!(ml.content_type, LeaderContentType::Block) {
            return;
        }
        let placed = crate::entity_geom::leader::block_content_placement(self.doc, ml)
            .map(|(name, placement)| (name, ctx.world.mul(&placement)))
            .and_then(|(name, world)| {
                if world.0.iter().all(|v| v.is_finite()) {
                    Ok((name, world))
                } else {
                    Err(BlockContentIssue::NonFinitePlacement)
                }
            });
        let (name, world) = match placed {
            Ok(placed) => placed,
            Err(issue) => {
                crate::cad_trace!("render.block_skip", "path"=>self.trace_path,
                    "handle"=>format!("{:X}", ctx.e.common().handle.value()),
                    "reason"=>issue.reason());
                return;
            }
        };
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
