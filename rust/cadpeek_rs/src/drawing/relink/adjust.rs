//! Explicit edits that can change more than the named support. All writes
//! are on the isolated working document until reference and DWG readback checks.
use super::{derive, handle, hatch_loop, hex, rebind, source, Batch, CadDocument, Handle, Links};
use acadrust::EntityType;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Movement {
    handle_hex: String,
    etype: String,
    delta: [f64; 2],
}

pub(in crate::drawing) fn apply(
    doc: &mut CadDocument,
    batch: &mut Batch,
    mut raw: Value,
    single: bool,
) -> Result<(Value, Vec<Handle>, usize), String> {
    if !single {
        return Err("support reassignment requires a single edit".into());
    }
    match (raw["op"].as_str(), raw["on_association"].as_str()) {
        (Some("delete"), Some("rebind")) => return rebind::apply(doc, batch, raw),
        (Some("repair_hatch"), Some("repair")) => return super::repair::apply(doc, batch, raw),
        (Some("move"), Some("reconnect")) => {}
        _ => return Err("invalid support edit policy for this operation".into()),
    }
    let fields = raw.as_object_mut().ok_or("expected operation")?;
    fields.remove("op");
    fields.remove("on_association");
    let m: Movement = serde_json::from_value(raw).map_err(|e| e.to_string())?;
    if m.etype != "LINE" || m.delta == [0., 0.] || !m.delta.into_iter().all(f64::is_finite) {
        return Err("reconnect requires a nonzero LINE move".into());
    }
    let target = handle(&m.handle_hex)?;
    let id = owning_hatch(doc, target)?;
    // Rebuild the path on the isolated working document. Only now do we know
    // the two neighbours, including for unordered source handle lists. LINE
    // geometry still holds the old endpoints for DIMASSOC validation.
    let changes = hatch_loop::reconnect(doc, id, target, m.delta).map_err(|e| e.to_string())?;
    let inputs: Vec<_> = changes.iter().map(|&(h, _)| h).collect();
    let mut links = Links::collect(doc, &inputs)?;
    if links.hatches.len() != 1 || !links.hatches.contains(&id) {
        return Err("reconnect requires a single HATCH shared by all three LINEs".into());
    }
    for (h, line) in changes {
        let old = doc.get_entity(h).ok_or("missing HATCH support")?;
        if !batch.reconnected.insert(h) {
            return Err("shared or repeated HATCH support".into());
        }
        let (_, previous) = source(doc, h)?;
        if previous == line {
            return Err("reconnect did not change a support".into());
        }
        let next = derive::segment(old, line)?;
        derive::replace(doc, h, next)?;
        batch.modified.insert(h);
        batch.retired_links.insert((id, h), "HATCH boundary");
        links.lines.push(h);
    }
    if !batch.reconnected.contains(&target) || batch.reconnected.len() != 3 {
        return Err("expected the moved edge and its two neighbours".into());
    }
    hatch_loop::verify_reconnected(doc, id, target).map_err(|e| e.to_string())?;
    batch.modified.insert(id);
    let mut receipt = json!({"op":"move","on_association":"reconnect","handle_hex":hex(target),
        "delta":m.delta,"associations":[hex(id)],
        "changed_supports":links.lines.iter().copied().map(hex).collect::<Vec<_>>()});
    if !links.dimensions.is_empty() {
        receipt["dimension_associations"] = json!(links
            .dimensions
            .iter()
            .copied()
            .map(hex)
            .collect::<Vec<_>>());
    }
    batch.relink = Some(links);
    batch.associations_updated = true;
    Ok((receipt, vec![target], 1))
}

fn owning_hatch(doc: &CadDocument, target: Handle) -> Result<Handle, String> {
    let line = doc.get_entity(target).ok_or("missing LINE")?;
    let mut hatches = line
        .common()
        .reactors
        .iter()
        .copied()
        .filter(|&id| matches!(doc.get_entity(id), Some(EntityType::Hatch(_))));
    let id = hatches.next().ok_or("missing HATCH reactor")?;
    if hatches.next().is_some() {
        return Err("reconnect requires a single HATCH".into());
    }
    Ok(id)
}
