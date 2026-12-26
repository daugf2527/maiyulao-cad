//! Direct parent and child queries include retired nodes. Unknown IDs never
//! fall back to matching geometry, and lookups do not modify the drawing.
use super::{prefix, scoped, CadDocument, CadError, FileVersion, Handle, Index};
use serde_json::{json, Value};

fn hex(id: u128) -> String {
    format!("{id:032x}")
}

impl Index {
    pub(crate) fn for_read(doc: &CadDocument, version: FileVersion) -> Result<Self, CadError> {
        Ok(Self::persisted(doc)?.unwrap_or_else(|| Self::from_version(version)))
    }

    pub(crate) fn summary(&self, h: Handle) -> Value {
        let id = self.id(h);
        self.info(id, h)
    }

    fn info(&self, id: u128, h: Handle) -> Value {
        let node = self.nodes.get(&id);
        let op = node.and_then(|n| n.op);
        let parents = node
            .into_iter()
            .flat_map(|n| &n.parents)
            .copied()
            .map(hex)
            .collect::<Vec<_>>();
        json!({
            "id":hex(id), "handle":format!("{:X}", h.value()),
            "op":op.map_or_else(|| json!("root"), |v|json!(v)),
            "parents":parents, "retired_by":node.and_then(|n|n.retired)
        })
    }

    pub(crate) fn lookup(
        &self,
        doc: &CadDocument,
        args: Option<&serde_json::Map<String, Value>>,
    ) -> Result<Value, CadError> {
        let args = args
            .filter(|a| a.len() == 1)
            .ok_or_else(|| CadError::invalid_args("lineage expects {handle} or {id}"))?;
        let (id, h) = if let Some(handle) = args.get("handle").and_then(Value::as_str) {
            let h = super::super::batch::handle(handle).map_err(CadError::invalid_args)?;
            if doc.get_entity(h).is_none() {
                return Ok(Value::Null);
            }
            (self.id(h), h)
        } else {
            let arg = args
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .ok_or_else(|| CadError::invalid_args("lineage requires a 32-digit hex id"))?;
            let id = u128::from_str_radix(arg, 16)
                .map_err(|_| CadError::invalid_args("invalid lineage id"))?;
            let h = self
                .nodes
                .get(&id)
                .map(|n| Handle::new(n.handle))
                .or_else(|| {
                    // The namespace mapping is its own inverse on nonzero IDs.
                    // A retired handle must never resolve to an implicit root.
                    let value = u64::try_from(scoped(prefix(self.root, 0), id)).ok()?;
                    let h = Handle::new(value);
                    (id != 0
                        && !h.is_null()
                        && !self.current.contains_key(&value)
                        && doc.get_entity(h).is_some())
                    .then_some(h)
                });
            let Some(h) = h else { return Ok(Value::Null) };
            (id, h)
        };
        let mut children = self
            .nodes
            .iter()
            .filter(|(_, n)| n.parents.contains(&id))
            .map(|(&child, _)| hex(child))
            .collect::<Vec<_>>();
        children.sort_unstable();
        let mut result = self.info(id, h);
        result["children"] = json!(children);
        Ok(result)
    }
}
