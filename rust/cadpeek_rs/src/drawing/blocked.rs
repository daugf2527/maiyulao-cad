//! Read-only preflight collector for #441: when a batch edit fails, scan all
//! operations once and attach every blocked object (`handle_hex`, `reason`)
//! without altering the original error message or all-or-nothing transaction.

use super::{associative, batch::handle, field_aliases, transforms::Change};
use crate::{writeback, BlockedObject, CadError};
use acadrust::{CadDocument, EntityType, Handle};
use serde_json::Value;
use std::collections::{BTreeSet, HashSet};

const MAX_BLOCKED_OBJECTS: usize = 1_000;

fn fmt_handle(h: Handle) -> String {
    format!("{:X}", h.value())
}

fn push_reason(
    set: &mut BTreeSet<(u64, String, String)>,
    handle_val: u64,
    handle_hex: String,
    reason: String,
) {
    set.insert((handle_val, handle_hex, reason));
}

fn collect_op_targets(
    doc: &CadDocument,
    ops: &[Value],
    deleted: &mut HashSet<Handle>,
    modified: &mut HashSet<Handle>,
    reasons: &mut BTreeSet<(u64, String, String)>,
) {
    for raw in ops {
        let Some(op_name) = raw.get("op").and_then(Value::as_str) else {
            continue;
        };
        if matches!(op_name, "add" | "draw_order" | "rename_block" | "blockify" | "bind_parameter" | "set_parameter") {
            continue;
        }
        let mut normalized = raw.clone();
        field_aliases::normalize(&mut normalized);
        if matches!(op_name, "move" | "move_insert" | "copy" | "rotate" | "scale" | "delete") {
            let raw_hex = normalized
                .get("handle_hex")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_uppercase());
            let parsed = raw_hex.as_deref().and_then(|s| handle(s).ok());
            if let Some(h) = parsed {
                if op_name == "delete" {
                    deleted.insert(h);
                } else if op_name != "copy" {
                    modified.insert(h);
                }
            }
            if let Err(reason) = Change::resolve_readonly(doc, normalized) {
                if let Some(hex_str) = raw_hex {
                    let sort_key = parsed.map_or(u64::MAX, |h| h.value());
                    let display_hex = parsed.map_or(hex_str, fmt_handle);
                    push_reason(reasons, sort_key, display_hex, reason.message().to_owned());
                }
            }
            continue;
        }
        let mutates_in_place = matches!(
            op_name,
            "set" | "stretch_rect_edge" | "trim" | "extend" | "join" | "break" | "fillet" | "chamfer"
        ) || (op_name == "mirror" && normalized.get("keep_source") == Some(&Value::Bool(false)));
        if !mutates_in_place {
            continue;
        }
        if let Some(h) = normalized.get("handle_hex").and_then(Value::as_str).and_then(|s| handle(s).ok()) {
            modified.insert(h);
        }
        if let Some(arr) = normalized.get("handles").and_then(Value::as_array) {
            for item in arr {
                if let Some(h) = item.as_str().and_then(|s| handle(s).ok()) {
                    modified.insert(h);
                }
            }
        }
    }
}

fn collect_hatch_blocks(
    doc: &CadDocument,
    deleted: &HashSet<Handle>,
    modified: &HashSet<Handle>,
    reasons: &mut BTreeSet<(u64, String, String)>,
) -> HashSet<Handle> {
    let mut safe_co_moved = HashSet::new();
    if !associative::touches_any_hatch(doc, deleted.iter().chain(modified).copied()) {
        return safe_co_moved;
    }
    let Ok(index) = associative::AssociativeHatchIndex::build(doc) else {
        return safe_co_moved;
    };
    for hatch_id in associative::affected_handles(doc, deleted, modified, &index) {
        if let Some(boundaries) = index.verified_boundaries(doc, hatch_id) {
            let delete_msg = format!(
                "cannot delete associative HATCH {:X} or its boundary entities",
                hatch_id.value()
            );
            if deleted.contains(&hatch_id) {
                push_reason(reasons, hatch_id.value(), fmt_handle(hatch_id), delete_msg.clone());
            }
            let mut any_deleted = deleted.contains(&hatch_id);
            for &bh in &boundaries {
                if deleted.contains(&bh) {
                    any_deleted = true;
                    push_reason(reasons, bh.value(), fmt_handle(bh), delete_msg.clone());
                }
            }
            if !any_deleted && boundaries.iter().all(|bh| modified.contains(bh)) {
                safe_co_moved.insert(hatch_id);
            }
        } else {
            let link_msg = format!(
                "associative HATCH {:X} has non-reciprocal, locked or externally constrained boundary links",
                hatch_id.value()
            );
            for &h in deleted.iter().chain(modified) {
                let touches = h == hatch_id
                    || doc.get_entity(h).is_some_and(|e| {
                        e.common().reactors.contains(&hatch_id)
                            || matches!(e, EntityType::Hatch(ht) if ht.common.handle == hatch_id)
                    });
                if touches {
                    push_reason(reasons, h.value(), fmt_handle(h), link_msg.clone());
                }
            }
        }
    }
    safe_co_moved
}

fn collect_reference_blocks(
    doc: &CadDocument,
    deleted: &HashSet<Handle>,
    modified: &HashSet<Handle>,
    safe_co_moved: &HashSet<Handle>,
    reasons: &mut BTreeSet<(u64, String, String)>,
) {
    if deleted.is_empty() && modified.is_empty() {
        return;
    }
    let _ = writeback::references::visit_typed(doc, deleted, modified, |owner, target, kind| {
        if kind == "draw order" {
            return Ok(());
        }
        let blocked_mod = modified.contains(&target)
            && writeback::references::blocks_modification(doc, owner, kind)
            && !(kind == "HATCH boundary" && safe_co_moved.contains(&owner));
        if deleted.contains(&target) || blocked_mod {
            push_reason(
                reasons,
                target.value(),
                fmt_handle(target),
                format!("{kind} reference from {owner} to {target} would be invalidated"),
            );
        }
        Ok(())
    });
}

pub(super) fn attach_if_any(doc: &CadDocument, ops: &[Value], err: CadError) -> CadError {
    let mut deleted = HashSet::new();
    let mut modified = HashSet::new();
    let mut reasons = BTreeSet::new();
    collect_op_targets(doc, ops, &mut deleted, &mut modified, &mut reasons);
    let safe_co_moved = collect_hatch_blocks(doc, &deleted, &modified, &mut reasons);
    collect_reference_blocks(doc, &deleted, &modified, &safe_co_moved, &mut reasons);
    if reasons.is_empty() {
        return err;
    }
    let total = reasons.len();
    let blocked = reasons
        .into_iter()
        .take(MAX_BLOCKED_OBJECTS)
        .map(|(_, handle_hex, reason)| BlockedObject { handle_hex, reason })
        .collect();
    err.with_blocked(blocked, total)
}
