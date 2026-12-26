//! The inverse of the sparse journal mapping. History can reference a retired
//! handle, but selecting geometry must never follow it to its next occupant.
use super::{prefix, scoped, CadDocument, CadError, FileVersion, Handle, Index};

impl Index {
    pub(crate) fn for_read(doc: &CadDocument, version: FileVersion) -> Result<Self, CadError> {
        Ok(Self::persisted(doc)?.unwrap_or_else(|| Self::from_version(version)))
    }

    pub(super) fn resolve(
        &self,
        doc: &CadDocument,
        text: &str,
    ) -> Result<Option<(u128, Handle)>, CadError> {
        if text.len() != 32 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(CadError::invalid_args("lineage requires a 32-digit hex id"));
        }
        let id = u128::from_str_radix(text, 16)
            .map_err(|_| CadError::invalid_args("invalid lineage id"))?;
        if let Some(node) = self.nodes.get(&id) {
            return Ok(Some((id, Handle::new(node.handle))));
        }
        let Ok(value) = u64::try_from(scoped(prefix(self.root, 0), id)) else {
            return Ok(None);
        };
        let h = Handle::new(value);
        Ok((id != 0
            && !h.is_null()
            && !self.current.contains_key(&value)
            && doc.get_entity(h).is_some())
        .then_some((id, h)))
    }

    pub(crate) fn live_handle(&self, doc: &CadDocument, id: &str) -> Result<Handle, CadError> {
        let Some((key, handle)) = self.resolve(doc, id)? else {
            return Err(CadError::stale_source(
                "unknown lineage ID for this drawing",
            ));
        };
        if self.nodes.get(&key).is_some_and(|n| n.retired.is_some()) {
            return Err(CadError::stale_source(
                "retired lineage ID, check doc.lineage({id}) for successors",
            ));
        }
        Ok(handle)
    }
}
