//! Emit only after the write transaction or dry run has completed. For a
//! split and rejoin in the same batch, replay the validated revision so that
//! temporary children are not mistaken for the final occupant of a handle.
use super::{storage, CadDocument, CadError, Handle, Index};
use crate::{cad_trace, drawing::batch::Batch};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

pub(in crate::drawing) fn trace_edit(
    doc: &CadDocument,
    batch: &Batch,
    published: bool,
    editing: bool,
) {
    if !cad_trace::is_enabled() {
        return;
    }
    if let Err(error) = record(doc, batch, published, editing) {
        cad_trace::emit(
            "trace.step",
            json!({"stage":"edit.history_unavailable","error_code":error.classify().code}),
        );
    }
}

fn record(
    doc: &CadDocument,
    batch: &Batch,
    published: bool,
    editing: bool,
) -> Result<(), CadError> {
    let Some(mut journal) = storage::read(doc)? else {
        cad_trace::emit("trace.step", json!({"stage":"edit.no_persisted_ids"}));
        return Ok(());
    };
    let count = batch.trace_ends.last().copied().unwrap_or_default();
    let revision = if count != 0 {
        journal.revisions.pop()
    } else {
        None
    };
    let mut ids = Index::replay(&journal)?;
    if count != revision.as_ref().map_or(0, |r| r.events.len()) {
        return Err(super::bad("operation boundaries missing"));
    }
    let mut cursor = 0;
    for (i, (change, &end)) in batch.changes.iter().zip(&batch.trace_ends).enumerate() {
        if end == cursor {
            if let Some(h) = change["handle_hex"].as_str() {
                let key = super::super::batch::handle(h)?;
                cad_trace::emit_entity(
                    "edit.change",
                    &format!("{:032x}", ids.id(key)),
                    json!({"index":i, "operation":change["op"], "handle":h, "published":published}),
                );
            }
        } else if let Some(rev) = &revision {
            let revision_id = format!("{:032x}", rev.nonce);
            while cursor < end {
                let event = rev
                    .events
                    .get(cursor)
                    .ok_or_else(|| super::bad("missing trace event"))?;
                cursor += 1;
                for &h in &event.inputs {
                    cad_trace::emit_entity(
                        "edit.input",
                        &format!("{:032x}", ids.id(Handle::new(h))),
                        json!({"index":i,"operation":event.op,"handle":format!("{h:X}"),"published":published,"transition":cursor,"revision_id":revision_id}),
                    );
                }
                ids.apply(event, rev.nonce, cursor as u64)?;
                for &h in &event.outputs {
                    cad_trace::emit_entity(
                        "edit.output",
                        &format!("{:032x}", ids.id(Handle::new(h))),
                        json!({"index":i,"operation":event.op,"handle":format!("{h:X}"),"published":published,"transition":cursor,"revision_id":revision_id}),
                    );
                }
            }
        }
    }
    let mut by_etype: BTreeMap<String, usize> = BTreeMap::new();
    let mut model_entities = 0usize;
    if !editing {
        let created = batch.entities(doc);
        let sources: HashMap<&str, &Value> = created
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| Some((row["handle_hex"].as_str()?, row)))
            .collect();
        for e in doc.model_space_entities() {
            let h = e.common().handle;
            let etype = e.as_entity().entity_type();
            let layer: String = e
                .common()
                .layer
                .chars()
                .filter(|c| *c != '\n' && *c != '\r')
                .take(64)
                .collect();
            model_entities += 1;
            *by_etype.entry(etype.to_owned()).or_insert(0) += 1;
            let handle = format!("{:X}", h.value());
            let mut detail = json!({
                "handle": handle,
                "published": published,
                "etype": etype,
                "layer": layer,
            });
            // Where the object comes from, as in the `entities` of the receipt. In a drawing
            // spec, `index` counts its entities first and its operations after them. A script
            // session draws some entities late, so there `line` leads to the call instead.
            if let Some(row) = sources.get(handle.as_str()) {
                for key in ["index", "type", "id"] {
                    if !row[key].is_null() {
                        detail[key] = row[key].clone();
                    }
                }
                let line = row["index"]
                    .as_u64()
                    .and_then(|i| batch.source_lines.get(&(i as usize)));
                if let Some(line) = line {
                    detail["line"] = json!(line);
                }
            }
            cad_trace::emit_entity("draw.saved", &format!("{:032x}", ids.id(h)), detail);
        }
    }
    cad_trace::emit(
        "draw.summary",
        json!({
            "published": published,
            "editing": editing,
            "changes": batch.changes.len(),
            "created": batch.created_count(),
            "modified": batch.modified.len(),
            "deleted": batch.deleted.len(),
            "model_entities": model_entities,
            "by_etype": by_etype,
        }),
    );
    Ok(())
}

#[cfg(feature = "agent-compiler")]
pub(crate) fn trace_import(doc: &CadDocument, page: usize) {
    let Ok(Some(ids)) = Index::persisted(doc) else {
        cad_trace::emit("trace.step", json!({"stage":"pdf.history_unavailable"}));
        return;
    };
    for e in doc.model_space_entities() {
        for origin in ids.pdf_origins(e.common()) {
            let h = e.common().handle;
            cad_trace::emit_entity(
                "pdf.import",
                &format!("{:032x}", origin.instance),
                json!({"kind":origin.kind,"part":origin.part,"page":page,"published":true,
                       "handle":format!("{:X}",h.value()),"lineage_id":format!("{:032x}",ids.id(h))}),
            );
        }
    }
}
