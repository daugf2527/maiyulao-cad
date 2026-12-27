//! A recovered DIMENSION, INSERT, line or text may consume many PDF paint parts.
//! Persist exact contributing fragments separately from the local edit graph.
//! No fragment is promoted to the sole identity of a recovered aggregate.
use super::{bad, storage, CadDocument, CadError, Handle, Index};
use acadrust::entities::EntityCommon;
use cad_kernel::origin::{saved, PaintOrigin};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

const KEY: &str = "MAIYULAO_PDF_PARENTS_V1";

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Parents {
    pub(super) origins: Vec<PaintOrigin>,
    pub(super) unmarked_inputs: usize,
}

pub(super) type Sources = BTreeMap<u128, Parents>;

/// Handles are only used between allocation and publication of the new drawing.
#[derive(Default)]
pub(crate) struct Recovery {
    by_handle: HashMap<Handle, Parents>,
}

impl Recovery {
    pub(crate) fn derive(
        &mut self,
        doc: &CadDocument,
        output: Handle,
        inputs: impl IntoIterator<Item = Handle>,
    ) {
        if !doc.app_ids.contains(cad_kernel::origin::APP) {
            return;
        }
        let mut row = Parents::default();
        for h in inputs {
            if let Some(prior) = self.by_handle.get(&h) {
                row.origins.extend_from_slice(&prior.origins);
                row.unmarked_inputs += prior.unmarked_inputs;
            } else if let Some(origin) = doc.get_entity(h).and_then(|e| saved(e.common())) {
                row.origins.push(origin);
            } else {
                row.unmarked_inputs += 1;
            }
        }
        row.origins
            .sort_unstable_by_key(|o| (o.instance, o.part, o.kind));
        self.by_handle.insert(output, row);
    }

    /// Coincident ticks and witness lines can belong to different dimensions.
    /// When the label identifies a dimension, leave other marked instances intact.
    pub(crate) fn dimension_inputs(
        &self,
        doc: &CadDocument,
        label: Handle,
        inputs: &[Handle],
    ) -> Vec<Handle> {
        let source = |h: Handle| doc.get_entity(h).and_then(|e| saved(e.common()));
        let known = |h: Handle| {
            let mut ids = source(h).into_iter().chain(
                self.by_handle
                    .get(&h)
                    .into_iter()
                    .flat_map(|r| r.origins.iter().copied()),
            );
            let first = ids.next()?;
            (first.kind == "DIMENSION" && ids.all(|o| o.instance == first.instance))
                .then_some(first.instance)
        };
        let scope = known(label);
        let mut retained = inputs.to_vec();
        retained.sort_unstable_by_key(|h| h.value());
        // One handle may play several geometric roles. Distinct handles from a
        // single paint operation must still contribute once each.
        retained.dedup();
        if let Some(id) = scope {
            retained.retain(|&h| {
                source(h).is_none_or(|o| o.instance == id)
                    && self
                        .by_handle
                        .get(&h)
                        .is_none_or(|r| r.origins.iter().all(|o| o.instance == id))
            });
        }
        retained
    }

    /// Discard consumed intermediate objects (e.g. SHX text converted to a dimension).
    pub(crate) fn persist(mut self, doc: &mut CadDocument) -> Result<(), CadError> {
        if self.by_handle.is_empty() {
            return Ok(());
        }
        let ids = Index::persisted(doc)?.ok_or_else(|| bad("missing PDF lineage"))?;
        let mut sources = Sources::new();
        for e in doc.model_space_entities() {
            let h = e.common().handle;
            if let Some(row) = self.by_handle.remove(&h).filter(|r| !r.origins.is_empty()) {
                sources.insert(ids.id(h), row);
            }
        }
        if !sources.is_empty() {
            storage::write_named(doc, KEY, &sources)?;
        }
        Ok(())
    }
}

pub(super) fn read(doc: &CadDocument) -> Result<Sources, CadError> {
    Ok(storage::read_named(doc, KEY)?.unwrap_or_default())
}

pub(super) fn verify(expected: &CadDocument, saved: &CadDocument) -> Result<(), CadError> {
    if let Some(a) = storage::named_record(expected, KEY)? {
        let b = storage::named_record(saved, KEY)?.ok_or_else(|| bad("lost PDF parents"))?;
        if a.handle != b.handle || a.entries != b.entries {
            return Err(bad("PDF parents changed after saving"));
        }
    }
    Ok(())
}

impl Index {
    pub(crate) fn pdf_origins<'a>(
        &'a self,
        common: &EntityCommon,
    ) -> impl Iterator<Item = PaintOrigin> + 'a {
        let recovered = self.sources.get(&self.id(common.handle));
        saved(common).into_iter().chain(
            recovered
                .into_iter()
                .flat_map(|r| r.origins.iter().copied()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::{entities::Line, EntityType};

    #[test]
    fn dimension_ownership_separates_coincident_ticks_and_keeps_fragment_multiplicity() {
        let mut doc = CadDocument::new();
        cad_kernel::origin::register(&mut doc).unwrap();
        let mut add = |instance: Option<u128>| {
            let mut line = Line::from_coords(0., 0., 0., 1., 1., 0.);
            if let Some(instance) = instance {
                cad_kernel::origin::attach(
                    &mut line.common,
                    PaintOrigin {
                        kind: "DIMENSION",
                        instance,
                        part: 0,
                    },
                );
            }
            doc.add_entity(EntityType::Line(line)).unwrap()
        };
        let (label, piece, adjacent, unmarked) =
            (add(Some(1)), add(Some(1)), add(Some(2)), add(None));
        let (text, output) = (add(None), add(None));
        let mut recovery = Recovery::default();
        recovery.derive(&doc, text, [label]);
        let inputs =
            recovery.dimension_inputs(&doc, text, &[piece, piece, adjacent, text, unmarked]);
        assert_eq!(inputs.len(), 3);
        assert!(!inputs.contains(&adjacent));
        recovery.derive(&doc, output, inputs);
        let parents = &recovery.by_handle[&output];
        assert_eq!(parents.unmarked_inputs, 1);
        assert_eq!(parents.origins.len(), 2);
        assert!(parents.origins.iter().all(|p| p.instance == 1));
    }
}
