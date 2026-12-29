//! Dynamic INSERT metadata. Geometry still expands the referenced block record.

use crate::resolve_insert_block;
use acadrust::entities::Insert;
use acadrust::objects::{BlockEvaluationGraph, DynamicBlockData, DynamicBlockObject, ObjectType};
use acadrust::tables::BlockRecord;
use acadrust::xdata::XDataValue;
use acadrust::{CadDocument, Handle};
use std::collections::{HashMap, HashSet};

/// The dynamic definition of one INSERT and the evaluation graph that goes with it,
/// resolved together so the graph of a definition is looked up at most once.
#[derive(Clone, Copy, Debug, Default)]
pub struct DynamicInsert<'a> {
    /// The dynamic definition, or None for a static INSERT.
    pub definition: Option<&'a BlockRecord>,
    /// The record the INSERT's metadata is read from: `definition`, else the
    /// block record the INSERT names.
    pub record: Option<&'a BlockRecord>,
    /// `ACAD_ENHANCEDBLOCK` evaluation graph of `record`.
    pub graph: Option<&'a BlockEvaluationGraph>,
}

/// Resolve the dynamic definition of this INSERT, returning None for a static block.
///
/// With `owned` None, an INSERT or definition that saved no extension dictionary
/// handle costs a walk over every object (`CadDocument::extension_dictionary_handle`).
/// Callers that look up more than one INSERT of a document pass that document's
/// `CadDocument::owned_dictionaries()`, built once.
pub fn resolve_dynamic_definition<'a>(
    doc: &'a CadDocument,
    insert: &Insert,
    owned: Option<&HashMap<Handle, Handle>>,
) -> Option<&'a BlockRecord> {
    resolve(doc, insert, owned).definition
}

/// [`resolve_dynamic_definition`] together with the evaluation graph of the
/// resolved record, reusing the graph the resolution already looked up.
/// `owned` is the document's `CadDocument::owned_dictionaries()`.
pub fn resolve_dynamic_insert<'a>(
    doc: &'a CadDocument,
    insert: &Insert,
    owned: &HashMap<Handle, Handle>,
) -> DynamicInsert<'a> {
    let resolved = resolve(doc, insert, Some(owned));
    let record = resolved.definition.or(resolved.raw);
    let graph = match (record, resolved.raw_graph) {
        (Some(record), Some(raw_graph))
            if resolved.raw.is_some_and(|raw| raw.handle == record.handle) =>
        {
            raw_graph
        }
        (Some(record), _) => dynamic_evaluation_graph(doc, record.handle, Some(owned)),
        (None, _) => None,
    };
    DynamicInsert {
        definition: resolved.definition,
        record,
        graph,
    }
}

/// What one resolution found, including the raw record's graph when it was looked up.
struct Resolved<'a> {
    definition: Option<&'a BlockRecord>,
    raw: Option<&'a BlockRecord>,
    /// `Some(graph)` once the graph of `raw` has been looked up.
    raw_graph: Option<Option<&'a BlockEvaluationGraph>>,
}

fn resolve<'a>(
    doc: &'a CadDocument,
    insert: &Insert,
    owned: Option<&HashMap<Handle, Handle>>,
) -> Resolved<'a> {
    let raw_record = resolve_insert_block(doc, insert);
    let raw = raw_record.map(|r| r.handle);
    let found = |definition: &'a BlockRecord| Resolved {
        definition: Some(definition),
        raw: raw_record,
        raw_graph: None,
    };
    let native = doc.dynamic_definition_for_insert(insert.common.handle);
    // The native INSERT lookup also returns the raw record for static references.
    if let Some(handle) = native {
        if let Some(record) = doc
            .dynamic_block_definition(handle)
            .and_then(|h| record_by_handle(doc, h))
        {
            return found(record);
        }
        if Some(handle) != raw {
            if let Some(record) = record_by_handle(doc, handle) {
                return found(record);
            }
        }
    }

    // Some inputs carry only the object tree, without the native representation index.
    let root = insert
        .common
        .xdictionary_handle
        .or_else(|| extension_dictionary(doc, insert.common.handle, owned));
    if let Some(root) = root {
        if let Some(record) = representation(doc, root, 0, &mut HashSet::new()) {
            return found(record);
        }
    }

    if let Some(tag) = insert.common.extended_data.get_record("AcDbBlockRepBTag") {
        if let Some(record) = tag.values.iter().find_map(|value| match value {
            XDataValue::Handle(h) => record_by_handle(doc, *h),
            _ => None,
        }) {
            return found(record);
        }
    }

    let Some(raw) = raw else {
        return Resolved {
            definition: None,
            raw: None,
            raw_graph: None,
        };
    };
    // A direct reference to an unmodified dynamic definition is itself dynamic.
    // Decided by the same evaluation-graph test the enablers read parameters from.
    let graph = dynamic_evaluation_graph(doc, raw, owned);
    let definition = if graph.is_some() {
        record_by_handle(doc, raw)
    } else if Some(raw) == native {
        // Detached INSERTs may only have a link on the block record itself.
        None
    } else {
        doc.dynamic_block_definition(raw)
            .and_then(|h| record_by_handle(doc, h))
    };
    Resolved {
        definition,
        raw: raw_record,
        raw_graph: Some(graph),
    }
}

/// The evaluation graph (`ACAD_ENHANCEDBLOCK`) that makes `definition` a dynamic
/// block definition, or None for a static block record.
///
/// `CadDocument::is_dynamic_block` reads a DWG record's dictionary only through the
/// handle the record itself saved; a dictionary found only by its owner is missed.
/// This also follows the owner (`owned` when given, else a walk over every object),
/// so every caller that asks whether a definition is dynamic gets the same answer.
pub fn dynamic_evaluation_graph<'a>(
    doc: &'a CadDocument,
    definition: Handle,
    owned: Option<&HashMap<Handle, Handle>>,
) -> Option<&'a BlockEvaluationGraph> {
    let root = extension_dictionary(doc, definition, owned)?;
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

/// `owner`'s extension dictionary, answered from `owned` when the caller built it.
fn extension_dictionary(
    doc: &CadDocument,
    owner: Handle,
    owned: Option<&HashMap<Handle, Handle>>,
) -> Option<Handle> {
    if owner.is_null() {
        return None;
    }
    match owned {
        Some(index) => doc.extension_dictionary_handle_in(owner, index),
        None => doc.extension_dictionary_handle(owner),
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
