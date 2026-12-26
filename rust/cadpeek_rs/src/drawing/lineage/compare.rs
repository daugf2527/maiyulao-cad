//! Document-wide native transitions supplement the layout-specific geometric
//! diff. Only an identical journal prefix establishes a common revision.
use super::{seed, storage, CadDocument, CadError, FileVersion, Handle, Index, Journal, Op};
use crate::{cad_trace, topology::DIFF_CHANGES_LIMIT};
use serde::Serialize;
use std::path::Path;

#[derive(Clone, Serialize)]
pub struct Transition {
    side: &'static str,
    revision_id: String,
    transition: usize,
    operation: Op,
    inputs: Vec<String>,
    outputs: Vec<String>,
}

#[derive(Clone, Serialize)]
pub struct LineageDiff {
    common_revisions: usize,
    total_transitions: usize,
    truncated: bool,
    transitions: Vec<Transition>,
}

fn ids(index: &Index, handles: &[u64]) -> Vec<String> {
    handles
        .iter()
        .map(|&h| format!("{:032x}", index.id(Handle::new(h))))
        .collect()
}

impl LineageDiff {
    fn branch(
        &mut self,
        side: &'static str,
        journal: &Journal,
        doc: &CadDocument,
    ) -> Result<(), CadError> {
        let mut remaining = DIFF_CHANGES_LIMIT.saturating_sub(
            self.transitions
                .iter()
                .map(|t| t.inputs.len() + t.outputs.len())
                .sum(),
        );
        let index = Index::replay_observed(journal, |index, count, scope, ordinal, event| {
            if count < self.common_revisions {
                return;
            }
            self.total_transitions += 1;
            let size = event.inputs.len() + event.outputs.len();
            if self.truncated || size > remaining {
                self.truncated = true;
                return;
            }
            remaining -= size;
            self.transitions.push(Transition {
                side,
                revision_id: format!("{scope:032x}"),
                transition: ordinal as usize,
                operation: event.op,
                inputs: ids(index, &event.inputs),
                outputs: event
                    .outputs
                    .iter()
                    .map(|&h| {
                        format!(
                            "{:032x}",
                            super::scoped(super::prefix(scope, ordinal), h.into())
                        )
                    })
                    .collect(),
            });
        })?;
        index.check_live(doc)
    }

    fn trace(&self) {
        if !cad_trace::is_recording_flow() {
            return;
        }
        for t in &self.transitions {
            for (stage, endpoints) in [("diff.input", &t.inputs), ("diff.output", &t.outputs)] {
                for id in endpoints {
                    cad_trace::emit_entity(
                        stage,
                        id,
                        serde_json::json!({
                            "revision_id":t.revision_id,"transition":t.transition,
                            "operation":t.operation,"side":t.side
                        }),
                    );
                }
            }
        }
    }
}

fn original(path: &Path, before: Option<FileVersion>) -> Result<Journal, CadError> {
    let version = before.ok_or_else(|| CadError::stale_source("missing comparison snapshot"))?;
    if !version.unchanged(path) {
        return Err(CadError::stale_source("drawing changed during comparison"));
    }
    Ok(Journal {
        root: seed(version),
        revisions: Vec::new(),
    })
}

pub(crate) fn compare(
    a: (&CadDocument, &Path, Option<FileVersion>),
    b: (&CadDocument, &Path, Option<FileVersion>),
) -> Result<Option<LineageDiff>, CadError> {
    let (left, right) = match (storage::read(a.0)?, storage::read(b.0)?) {
        (None, None) => return Ok(None),
        (Some(x), Some(y)) => (x, y),
        (None, Some(y)) => (original(a.1, a.2)?, y),
        (Some(x), None) => (x, original(b.1, b.2)?),
    };
    if left.root != right.root {
        return Ok(None);
    }
    let common_revisions = left
        .revisions
        .iter()
        .zip(&right.revisions)
        .take_while(|(x, y)| x == y)
        .count();
    let mut diff = LineageDiff {
        common_revisions,
        total_transitions: 0,
        truncated: false,
        transitions: Vec::new(),
    };
    diff.branch("a", &left, a.0)?;
    diff.branch("b", &right, b.0)?;
    diff.trace();
    Ok(Some(diff))
}
