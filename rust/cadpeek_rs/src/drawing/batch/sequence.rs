//! A sequence of explicit reconnects has a single publication boundary.
//! Keep each step's witnesses and touch counts local. Only the final geometry
//! and the union of links participate in the staged DWG comparison.
use super::Batch;
use crate::{drawing::associative, CadError};
use acadrust::CadDocument;
use serde_json::Value;

impl Batch {
    pub(in crate::drawing) fn apply_edit(
        &mut self,
        original: &CadDocument,
        working: &mut CadDocument,
        ops: Vec<Value>,
        strict_dwg: bool,
    ) -> Result<(), CadError> {
        if ops.len() < 2
            || !ops
                .iter()
                .all(|op| op["op"] == "move" && op["on_association"] == "reconnect")
        {
            self.run(working, ops, true)?;
            return associative::reconcile_and_propagate(original, working, self, strict_dwg);
        }
        if !strict_dwg {
            return Err(CadError::invalid_args(
                "reconnect sequence requires strict DWG",
            ));
        }
        let bytes = crate::doc_loader::estimate_doc_bytes_for_doc(0, working);
        let _budget = crate::memory_budget::reserve("reconnect step snapshot", bytes)?;
        self.editing = true;
        for (i, op) in ops.into_iter().enumerate() {
            crate::cache_version::check_cancelled()?;
            // Entity images are shared until written. Release this snapshot
            // before the next step, even for long chains on the same wall.
            let before = working.clone();
            let mut step = Self::with_limits(self.max_entities, self.budget);
            step.aliases = std::mem::take(&mut self.aliases);
            step.run_at(working, vec![op], true, i)?;
            associative::reconcile_and_propagate(&before, working, &mut step, strict_dwg)?;
            self.absorb_reconnect(step)?;
        }
        let links = self
            .relink
            .as_mut()
            .ok_or_else(|| CadError::runtime("missing reconnect links"))?;
        links.set_reconnected_lines(&self.reconnected);
        associative::check_references(original, self)
    }

    fn absorb_reconnect(&mut self, step: Self) -> Result<(), CadError> {
        let links = step
            .relink
            .ok_or_else(|| CadError::runtime("missing reconnect step"))?;
        if let Some(all) = &mut self.relink {
            all.merge_reconnect(links);
        } else {
            self.relink = Some(links);
        }
        self.aliases = step.aliases;
        self.budget = step.budget;
        self.modified.extend(step.modified);
        self.annotation_labels.extend(step.annotation_labels);
        self.driven_dimensions.extend(step.driven_dimensions);
        self.dimension_edges.extend(step.dimension_edges);
        self.retired_links.extend(step.retired_links);
        self.reconnected.extend(step.reconnected);
        self.changes.extend(step.changes);
        self.associations_updated |= step.associations_updated;
        Ok(())
    }
}
