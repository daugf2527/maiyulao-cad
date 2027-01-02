//! Run one operation, on one object or on each member of a group.
use super::{handle, hex, take_id, Batch};
use crate::{
    drawing::{
        derive, layout_space,
        lineage::Op,
        snap,
        transforms::{Change, Operation, Outcome},
    },
    CadError,
};
use acadrust::{CadDocument, Handle};
use serde_json::{json, Value};
use std::collections::HashSet;

/// What the operations of one request share.
pub(super) struct OpContext<'a> {
    /// Position of the operation in the request, after the entities before it.
    pub index: usize,
    pub editing: bool,
    /// The request is one operation, which a detach needs.
    pub single_edit: bool,
    pub seen: &'a mut HashSet<Handle>,
}

/// Dimension references to earlier operations share the input index space
/// with entities. Keep the operation's local index for reporting failures.
pub(super) fn rebase_operation_refs(raw: &mut Value, base: usize) -> Result<(), CadError> {
    let Some(obj) = raw.as_object_mut() else { return Ok(()) };
    for (op_key, idx_key) in [
        ("continue_from_op", "continue_from"),
        ("baseline_from_op", "baseline_from"),
    ] {
        let Some(v) = obj.remove(op_key) else { continue };
        if obj.contains_key(idx_key) {
            return Err(CadError::invalid_args(format!("use {idx_key} or {op_key}, not both")));
        }
        let index = v.as_u64().ok_or_else(|| {
            CadError::invalid_args(format!("{op_key} must be an earlier operation index"))
        })?;
        let index = usize::try_from(index)
            .map_err(|_| CadError::invalid_args(format!("invalid {op_key} index")))?;
        obj.insert(idx_key.into(), json!(base.saturating_add(index)));
    }
    Ok(())
}

impl Batch {
    /// Run one operation. An operation whose `ref` names a group, such as a center mark,
    /// runs once on each member.
    pub(super) fn apply_op(
        &mut self,
        doc: &mut CadDocument,
        mut raw: Value,
        ctx: &mut OpContext<'_>,
    ) -> Result<Value, CadError> {
        let OpContext { index, editing, single_edit, .. } = *ctx;
        if editing
            && raw
                .get("id")
                .and_then(Value::as_str)
                .and_then(|s| handle(s).ok())
                .is_some_and(|h| doc.get_entity(h).is_some())
        {
            return Err("id shadows an existing handle".into());
        }
        self.expand_group_lists(&mut raw);
        let group = match raw.get("ref").and_then(Value::as_str) {
            Some(key) if raw["op"] != "add" => self.group_len(key).map(|n| (key.to_owned(), n)),
            _ => None,
        };
        if let Some((key, count)) = group {
            return self.apply_to_group(doc, raw, (key.as_str(), count), ctx);
        }
        self.space = layout_space::of_operation(doc, self, &mut raw, editing)?;
        if raw["op"] == "add" {
            raw.as_object_mut().ok_or("expected object")?.remove("op");
            let id = raw.get("id").cloned();
            let before = self.created.len();
            let h = self.add(doc, raw, index)?;
            let added: Vec<(Handle, Option<String>)> =
                self.created[before..].iter().map(|c| (c.3, c.2.clone())).collect();
            for (output, _) in &added {
                self.record_lineage(Op::Add, &[], &[*output]);
            }
            let mut receipt = json!({"op":"add","handle_hex":hex(h),"id":id});
            // A center mark is several lines: report every handle, and the name of each.
            if added.len() > 1 {
                receipt["handles"] = Value::Array(added.iter().map(|(h, _)| json!(hex(*h))).collect());
                if receipt["id"].is_string() {
                    receipt["ids"] = Value::Array(added.iter().map(|(_, name)| json!(name)).collect());
                }
            }
            return Ok(receipt);
        }
        if raw["op"] == "draw_order" {
            return Ok(crate::drawing::draw_order::apply(doc, self, raw)?);
        }
        crate::drawing::field_aliases::normalize(&mut raw);
        let id = take_id(&mut raw)?;
        let snaps = snap::points(doc, self, &mut raw)?;
        self.resolve_handle(&mut raw)?;
        let (mut change, outputs, existing) =
            if matches!(raw["on_association"].as_str(), Some("rebind" | "reconnect" | "repair" | "merge_hatches")) {
                let result = crate::drawing::relink::adjust(doc, self, raw, single_edit)?;
                for &h in &self.reconnected {
                    *self.touch_counts.entry(h).or_insert(0) += 1;
                }
                result
            } else if matches!(raw["op"].as_str(), Some("bind_parameter" | "set_parameter")) {
                let before_mod = self.modified.clone();
                let (receipt, h) = crate::drawing::parameters::apply(doc, self, raw)?;
                self.record_non_similarity_touches(&before_mod, &[h]);
                (receipt, vec![h], 1)
            } else if matches!(raw["op"].as_str(), Some("rename_block" | "blockify")) {
                crate::drawing::block_ops::apply(doc, self, raw)?
            } else if raw["op"].as_str() == Some("stretch") {
                crate::drawing::stretch::apply(doc, self, raw)?
            } else if raw["op"].as_str() == Some("explode") {
                crate::drawing::explode::apply(doc, self, raw)?
            } else if matches!(
                raw["op"].as_str(),
                Some(
                    "set"
                        | "stretch_rect_edge"
                        | "offset"
                        | "trim"
                        | "extend"
                        | "join"
                        | "break"
                        | "fillet"
                        | "chamfer"
                        | "mirror"
                        | "array"
                )
            ) {
                let before_mod = self.modified.clone();
                let done = derive::apply(doc, self, raw, single_edit)?;
                // A linked hatch has to follow a move, but not a new color or layer.
                if !done.appearance_only {
                    self.record_non_similarity_touches(&before_mod, &done.handles);
                }
                (done.receipt, done.handles, done.existing)
            } else {
                self.apply_transform_op(doc, raw, ctx)?
            };
        if let Some(id) = &id {
            if outputs.is_empty() {
                return Err("cannot name a deleted object".into());
            }
            for (n, h) in outputs.iter().enumerate() {
                let name = if outputs.len() == 1 {
                    id.clone()
                } else {
                    format!("{id}.{n}")
                };
                self.bind(&name, *h)?;
            }
            change["id"] = json!(id);
        }
        // Retained handles come first. Never report an in-place edit as a creation.
        for (n, &h) in outputs.iter().enumerate().skip(existing) {
            let kind = doc
                .get_entity(h)
                .ok_or("missing command result")?
                .as_entity()
                .entity_type()
                .to_ascii_lowercase();
            let name = id.as_ref().map(|s| {
                if outputs.len() == 1 {
                    s.clone()
                } else {
                    format!("{s}.{n}")
                }
            });
            self.created.push((index, kind, name, h));
        }
        if !snaps.is_empty() {
            change["snaps"] = Value::Array(snaps)
        }
        Ok(change)
    }

    /// Run `raw` on each member of the group `key`. `id` then names the result of member N
    /// `id.N`, and names them all when each member gave one object.
    fn apply_to_group(
        &mut self,
        doc: &mut CadDocument,
        mut raw: Value,
        (key, count): (&str, usize),
        ctx: &mut OpContext<'_>,
    ) -> Result<Value, CadError> {
        let id = take_id(&mut raw).map_err(CadError::invalid_args)?;
        if let Some(id) = &id {
            if self.aliases.contains_key(id) || self.groups.contains_key(id) {
                return Err(CadError::invalid_args(format!("invalid or duplicate id {id}")));
            }
        }
        let mut parts = Vec::with_capacity(count);
        for n in 0..count {
            let mut part = raw.clone();
            part["ref"] = json!(format!("{key}.{n}"));
            if let Some(id) = &id {
                part["id"] = json!(format!("{id}.{n}"));
            }
            // These are several operations, so a detach, which needs a single one, is refused.
            let mut member = OpContext { single_edit: false, seen: &mut *ctx.seen, ..*ctx };
            let change = self
                .apply_op(doc, part, &mut member)
                .map_err(|e| CadError::invalid_args(e.message()))?;
            parts.push(change);
        }
        let mut change = json!({"op": raw["op"].clone(), "ref": key, "parts": parts});
        if let Some(id) = id {
            let members: Option<Vec<Handle>> =
                (0..count).map(|n| self.aliases.get(&format!("{id}.{n}")).copied()).collect();
            if let Some(members) = members {
                self.groups.insert(id.clone(), members);
                change["id"] = json!(id);
            }
        }
        Ok(change)
    }

    fn apply_transform_op(
        &mut self,
        doc: &mut CadDocument,
        raw: Value,
        ctx: &mut OpContext<'_>,
    ) -> Result<(Value, Vec<Handle>, usize), CadError> {
        let op: Operation = serde_json::from_value(raw).map_err(|e| e.to_string())?;
        let action = Change::resolve(doc, op, ctx.seen)?;
        if action.detach_target().is_some() && !ctx.single_edit {
            return Err("detach requires a single delete or move operation".into());
        }
        if let Some(h) = action.deletion() {
            crate::drawing::leaders::unlink(doc, self, h);
        }
        if let Some(h) = action.modifies_original() {
            self.modified.insert(h);
            *self.touch_counts.entry(h).or_insert(0) += 1;
            if let Some(sim) = action.similarity() {
                self.similarities.insert(h, sim);
            } else {
                self.similarities.remove(&h);
            }
        }
        let (result, outcome) = action.apply(doc)?;
        let (outputs, existing) = match outcome {
            Outcome::InPlace(h) => (vec![h], 1),
            Outcome::Copied { source, new } => {
                self.record_lineage(Op::Copy, &[source], &[new]);
                (vec![new], 0)
            }
            Outcome::Deleted(h) => {
                self.deleted.insert(h);
                self.record_lineage(Op::Delete, &[h], &[]);
                (vec![], 0)
            }
        };
        self.actions.push(action);
        Ok((result, outputs, existing))
    }
}
