//! Each explicit support command sees the previous step's validated geometry.
//! Only the final document is published. Historical receipts may refer to
//! children which a later join has already retired.
use super::Batch;
use crate::{drawing::associative, CadError};
use acadrust::CadDocument;
use serde_json::Value;

fn linked(op: &Value) -> bool {
    matches!(
        (op["op"].as_str(), op["on_association"].as_str()),
        (Some("move"), Some("reconnect"))
            | (Some("break" | "join" | "trim" | "extend"), Some("preserve"))
    )
}

impl Batch {
    pub(in crate::drawing) fn apply_edit(
        &mut self,
        original: &CadDocument,
        working: &mut CadDocument,
        ops: Vec<Value>,
        strict_dwg: bool,
    ) -> Result<(), CadError> {
        if ops.len() < 2 || !ops.iter().all(linked) {
            self.run(working, ops, true)?;
            return associative::reconcile_and_propagate(original, working, self, strict_dwg);
        }
        if !strict_dwg {
            return Err(CadError::invalid_args(
                "linked sequence requires strict DWG",
            ));
        }
        let bytes = crate::doc_loader::estimate_doc_bytes_for_doc(0, working);
        let _budget = crate::memory_budget::reserve("linked step snapshot", bytes)?;
        self.editing = true;
        for (i, op) in ops.into_iter().enumerate() {
            crate::cache_version::check_cancelled()?;
            let before = working.clone();
            let mut step = Self::with_limits(self.max_entities, self.budget);
            step.aliases = std::mem::take(&mut self.aliases);
            step.targets = std::mem::take(&mut self.targets);
            step.run_at(working, vec![op], true, i)?;
            associative::reconcile_and_propagate(&before, working, &mut step, strict_dwg)?;
            self.absorb_linked(step)?;
        }
        // Charge creation even for temporary children. Keep their handles
        // in deleted for the negative readback and incoming reference checks.
        self.created.retain(|e| !self.deleted.contains(&e.3));
        self.reconnected.retain(|h| !self.deleted.contains(h));
        if let Some(links) = &mut self.relink {
            links.retain_live_lines(&self.deleted);
        }
        associative::check_references(original, self)
    }

    fn absorb_linked(&mut self, step: Self) -> Result<(), CadError> {
        if let Some(links) = step.relink {
            if let Some(all) = &mut self.relink {
                all.merge_supports(links);
            } else {
                self.relink = Some(links);
            }
        } else if step.endpoint_edit.is_none() {
            return Err(CadError::runtime("missing linked step"));
        }
        // Each command already consumed its geometry budget. Check the
        // aggregate entity limit before admitting this step's new handles.
        self.check_entity_limit(step.created.len())
            .map_err(CadError::invalid_args)?;
        self.created.extend(step.created);
        self.aliases = step.aliases;
        self.targets = step.targets;
        self.budget = step.budget;
        self.modified.extend(step.modified);
        self.deleted.extend(step.deleted);
        self.annotation_labels.extend(step.annotation_labels);
        self.driven_dimensions.extend(step.driven_dimensions);
        self.dimension_edges.extend(step.dimension_edges);
        self.retired_links.extend(step.retired_links);
        self.reconnected.extend(step.reconnected);
        self.sequence_cuts.extend(step.endpoint_edit);
        let base = self.lineage.len();
        self.trace_ends.extend(step.trace_ends.into_iter().map(|n| base + n));
        self.lineage.extend(step.lineage);
        self.changes.extend(step.changes);
        self.associations_updated |= step.associations_updated;
        Ok(())
    }
}
