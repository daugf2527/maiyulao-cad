//! A new associative hatch changes the reactor lists of its supports.
//! Keep this delta separate from geometric edits until propagation is done.
use super::{boundary_path_from_entity, AssociativeHatchIndex};
use crate::{drawing::batch::Batch, writeback, CadError};
use acadrust::{CadDocument, EntityType, Handle};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Default)]
pub(in crate::drawing) struct Created {
    paths: BTreeMap<Handle, Vec<Handle>>,
    pub(in crate::drawing) references: BTreeSet<Handle>,
}

impl Created {
    pub(super) fn register(&mut self, id: Handle, supports: Vec<Handle>) {
        self.paths.insert(id, supports);
    }

    fn check(&self, doc: &CadDocument, source: Option<&CadDocument>) -> Result<(), CadError> {
        if self.paths.is_empty() {
            return Ok(());
        }
        let index = AssociativeHatchIndex::build(doc)?;
        for (&id, refs) in &self.paths {
            let invalid = || CadError::lossy_write_refused(format!("inconsistent new HATCH {id}"));
            let Some(e @ EntityType::Hatch(fill)) = doc.get_entity(id) else {
                return Err(invalid());
            };
            if index.verified_boundaries(doc, id).as_ref() != Some(&refs.iter().copied().collect())
                || refs.len() != fill.paths.len()
            {
                return Err(invalid());
            }
            for (i, (path, &h)) in fill.paths.iter().zip(refs).enumerate() {
                let boundary = doc.get_entity(h).ok_or_else(invalid)?;
                if path.boundary_handles != [h] {
                    return Err(invalid());
                }
                if let Some(original) = source {
                    let old = original.get_entity(h).ok_or_else(invalid)?;
                    if old.common().reactors != boundary.common().reactors
                        || !writeback::same_geometry_payload(old, boundary)
                    {
                        return Err(invalid());
                    }
                } else {
                    let mut expected = boundary_path_from_entity(boundary, i == 0)
                        .map_err(CadError::invalid_args)?;
                    expected.boundary_handles.push(h);
                    if path != &expected {
                        return Err(CadError::invalid_args(format!(
                            "new HATCH {id} no longer matches support {h}"
                        )));
                    }
                }
            }
            if let Some(original) = source {
                if !writeback::same_geometry_payload(
                    original.get_entity(id).ok_or_else(invalid)?,
                    e,
                ) {
                    return Err(invalid());
                }
            }
            crate::drawing::hatch_loop::verify_supports(doc, id)?;
        }
        Ok(())
    }

    pub(in crate::drawing) fn verify(
        &self,
        working: &CadDocument,
        read: &CadDocument,
    ) -> Result<(), CadError> {
        self.check(working, None)?;
        self.check(read, Some(working))
    }
}

pub(super) fn reconcile(
    original: &CadDocument,
    working: &CadDocument,
    batch: &mut Batch,
) -> Result<(), CadError> {
    if batch.new_hatches.paths.is_empty() {
        return Ok(());
    }
    batch.new_hatches.check(working, None)?;
    let mut expected = BTreeMap::new();
    for (&id, refs) in &batch.new_hatches.paths {
        for &h in refs {
            if let Some(old) = original.get_entity(h) {
                let reactors = expected
                    .entry(h)
                    .or_insert_with(|| old.common().reactors.clone());
                reactors.push(id);
            }
        }
    }
    for (h, reactors) in expected {
        let actual = working
            .get_entity(h)
            .ok_or_else(|| CadError::invalid_args("lost HATCH support"))?;
        if actual.common().reactors != reactors {
            return Err(CadError::invalid_args("conflicting HATCH reactor edit"));
        }
        if batch.modified.insert(h) {
            let mut old = original
                .get_entity(h)
                .ok_or_else(|| CadError::invalid_args("missing HATCH support"))?
                .clone();
            old.common_mut().reactors = reactors;
            old.common_mut().raw_record = None;
            if &old != actual {
                return Err(CadError::invalid_args("unintended HATCH support edit"));
            }
            batch.new_hatches.references.insert(h);
        }
    }
    batch.associations_updated = true;
    Ok(())
}
