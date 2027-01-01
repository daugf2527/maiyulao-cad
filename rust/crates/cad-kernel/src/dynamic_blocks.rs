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
/// in-memory or DXF document the `CadDocument::dynamic_block_definition` step of
/// [`block_record_definition`] walks every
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
    /// An index whose owner-to-dictionary table is `owned`, this document's
    /// `CadDocument::owned_dictionaries()` already built by the caller. Every
    /// extension-dictionary lookup through the index is answered from `owned` alone.
    pub fn with_owned_dictionaries(owned: HashMap<Handle, Handle>) -> Self {
        Self {
            owned: OnceCell::from(owned),
            ..Self::default()
        }
    }

    /// `CadDocument::extension_dictionary_handle` without its walk over every object.
    pub fn extension_dictionary(&self, doc: &CadDocument, owner: Handle) -> Option<Handle> {
        let owned = self.owned.get_or_init(|| doc.owned_dictionaries());
        doc.extension_dictionary_handle_in(owner, owned)
    }

    /// [`block_record_definition`], asked once per block record.
    fn linked_definition(&self, doc: &CadDocument, block: Handle) -> Option<Handle> {
        let known = self.linked.borrow().get(&block).copied();
        if let Some(definition) = known {
            return definition;
        }
        let definition = block_record_definition(doc, block, Some(self));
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

/// The dynamic definition block record `block` is or stands for, or None for a
/// static record. Decided by [`dynamic_evaluation_graph`] (so a DWG definition whose
/// `ACAD_ENHANCEDBLOCK` dictionary is found only by its owner counts), then the
/// record's own `AcDbBlockRepBTag`, then the native link: the same answer INSERT
/// resolution, inspect and the block-definition export give. Use it, not
/// `CadDocument::is_dynamic_block`, wherever a block record is asked whether it is
/// dynamic.
pub fn block_record_dynamic_definition(
    doc: &CadDocument,
    block: Handle,
    index: Option<&DynamicBlockIndex>,
) -> Option<Handle> {
    if block.is_null() {
        return None;
    }
    linked_definition(doc, block, index)
}

fn linked_definition(
    doc: &CadDocument,
    block: Handle,
    index: Option<&DynamicBlockIndex>,
) -> Option<Handle> {
    match index {
        Some(index) => index.linked_definition(doc, block),
        None => block_record_definition(doc, block, None),
    }
}

/// The dynamic definition block record `block` stands for: `block` itself when it
/// is one, else the definition its own `AcDbBlockRepBTag` names (an evaluated
/// anonymous `*U` record), else what `CadDocument::dynamic_block_definition` links.
///
/// `CadDocument::dynamic_block_definition` accepts a tagged definition only when
/// `CadDocument::is_dynamic_block` does, which for a DWG record reads the dictionary
/// handle the record saved and misses one found only by its owner. Both the record
/// and every tag target are therefore decided here by [`dynamic_evaluation_graph`],
/// the test the direct-reference step and the enablers already use; the native
/// lookup, through [`crate::expander::resolve_dynamic_block_definition`], stays as
/// the last step for what only it reaches (a tag held only as verbatim DWG EED, or
/// the INSERT walk of an in-memory or DXF document that can hold a link).
fn block_record_definition(
    doc: &CadDocument,
    block: Handle,
    index: Option<&DynamicBlockIndex>,
) -> Option<Handle> {
    if dynamic_evaluation_graph(doc, block, index).is_some() {
        return Some(block);
    }
    // A DWG read decodes a record's EED into `object_xdata`, as a DXF read does.
    let tagged = doc
        .object_xdata(block)
        .and_then(|xdata| xdata.get_record("AcDbBlockRepBTag"))
        .and_then(|tag| {
            tag.values.iter().find_map(|value| match value {
                XDataValue::Handle(h) => dynamic_evaluation_graph(doc, *h, index).map(|_| *h),
                _ => None,
            })
        });
    // The native lookup walks every entity of a DXF or in-memory document; the
    // expander's gate keeps that walk to the inputs where it can link something.
    tagged.or_else(|| crate::expander::resolve_dynamic_block_definition(doc, block))
}

/// What one INSERT resolves to, gathered in one pass so no lookup runs twice.
#[derive(Clone, Copy, Default)]
pub struct DynamicInsert<'a> {
    /// The dynamic definition, or None for a static block.
    pub definition: Option<&'a BlockRecord>,
    /// The record parameters are read from: the dynamic definition, else the block
    /// record the INSERT names.
    pub record: Option<&'a BlockRecord>,
    /// The evaluation graph (`ACAD_ENHANCEDBLOCK`) of `record`.
    pub graph: Option<&'a BlockEvaluationGraph>,
}

/// Resolve the dynamic definition of this INSERT, returning None for a static block.
/// For repeated lookups over one document, pass one [`DynamicBlockIndex`] for all of them.
pub fn resolve_dynamic_definition<'a>(
    doc: &'a CadDocument,
    insert: &Insert,
    index: Option<&DynamicBlockIndex>,
) -> Option<&'a BlockRecord> {
    resolve(doc, insert, index).definition
}

/// [`resolve_dynamic_definition`] together with the record parameters are read from
/// and that record's [`dynamic_evaluation_graph`].
///
/// A direct reference is decided by the graph of the record it names; that graph is
/// handed on rather than looked up a second time.
pub fn resolve_dynamic_insert<'a>(
    doc: &'a CadDocument,
    insert: &Insert,
    index: Option<&DynamicBlockIndex>,
) -> DynamicInsert<'a> {
    let Resolved {
        definition,
        raw,
        raw_graph,
    } = resolve(doc, insert, index);
    let record = definition.or(raw);
    let graph = match (record, raw.zip(raw_graph)) {
        (Some(record), Some((raw, graph))) if record.handle == raw.handle => graph,
        (Some(record), _) => dynamic_evaluation_graph(doc, record.handle, index),
        (None, _) => None,
    };
    DynamicInsert {
        definition,
        record,
        graph,
    }
}

struct Resolved<'a> {
    definition: Option<&'a BlockRecord>,
    /// The block record the INSERT names.
    raw: Option<&'a BlockRecord>,
    /// The graph of `raw`, when the direct-reference step read it.
    raw_graph: Option<Option<&'a BlockEvaluationGraph>>,
}

fn resolve<'a>(
    doc: &'a CadDocument,
    insert: &Insert,
    index: Option<&DynamicBlockIndex>,
) -> Resolved<'a> {
    let raw_record = resolve_insert_block(doc, insert);
    let raw = raw_record.map(|r| r.handle);
    let native = doc.dynamic_definition_for_insert(insert.common.handle);
    let by_handle = move |handle: Handle| record_by_handle(doc, handle, index);
    let found = |definition: &'a BlockRecord| Resolved {
        definition: Some(definition),
        raw: raw_record,
        raw_graph: None,
    };
    // The native INSERT lookup also returns the raw record for static references.
    if let Some(handle) = native {
        if let Some(record) = linked_definition(doc, handle, index).and_then(by_handle) {
            return found(record);
        }
        if Some(handle) != raw {
            if let Some(record) = by_handle(handle) {
                return found(record);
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
            return found(record);
        }
    }

    if let Some(tag) = insert.common.extended_data.get_record("AcDbBlockRepBTag") {
        if let Some(record) = tag.values.iter().find_map(|value| match value {
            XDataValue::Handle(h) => by_handle(*h),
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
    let graph = dynamic_evaluation_graph(doc, raw, index);
    let definition = if graph.is_some() {
        by_handle(raw)
    } else if Some(raw) == native {
        // Detached INSERTs may only have a link on the block record itself.
        None
    } else {
        linked_definition(doc, raw, index).and_then(by_handle)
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
