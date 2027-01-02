//! Dynamic INSERT metadata. Geometry still expands the referenced block record.

use crate::resolve_insert_block;
use acadrust::entities::Insert;
use acadrust::objects::{BlockEvaluationGraph, DynamicBlockData, DynamicBlockObject, ObjectType};
use acadrust::tables::BlockRecord;
use acadrust::xdata::XDataValue;
use acadrust::{CadDocument, Handle};
use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;

/// Document-wide lookups for resolving every INSERT of one drawing.
///
/// Without it, each INSERT that carries no extension-dictionary handle makes
/// `CadDocument::extension_dictionary_handle` walk every object, and on an
/// in-memory or DXF document the `CadDocument::dynamic_block_definition` step of
/// [`block_record_definition`] walks every
/// entity, so resolving all INSERTs grows with INSERTs times objects. The index
/// answers both from tables gathered once, on first use.
///
/// It also keeps what each INSERT of the document resolved to. A scene walk
/// visits a nested INSERT once per placement of every block that holds it, so a
/// drawing whose blocks are placed many times asks for the same few INSERTs over
/// and over; each is resolved once.
///
/// It is filled from the document passed to the first call that needs it: use
/// one index per document, and only while that document is unchanged.
#[derive(Default)]
pub struct DynamicBlockIndex {
    owned: OnceCell<HashMap<Handle, Handle>>,
    records: OnceCell<HashMap<Handle, String>>,
    linked: RefCell<HashMap<Handle, Option<Handle>>>,
    /// The dynamic definition each INSERT entity of the document resolved to.
    inserts: RefCell<HashMap<Handle, Option<Handle>>>,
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

    /// [`resolve_uncached`] for `insert`, asked once per INSERT entity of `doc`.
    ///
    /// Only the document's own entity is remembered, found by its handle: a copy of
    /// an INSERT (or one outside the document) may carry another name or links
    /// under the same handle, so it is resolved afresh every time.
    fn resolve<'a>(&self, doc: &'a CadDocument, insert: &Insert) -> Resolved<'a> {
        let key = insert.common.handle;
        let own = !key.is_null()
            && doc
                .get_entity(key)
                .and_then(crate::expander::as_insert)
                .is_some_and(|entity| std::ptr::eq(entity, insert));
        if !own {
            return resolve_uncached(doc, insert, Some(self));
        }
        let known = self.inserts.borrow().get(&key).copied();
        if let Some(definition) = known {
            return Resolved {
                definition: definition.and_then(|h| record_by_handle(doc, h, Some(self))),
                raw: resolve_insert_block(doc, insert),
                raw_graph: None,
            };
        }
        let resolved = resolve_uncached(doc, insert, Some(self));
        self.inserts
            .borrow_mut()
            .insert(key, resolved.definition.map(|r| r.handle));
        resolved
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
/// resolution and inspect give. Use it, not `CadDocument::is_dynamic_block`, wherever
/// a block record is asked whether it is dynamic or stands for a dynamic definition
/// (the edit gates). To ask only whether the record is itself a definition, as the
/// block-definition export's `is_dynamic_block` field does (an evaluated `*U`
/// representation is not one), use [`dynamic_evaluation_graph`] alone.
///
/// Either answer only decides "dynamic"; the parameters are still read by
/// `CadDocument::dynamic_block_properties`, which for a DWG definition misses a
/// graph found only by its owner and returns none for it.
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
    match index {
        Some(index) => index.resolve(doc, insert),
        None => resolve_uncached(doc, insert, None),
    }
}

fn resolve_uncached<'a>(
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
        if let Some(record) = representation(doc, root, index) {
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

/// The key, in an INSERT's extension dictionary, of its saved representation.
const REPRESENTATION_KEY: &str = "AcDbBlockRepresentation";

/// The block record an INSERT's saved representation names, read from `root`, the
/// INSERT's extension dictionary: its `AcDbBlockRepresentation` entry is the
/// representation data itself, or a dictionary holding it as a direct child (with
/// the `AppDataCache` of parameter values beside it).
///
/// Each step must be owned by the one before it, and no other entry is followed:
/// a dictionary reached by an unrelated key, a soft entry into a shared subgraph,
/// or a chain nested deeper is never searched. The lookup reads at most the
/// entries of one dictionary, however the INSERT's dictionaries are linked.
fn representation<'a>(
    doc: &'a CadDocument,
    root: Handle,
    index: Option<&DynamicBlockIndex>,
) -> Option<&'a BlockRecord> {
    let entry = dictionary_entries(doc, root)?
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(REPRESENTATION_KEY))
        .map(|(_, h)| *h)
        .filter(|h| doc.object_owner(*h) == Some(root))?;
    let block = represented_block(doc, entry).or_else(|| {
        dictionary_entries(doc, entry)?
            .iter()
            .filter(|(_, child)| doc.object_owner(*child) == Some(entry))
            .find_map(|(_, child)| represented_block(doc, *child))
    })?;
    record_by_handle(doc, block, index)
}

/// The entries of dictionary `handle`, or None when it is not a dictionary.
fn dictionary_entries(doc: &CadDocument, handle: Handle) -> Option<&[(String, Handle)]> {
    match doc.objects.get(&handle)? {
        ObjectType::Dictionary(d) => Some(d.entries.as_slice()),
        ObjectType::DictionaryWithDefault(d) => Some(d.entries.as_slice()),
        _ => None,
    }
}

/// The block representation data object `handle` names, when it is one.
fn represented_block(doc: &CadDocument, handle: Handle) -> Option<Handle> {
    match doc.objects.get(&handle)? {
        ObjectType::DynamicBlock(DynamicBlockObject {
            data: DynamicBlockData::Representation(rep),
            ..
        }) => (!rep.block.is_null()).then_some(rep.block),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::EntityType;
    use acadrust::objects::{BlockRepresentationData, Dictionary};
    use acadrust::types::Vector3;

    fn add_record(doc: &mut CadDocument, name: &str, anonymous: bool) -> Handle {
        let mut record = BlockRecord::new(name);
        record.handle = doc.allocate_handle();
        record.flags.anonymous = anonymous;
        let handle = record.handle;
        doc.block_records.add(record).unwrap();
        handle
    }

    fn put_dictionary(doc: &mut CadDocument, handle: Handle, owner: Handle, entries: &[(&str, Handle)]) {
        let mut dict = Dictionary::new();
        dict.handle = handle;
        dict.owner = owner;
        for (key, value) in entries {
            dict.add_entry(*key, *value);
        }
        doc.objects.insert(handle, ObjectType::Dictionary(dict));
    }

    fn put_representation(doc: &mut CadDocument, handle: Handle, owner: Handle, block: Handle) {
        doc.objects.insert(
            handle,
            ObjectType::DynamicBlock(DynamicBlockObject {
                handle,
                owner,
                data: DynamicBlockData::Representation(BlockRepresentationData { flags: 0, block }),
                ..Default::default()
            }),
        );
    }

    /// An INSERT of `*U1` whose extension dictionary is `xdict` (not yet filled).
    fn add_insert(doc: &mut CadDocument, xdict: Handle) -> Handle {
        let mut insert = Insert::new("*U1", Vector3::ZERO);
        insert.common.xdictionary_handle = Some(xdict);
        doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap()
    }

    fn insert_of(doc: &CadDocument, handle: Handle) -> &Insert {
        doc.get_entity(handle).and_then(crate::expander::as_insert).unwrap()
    }

    fn definition_name(doc: &CadDocument, insert: &Insert, index: Option<&DynamicBlockIndex>) -> Option<String> {
        resolve_dynamic_definition(doc, insert, index).map(|r| r.name.clone())
    }

    #[test]
    fn representation_is_read_only_through_the_owned_representation_entry() {
        // No `block_representations` and no tags: only the object tree can link `*U1`.
        let mut doc = CadDocument::new();
        let parent = add_record(&mut doc, "Parent", false);
        add_record(&mut doc, "*U1", true);
        let mut cases: Vec<(&str, Handle, bool)> = Vec::new();

        // Positive: the entry is the representation itself.
        let (xdict, rep) = (doc.allocate_handle(), doc.allocate_handle());
        let insert = add_insert(&mut doc, xdict);
        put_dictionary(&mut doc, xdict, insert, &[(REPRESENTATION_KEY, rep)]);
        put_representation(&mut doc, rep, xdict, parent);
        cases.push(("direct", insert, true));

        // Positive: the entry is a dictionary holding it beside the parameter cache,
        // under a key spelled in another case.
        let [xdict, holder, cache, rep] = [(); 4].map(|()| doc.allocate_handle());
        let insert = add_insert(&mut doc, xdict);
        put_dictionary(&mut doc, xdict, insert, &[("acdbblockrepresentation", holder)]);
        put_dictionary(&mut doc, holder, xdict, &[("AppDataCache", cache), ("AcDbRepData", rep)]);
        put_dictionary(&mut doc, cache, holder, &[]);
        put_representation(&mut doc, rep, holder, parent);
        let shared_holder = holder;
        cases.push(("one dictionary down", insert, true));

        // Negative: a representation nested one dictionary deeper is not followed.
        let [xdict, holder, inner, rep] = [(); 4].map(|()| doc.allocate_handle());
        let insert = add_insert(&mut doc, xdict);
        put_dictionary(&mut doc, xdict, insert, &[(REPRESENTATION_KEY, holder)]);
        put_dictionary(&mut doc, holder, xdict, &[("Inner", inner)]);
        put_dictionary(&mut doc, inner, holder, &[("AcDbRepData", rep)]);
        put_representation(&mut doc, rep, inner, parent);
        cases.push(("deeper chain", insert, false));

        // Negative: a representation under an unrelated key, directly or one level down.
        let [xdict, other, rep, nested] = [(); 4].map(|()| doc.allocate_handle());
        let insert = add_insert(&mut doc, xdict);
        put_dictionary(&mut doc, xdict, insert, &[("ACAD_XREC_ROUNDTRIP", rep), ("Other", other)]);
        put_representation(&mut doc, rep, xdict, parent);
        put_dictionary(&mut doc, other, xdict, &[("AcDbRepData", nested)]);
        put_representation(&mut doc, nested, other, parent);
        cases.push(("unrelated key", insert, false));

        // Negative: the entry points into another INSERT's dictionaries (a shared
        // subgraph), and a child the holder does not own is not read either.
        let xdict = doc.allocate_handle();
        let insert = add_insert(&mut doc, xdict);
        put_dictionary(&mut doc, xdict, insert, &[(REPRESENTATION_KEY, shared_holder)]);
        cases.push(("shared subgraph", insert, false));
        let [xdict, holder, rep] = [(); 3].map(|()| doc.allocate_handle());
        let insert = add_insert(&mut doc, xdict);
        put_dictionary(&mut doc, xdict, insert, &[(REPRESENTATION_KEY, holder)]);
        put_dictionary(&mut doc, holder, xdict, &[("AcDbRepData", rep)]);
        put_representation(&mut doc, rep, shared_holder, parent);
        cases.push(("child owned elsewhere", insert, false));

        // Negative: a cycle back to the extension dictionary ends at the first step.
        let [xdict, holder] = [(); 2].map(|()| doc.allocate_handle());
        let insert = add_insert(&mut doc, xdict);
        put_dictionary(&mut doc, xdict, insert, &[(REPRESENTATION_KEY, holder)]);
        put_dictionary(&mut doc, holder, xdict, &[("Loop", xdict), ("Self", holder)]);
        cases.push(("cycle", insert, false));

        let index = DynamicBlockIndex::default();
        for (case, handle, linked) in cases {
            let insert = insert_of(&doc, handle);
            let expected = linked.then(|| "Parent".to_owned());
            assert_eq!(definition_name(&doc, insert, None), expected, "{case}");
            assert_eq!(definition_name(&doc, insert, Some(&index)), expected, "{case}");
        }
    }

    #[test]
    fn index_resolves_each_insert_entity_once() {
        let mut doc = CadDocument::new();
        let parent = add_record(&mut doc, "Parent", false);
        add_record(&mut doc, "*U1", true);
        let (xdict, rep) = (doc.allocate_handle(), doc.allocate_handle());
        let linked = add_insert(&mut doc, xdict);
        put_dictionary(&mut doc, xdict, linked, &[(REPRESENTATION_KEY, rep)]);
        put_representation(&mut doc, rep, xdict, parent);

        let index = DynamicBlockIndex::default();
        let parent_name = Some("Parent".to_owned());
        assert_eq!(definition_name(&doc, insert_of(&doc, linked), Some(&index)), parent_name);

        // Cut the link after the index resolved the INSERT.
        put_representation(&mut doc, rep, xdict, Handle::NULL);
        let insert = insert_of(&doc, linked);

        // Negative: without the index, or with a fresh one, the INSERT is static now.
        assert_eq!(definition_name(&doc, insert, None), None);
        assert_eq!(definition_name(&doc, insert, Some(&DynamicBlockIndex::default())), None);

        // Positive: the index answers from its first resolution without looking again,
        // and hands on the record and graph that definition gives.
        assert_eq!(definition_name(&doc, insert, Some(&index)), parent_name);
        let resolved = resolve_dynamic_insert(&doc, insert, Some(&index));
        assert_eq!(resolved.record.map(|r| r.handle), Some(parent));
        assert!(resolved.graph.is_none());

        // Negative: a copy of the entity under the same handle is not the entity, so it
        // is resolved afresh, and so is an INSERT outside the document.
        let copy = insert.clone();
        assert_eq!(definition_name(&doc, &copy, Some(&index)), None);
        let loose = Insert::new("*U1", Vector3::ZERO);
        assert_eq!(definition_name(&doc, &loose, Some(&index)), None);
    }
}
