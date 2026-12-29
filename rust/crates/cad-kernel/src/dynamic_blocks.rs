//! Dynamic INSERT metadata. Geometry still expands the referenced block record.

use crate::resolve_insert_block;
use acadrust::entities::Insert;
use acadrust::objects::{BlockEvaluationGraph, DynamicBlockData, DynamicBlockObject, ObjectType};
use acadrust::tables::BlockRecord;
use acadrust::xdata::XDataValue;
use acadrust::{CadDocument, Handle};
use std::collections::{HashMap, HashSet};

/// Resolve the dynamic definition of this INSERT, returning None for a static block.
/// For repeated lookups, pass this document's `CadDocument::owned_dictionaries()`
/// to avoid scanning all objects for each INSERT without an explicit dictionary.
pub fn resolve_dynamic_definition<'a>(
    doc: &'a CadDocument,
    insert: &Insert,
    owned: Option<&HashMap<Handle, Handle>>,
) -> Option<&'a BlockRecord> {
    let raw = resolve_insert_block(doc, insert).map(|r| r.handle);
    let native = doc.dynamic_definition_for_insert(insert.common.handle);
    // The native INSERT lookup also returns the raw record for static references.
    if let Some(handle) = native {
        if let Some(record) = doc
            .dynamic_block_definition(handle)
            .and_then(|h| record_by_handle(doc, h))
        {
            return Some(record);
        }
        if Some(handle) != raw {
            if let Some(record) = record_by_handle(doc, handle) {
                return Some(record);
            }
        }
    }

    // Some inputs carry only the object tree, without the native representation index.
    let root = insert.common.xdictionary_handle.or_else(|| {
        let owner = insert.common.handle;
        match owned {
            Some(index) => doc.extension_dictionary_handle_in(owner, index),
            None => doc.extension_dictionary_handle(owner),
        }
    });
    if let Some(root) = root {
        if let Some(record) = representation(doc, root, 0, &mut HashSet::new()) {
            return Some(record);
        }
    }

    if let Some(tag) = insert.common.extended_data.get_record("AcDbBlockRepBTag") {
        if let Some(record) = tag.values.iter().find_map(|value| match value {
            XDataValue::Handle(h) => record_by_handle(doc, *h),
            _ => None,
        }) {
            return Some(record);
        }
    }

    let raw = raw?;
    // A direct reference to an unmodified dynamic definition is itself dynamic.
    // Decided by the same evaluation-graph test the enablers read parameters from.
    if dynamic_evaluation_graph(doc, raw, owned).is_some() {
        return record_by_handle(doc, raw);
    }
    // Detached INSERTs may only have a link on the block record itself.
    if Some(raw) == native {
        return None;
    }
    doc.dynamic_block_definition(raw)
        .and_then(|h| record_by_handle(doc, h))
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
    owned: Option<&HashMap<Handle, Handle>>,
) -> Option<&'a BlockEvaluationGraph> {
    if definition.is_null() {
        return None;
    }
    let root = match owned {
        Some(index) => doc.extension_dictionary_handle_in(definition, index),
        None => doc.extension_dictionary_handle(definition),
    }?;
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

fn record_by_handle(doc: &CadDocument, handle: Handle) -> Option<&BlockRecord> {
    if handle.is_null() {
        return None;
    }
    doc.block_records
        .iter()
        .find(|r| r.handle == handle && !r.name.trim().is_empty())
}

fn representation<'a>(
    doc: &'a CadDocument,
    handle: Handle,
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
        }) => return record_by_handle(doc, rep.block),
        ObjectType::Dictionary(d) => &d.entries,
        ObjectType::DictionaryWithDefault(d) => &d.entries,
        _ => return None,
    };
    entries
        .iter()
        .find_map(|(_, h)| representation(doc, *h, depth + 1, visited))
}
