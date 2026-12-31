//! Block content is an instance attached to the leader. Its overrides belong
//! only to ATTDEFs directly inside that block, never to nested INSERTs.
use super::{resolve_entity_color, EmitCtx, RichBuildCtx, WalkCtx};
use acadrust::entities::{AttributeEntity, MultiLeader};
use acadrust::{EntityType, Handle};
use std::collections::HashMap;

pub(super) fn attribute_value(child: &EntityType, value: &str) -> Option<Box<EntityType>> {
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
        let values: HashMap<Handle, &str> = ml
            .block_attributes
            .iter()
            .filter_map(|a| {
                let h = a.attribute_definition_handle?;
                (!h.is_null()).then_some((h, a.text.as_str()))
            })
            .collect();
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
