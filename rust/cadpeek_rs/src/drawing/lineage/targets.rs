//! Resolve explicit targets against the input snapshot, before any mutation.
//! A retained handle can change owners in the middle of an edit transaction.
use super::{CadDocument, CadError, Event, FileVersion, Index};
use crate::drawing::{batch::hex, layout_space};
use serde_json::Value;
use std::collections::HashMap;

#[derive(Clone, Default)]
pub(in crate::drawing) struct Targets {
    last_use: HashMap<u64, usize>,
}

impl Targets {
    pub(in crate::drawing) fn prepare(
        doc: &CadDocument,
        version: FileVersion,
        ops: &mut [Value],
    ) -> Result<Self, CadError> {
        let mut targets = Self::default();
        let Some(first) = ops
            .iter()
            .position(|op| op.get("lineage_id").is_some() || op.get("lineage_ids").is_some())
        else {
            return Ok(targets);
        };
        let current = Index::for_read(doc, version)?;
        for (i, raw) in ops.iter_mut().enumerate().skip(first) {
            let Some(op) = raw.as_object_mut() else {
                continue;
            };
            let single = op.contains_key("lineage_id");
            let many = op.contains_key("lineage_ids");
            if !single && !many {
                continue;
            }
            if single == many
                || ["handle_hex", "ref", "handles", "refs"]
                    .iter()
                    .any(|k| op.contains_key(*k))
            {
                return Err(CadError::invalid_args(format!(
                    "operations[{i}]: conflicting edit targets"
                )));
            }
            let mut resolve = |v: &mut Value| -> Result<(), CadError> {
                let id = v
                    .as_str()
                    .ok_or_else(|| CadError::invalid_args("expected a lineage ID string"))?;
                let h = current.live_handle(doc, id)?;
                if doc
                    .get_entity(h)
                    .and_then(|e| layout_space::of(doc, e))
                    .is_none()
                {
                    return Err(CadError::invalid_args(
                        "lineage edits require a top-level entity",
                    ));
                }
                targets.last_use.insert(h.value(), i);
                *v = Value::String(hex(h));
                Ok(())
            };
            if let Some(mut id) = op.remove("lineage_id") {
                resolve(&mut id)?;
                op.insert("handle_hex".into(), id);
            } else if let Some(mut ids) = op.remove("lineage_ids") {
                let values = ids
                    .as_array_mut()
                    .filter(|a| !a.is_empty())
                    .ok_or_else(|| {
                        CadError::invalid_args("lineage_ids must be a nonempty array")
                    })?;
                for value in values {
                    resolve(value)?;
                }
                op.insert("handles".into(), ids);
            }
        }
        Ok(targets)
    }

    /// Fails when `operations[i]` retired an identity a later operation targets.
    /// The error carries that later operation's index, so the caller can cite its line.
    pub(in crate::drawing) fn check(
        &self,
        i: usize,
        events: &[Event],
    ) -> Result<(), (usize, CadError)> {
        if !self.last_use.is_empty() {
            for h in events
                .iter()
                .filter(|e| e.retires())
                .flat_map(|e| &e.inputs)
            {
                if let Some(&next) = self.last_use.get(h).filter(|&&next| next > i) {
                    return Err((
                        next,
                        CadError::stale_source(format!(
                            "operations[{next}] targets an identity retired by operations[{i}]"
                        )),
                    ));
                }
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(in crate::drawing) fn targeted_at(handle: u64, operation: usize) -> Self {
        Self { last_use: HashMap::from([(handle, operation)]) }
    }
}
