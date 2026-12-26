//! Direct parent and child queries include retired nodes. Unknown IDs never
//! fall back to matching geometry, and lookups do not modify the drawing.
use super::{CadDocument, CadError, Handle, Index};
use serde_json::{json, Value};

fn hex(id: u128) -> String {
    format!("{id:032x}")
}

impl Index {
    pub(crate) fn summary(&self, common: &acadrust::entities::EntityCommon) -> Value {
        self.info(self.id(common.handle), common.handle, Some(common))
    }

    fn info(
        &self,
        id: u128,
        h: Handle,
        common: Option<&acadrust::entities::EntityCommon>,
    ) -> Value {
        let node = self.nodes.get(&id);
        let op = node.and_then(|n| n.op);
        let parents = node
            .into_iter()
            .flat_map(|n| &n.parents)
            .copied()
            .map(hex)
            .collect::<Vec<_>>();
        let mut result = json!({
            "id":hex(id), "handle":format!("{:X}", h.value()),
            "op":op.map_or_else(|| json!("root"), |v|json!(v)),
            "parents":parents, "retired_by":node.and_then(|n|n.retired)
        });
        if let Some(sources) = self.sources.get(&id) {
            result["pdf_origins"] = json!(sources.origins);
            result["unmarked_inputs"] = json!(sources.unmarked_inputs);
        } else if let Some(origin) = common.and_then(cad_kernel::origin::saved) {
            result["pdf_origins"] = json!([origin]);
            result["unmarked_inputs"] = json!(0);
        }
        result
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
                .ok_or_else(|| CadError::invalid_args("lineage requires a 32-digit hex id"))?;
            let Some(row) = self.resolve(doc, arg)? else {
                return Ok(Value::Null);
            };
            row
        };
        let mut children = self
            .nodes
            .iter()
            .filter(|(_, n)| n.parents.contains(&id))
            .map(|(&child, _)| hex(child))
            .collect::<Vec<_>>();
        children.sort_unstable();
        // A retired ID cannot claim the marks of the next occupant of its handle.
        let common = doc
            .get_entity(h)
            .filter(|_| self.id(h) == id)
            .map(|e| e.common());
        let mut result = self.info(id, h, common);
        result["children"] = json!(children);
        Ok(result)
    }
}
