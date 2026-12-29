//! Dynamic INSERT metadata. Geometry still expands the referenced block record.
//!
//! Every lookup here may need an object's extension dictionary. When neither the
//! object nor the document saved that link, `CadDocument::extension_dictionary_handle`
//! walks every object of the drawing to find a dictionary owned by it. A caller that
//! resolves many INSERTs of one unchanged document passes that document's
//! `CadDocument::owned_dictionaries()` (built once) as `owned`, which answers that
//! last step from a map instead of a walk.

use crate::resolve_insert_block;
use acadrust::entities::Insert;
use acadrust::objects::{BlockEvaluationGraph, DynamicBlockData, DynamicBlockObject, ObjectType};
use acadrust::tables::BlockRecord;
use acadrust::xdata::XDataValue;
use acadrust::{CadDocument, Handle};
use std::collections::{HashMap, HashSet};

/// What one INSERT resolves to, read together so no step is taken twice.
#[derive(Clone, Copy, Default)]
pub struct DynamicInsert<'a> {
    /// The dynamic definition, or None for a static block.
    pub definition: Option<&'a BlockRecord>,
    /// The record parameters are read from: the dynamic definition, else the
    /// block record the INSERT names.
    pub record: Option<&'a BlockRecord>,
    /// The evaluation graph (`ACAD_ENHANCEDBLOCK`) of `record`.
    pub graph: Option<&'a BlockEvaluationGraph>,
}

/// Resolve the dynamic definition of this INSERT, returning None for a static block.
/// For repeated lookups, pass this document's `CadDocument::owned_dictionaries()`
/// to avoid scanning all objects for each INSERT without an explicit dictionary.
pub fn resolve_dynamic_definition<'a>(
    doc: &'a CadDocument,
    insert: &Insert,
    owned: Option<&HashMap<Handle, Handle>>,
) -> Option<&'a BlockRecord> {
    Resolution::of(doc, insert, owned).definition
}

/// [`resolve_dynamic_definition`] together with the record parameters are read
/// from and that record's evaluation graph. The graph a direct reference was
/// decided by is reused rather than looked up again.
pub fn resolve_dynamic_insert<'a>(
    doc: &'a CadDocument,
    insert: &Insert,
    owned: Option<&HashMap<Handle, Handle>>,
) -> DynamicInsert<'a> {
    let resolution = Resolution::of(doc, insert, owned);
    let record = resolution.definition.or(resolution.raw);
    let graph = match (record, resolution.raw_graph) {
        // The direct-reference step already read the graph of this very record.
        (Some(r), Some((handle, graph))) if r.handle == handle => graph,
        (Some(r), _) => dynamic_evaluation_graph(doc, r.handle, owned),
        (None, _) => None,
    };
    DynamicInsert {
        definition: resolution.definition,
        record,
        graph,
    }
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

/// `CadDocument::extension_dictionary_handle`, answered from `owned` when given.
pub fn extension_dictionary(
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

struct Resolution<'a> {
    definition: Option<&'a BlockRecord>,
    raw: Option<&'a BlockRecord>,
    /// The graph read for the raw record, when the direct-reference step ran.
    raw_graph: Option<(Handle, Option<&'a BlockEvaluationGraph>)>,
}

impl<'a> Resolution<'a> {
    fn of(doc: &'a CadDocument, insert: &Insert, owned: Option<&HashMap<Handle, Handle>>) -> Self {
        let raw_record = resolve_insert_block(doc, insert);
        let mut resolution = Self {
            definition: None,
            raw: raw_record,
            raw_graph: None,
        };
        let raw = raw_record.map(|r| r.handle);
        let native = doc.dynamic_definition_for_insert(insert.common.handle);
        // The native INSERT lookup also returns the raw record for static references.
        if let Some(handle) = native {
            if let Some(record) = doc
                .dynamic_block_definition(handle)
                .and_then(|h| record_by_handle(doc, h))
            {
                resolution.definition = Some(record);
                return resolution;
            }
            if Some(handle) != raw {
                if let Some(record) = record_by_handle(doc, handle) {
                    resolution.definition = Some(record);
                    return resolution;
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
                resolution.definition = Some(record);
                return resolution;
            }
        }

        if let Some(tag) = insert.common.extended_data.get_record("AcDbBlockRepBTag") {
            if let Some(record) = tag.values.iter().find_map(|value| match value {
                XDataValue::Handle(h) => record_by_handle(doc, *h),
                _ => None,
            }) {
                resolution.definition = Some(record);
                return resolution;
            }
        }

        let Some(raw) = raw else {
            return resolution;
        };
        // A direct reference to an unmodified dynamic definition is itself dynamic.
        // Decided by the same evaluation-graph test the enablers read parameters from.
        let graph = dynamic_evaluation_graph(doc, raw, owned);
        resolution.raw_graph = Some((raw, graph));
        if graph.is_some() {
            resolution.definition = record_by_handle(doc, raw);
            return resolution;
        }
        // Detached INSERTs may only have a link on the block record itself.
        if Some(raw) != native {
            resolution.definition = doc
                .dynamic_block_definition(raw)
                .and_then(|h| record_by_handle(doc, h));
        }
        resolution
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
