//! Explicit edits that can change more than the named support. All writes
//! are on the isolated working document until reference and DWG readback checks.
use super::{derive, handle, hatch_loop, hex, rebind, source, Batch, CadDocument, Handle, Links};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;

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
        (Some("move"), Some("reconnect")) => {}
        _ => return Err("expected move with reconnect or delete with rebind".into()),
    }
    let fields = raw.as_object_mut().ok_or("expected operation")?;
    fields.remove("op");
    fields.remove("on_association");
    let m: Movement = serde_json::from_value(raw).map_err(|e| e.to_string())?;
    if m.etype != "LINE" || m.delta == [0., 0.] || !m.delta.into_iter().all(f64::is_finite) {
        return Err("reconnect requires a nonzero LINE move".into());
    }
    let target = handle(&m.handle_hex)?;
    let mut links = Links::collect(doc, &[target])?;
    if links.hatches.len() != 1 || !links.dimensions.is_empty() {
        return Err("reconnect requires one independent associative HATCH".into());
    }
    let id = *links.hatches.first().ok_or("missing HATCH")?;
    let changes = hatch_loop::reconnect(doc, id, target, m.delta).map_err(|e| e.to_string())?;
    let mut seen = HashSet::new();
    for (h, line) in changes {
        let old = doc.get_entity(h).ok_or("missing HATCH support")?;
        if !seen.insert(h) || old.common().reactors != [id] {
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
    if !seen.contains(&target) || seen.len() != 3 {
        return Err("expected the moved edge and its two neighbours".into());
    }
    hatch_loop::verify_line_paths(doc, id, target).map_err(|e| e.to_string())?;
    batch.modified.insert(id);
    let receipt = json!({"op":"move","on_association":"reconnect","handle_hex":hex(target),
        "delta":m.delta,"associations":[hex(id)],
        "changed_supports":links.lines.iter().copied().map(hex).collect::<Vec<_>>()});
    links.reconnect = true;
    batch.relink = Some(links);
    batch.associations_updated = true;
    Ok((receipt, vec![target], 1))
}
