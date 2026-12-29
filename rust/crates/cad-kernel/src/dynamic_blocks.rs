//! Dynamic INSERT metadata. Geometry still expands the referenced block record.

use crate::resolve_insert_block;
use acadrust::entities::Insert;
use acadrust::objects::{DynamicBlockData, DynamicBlockObject, ObjectType};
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

    // Detached INSERTs may only have a link on the block record itself.
    raw.filter(|h| Some(*h) != native)
        .and_then(|h| doc.dynamic_block_definition(h))
        .and_then(|h| record_by_handle(doc, h))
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
