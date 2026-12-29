//! Dynamic INSERT metadata. Geometry still expands the referenced block record.

use crate::resolve_insert_block;
use acadrust::entities::Insert;
use acadrust::objects::{BlockEvaluationGraph, DynamicBlockData, DynamicBlockObject, ObjectType};
use acadrust::tables::BlockRecord;
use acadrust::xdata::XDataValue;
use acadrust::{CadDocument, Handle};
use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet};

/// Document-wide lookups for resolving every INSERT of one drawing.
///
/// Without it, each INSERT that carries no extension-dictionary handle makes
/// `CadDocument::extension_dictionary_handle` walk every object, and on an
/// in-memory or DXF document `CadDocument::dynamic_block_definition` walks every
/// entity, so resolving all INSERTs grows with INSERTs times objects. The index
/// answers both from tables gathered once, on first use.
///
/// It is filled from the document passed to the first call that needs it: use
/// one index per document, and only while that document is unchanged.
#[derive(Default)]
pub struct DynamicBlockIndex {
    owned: OnceCell<HashMap<Handle, Handle>>,
    records: OnceCell<HashMap<Handle, String>>,
    linked: RefCell<HashMap<Handle, Option<Handle>>>,
}

impl DynamicBlockIndex {
    /// `CadDocument::extension_dictionary_handle` without its walk over every object.
    pub fn extension_dictionary(&self, doc: &CadDocument, owner: Handle) -> Option<Handle> {
        let owned = self.owned.get_or_init(|| doc.owned_dictionaries());
        doc.extension_dictionary_handle_in(owner, owned)
    }

    /// `CadDocument::dynamic_block_definition`, asked once per block record.
    fn linked_definition(&self, doc: &CadDocument, block: Handle) -> Option<Handle> {
        let known = self.linked.borrow().get(&block).copied();
        if let Some(definition) = known {
            return definition;
        }
        let definition = doc.dynamic_block_definition(block);
        self.linked.borrow_mut().insert(block, definition);
        definition
    }

    fn record<'a>(&self, doc: &'a CadDocument, handle: Handle) -> Option<&'a BlockRecord> {
        let names = self.records.get_or_init(|| {
            doc.block_records
                .iter()
                .map(|r| (r.handle, r.name.clone()))
                .collect()
        });
        let name = names.get(&handle)?;
        // Names may compare loosely in the table; the handle decides.
        doc.block_records
            .get(name)
            .filter(|r| r.handle == handle)
            .or_else(|| doc.block_records.iter().find(|r| r.handle == handle))
    }
}

/// The extension dictionary of `owner`, through `index` when one is given.
pub fn owner_extension_dictionary(
    doc: &CadDocument,
    owner: Handle,
    index: Option<&DynamicBlockIndex>,
) -> Option<Handle> {
    match index {
        Some(index) => index.extension_dictionary(doc, owner),
        None => doc.extension_dictionary_handle(owner),
    }
}

fn linked_definition(
    doc: &CadDocument,
    block: Handle,
    index: Option<&DynamicBlockIndex>,
) -> Option<Handle> {
    match index {
        Some(index) => index.linked_definition(doc, block),
        None => doc.dynamic_block_definition(block),
    }
}

/// Resolve the dynamic definition of this INSERT, returning None for a static block.
/// For repeated lookups over one document, pass one [`DynamicBlockIndex`] for all of them.
pub fn resolve_dynamic_definition<'a>(
    doc: &'a CadDocument,
    insert: &Insert,
    index: Option<&DynamicBlockIndex>,
) -> Option<&'a BlockRecord> {
    let raw = resolve_insert_block(doc, insert).map(|r| r.handle);
    let native = doc.dynamic_definition_for_insert(insert.common.handle);
    let by_handle = move |handle: Handle| record_by_handle(doc, handle, index);
    // The native INSERT lookup also returns the raw record for static references.
    if let Some(handle) = native {
        if let Some(record) = linked_definition(doc, handle, index).and_then(by_handle) {
            return Some(record);
        }
        if Some(handle) != raw {
            if let Some(record) = by_handle(handle) {
                return Some(record);
            }
        }
    }

    // Some inputs carry only the object tree, without the native representation index.
    let root = insert
        .common
        .xdictionary_handle
        .or_else(|| owner_extension_dictionary(doc, insert.common.handle, index));
    if let Some(root) = root {
        if let Some(record) = representation(doc, root, index, 0, &mut HashSet::new()) {
            return Some(record);
        }
    }

    if let Some(tag) = insert.common.extended_data.get_record("AcDbBlockRepBTag") {
        if let Some(record) = tag.values.iter().find_map(|value| match value {
            XDataValue::Handle(h) => by_handle(*h),
            _ => None,
        }) {
            return Some(record);
        }
    }

    let raw = raw?;
    // A direct reference to an unmodified dynamic definition is itself dynamic.
    // Decided by the same evaluation-graph test the enablers read parameters from.
    if dynamic_evaluation_graph(doc, raw, index).is_some() {
        return by_handle(raw);
    }
    // Detached INSERTs may only have a link on the block record itself.
    if Some(raw) == native {
        return None;
    }
    linked_definition(doc, raw, index).and_then(by_handle)
}

/// The evaluation graph (`ACAD_ENHANCEDBLOCK`) that makes `definition` a dynamic
/// block definition, or None for a static block record.
///
/// `CadDocument::is_dynamic_block` reads a DWG record's dictionary only through the
/// handle the record itself saved; a dictionary found only by its owner is missed.
/// This also follows `CadDocument::extension_dictionary_handle`, so every caller
/// that asks whether a definition is dynamic gets the same answer.
pub fn dynamic_evaluation_graph<'a>(
    doc: &'a CadDocument,
    definition: Handle,
    index: Option<&DynamicBlockIndex>,
) -> Option<&'a BlockEvaluationGraph> {
    if definition.is_null() {
        return None;
    }
    let root = owner_extension_dictionary(doc, definition, index)?;
    let ObjectType::Dictionary(dictionary) = doc.objects.get(&root)? else {
        return None;
    };
    let node = dictionary.get("ACAD_ENHANCEDBLOCK")?;
    match doc.objects.get(&node)? {
        ObjectType::DynamicBlock(DynamicBlockObject {
            data: DynamicBlockData::EvaluationGraph(graph),
            ..
        }) => Some(graph),
        _ => None,
    }
}

fn record_by_handle<'a>(
    doc: &'a CadDocument,
    handle: Handle,
    index: Option<&DynamicBlockIndex>,
) -> Option<&'a BlockRecord> {
    if handle.is_null() {
        return None;
    }
    let record = match index {
        Some(index) => index.record(doc, handle),
        None => doc.block_records.iter().find(|r| r.handle == handle),
    }?;
    (record.handle == handle && !record.name.trim().is_empty()).then_some(record)
}

fn representation<'a>(
    doc: &'a CadDocument,
    handle: Handle,
    index: Option<&DynamicBlockIndex>,
    depth: usize,
    visited: &mut HashSet<Handle>,
) -> Option<&'a BlockRecord> {
    if depth > 8 || !visited.insert(handle) {
        return None;
    }
    let entries = match doc.objects.get(&handle)? {
        ObjectType::DynamicBlock(DynamicBlockObject {
            data: DynamicBlockData::Representation(rep),
            ..
        }) => return record_by_handle(doc, rep.block, index),
        ObjectType::Dictionary(d) => &d.entries,
        ObjectType::DictionaryWithDefault(d) => &d.entries,
        _ => return None,
    };
    entries
        .iter()
        .find_map(|(_, h)| representation(doc, *h, index, depth + 1, visited))
}
