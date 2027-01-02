use super::{collect_quantities, scene_ir, QuantityScope};
use acadrust::entities::{EntityType, Insert};
use acadrust::objects::{
    BlockEvaluationGraph, BlockRepresentationData, Dictionary, DynamicBlockData,
    DynamicBlockObject, ObjectType, XRecord,
};
use acadrust::tables::BlockRecord;
use acadrust::types::{DxfVersion, Handle, Vector3};
use acadrust::xdata::{ExtendedDataRecord, XDataValue};
use acadrust::CadDocument;
use std::collections::HashSet;

fn attach_representation(doc: &mut CadDocument, owner: Handle, block: Handle) {
    // Leave block_representations empty so only the nested object links the parent.
    let root = doc.allocate_handle();
    let nested = doc.allocate_handle();
    let rep = doc.allocate_handle();
    let mut dict = Dictionary::new();
    dict.handle = root;
    dict.owner = owner;
    dict.add_entry("AcDbBlockRepresentation", nested);
    doc.objects.insert(root, ObjectType::Dictionary(dict));
    doc.set_extension_dictionary(owner, root);

    let mut inner = Dictionary::new();
    inner.handle = nested;
    inner.owner = root;
    inner.add_entry("AcDbBlockRepresentationData", rep);
    doc.objects.insert(nested, ObjectType::Dictionary(inner));
    doc.objects.insert(
        rep,
        ObjectType::DynamicBlock(DynamicBlockObject {
            handle: rep,
            owner: nested,
            data: DynamicBlockData::Representation(BlockRepresentationData { flags: 0, block }),
            ..Default::default()
        }),
    );
}

#[test]
fn insert_links_agree_across_scene_enabler_and_measure() {
    // A resolved parent can itself have a *U name. A bare *U name proves nothing.
    for (parent, anonymous) in [("Parent", false), ("*U10", true)] {
        let mut doc = CadDocument::new();
        for (name, anon) in [
            (parent, anonymous),
            ("*U1", true),
            ("*U2", true),
            ("*U3", true),
        ] {
            let mut record = BlockRecord::new(name);
            record.handle = doc.allocate_handle();
            record.flags.anonymous = anon;
            doc.block_records.add(record).unwrap();
        }
        let definition = doc.block_records.get(parent).unwrap().handle;
        let first = doc
            .add_entity(EntityType::Insert(Box::new(Insert::new("*U1", Vector3::ZERO))))
            .unwrap();
        attach_representation(&mut doc, first, definition);

        let mut second = Insert::new("*U2", Vector3::new(10.0, 0.0, 0.0));
        let mut tag = ExtendedDataRecord::new("AcDbBlockRepBTag");
        tag.add_value(XDataValue::Handle(definition));
        second.common.extended_data.add_record(tag);
        doc.add_entity(EntityType::Insert(Box::new(second))).unwrap();
        doc.add_entity(EntityType::Insert(Box::new(Insert::new(
            "*U3",
            Vector3::new(20.0, 0.0, 0.0),
        ))))
        .unwrap();

        let scene = scene_ir::build_normalized_scene(&doc, "Model", &[]).unwrap();
        assert_eq!(scene.block_instances.len(), 3);
        for insert in doc.entities().filter_map(cad_kernel::as_insert) {
            let raw = insert.block_name.as_str();
            let dynamic = raw != "*U3";
            let expected = if dynamic { parent } else { raw };
            assert_eq!(
                cad_scene_ir::resolve_effective_block_name_rs(&doc, insert),
                (expected.to_owned(), dynamic)
            );
            let info = cad_enablers::extract_dynamic_block_instance(&doc, insert);
            assert_eq!(info.canonical_block_name, expected);
            assert_eq!(info.is_dynamic, dynamic);
            let row = scene
                .block_instances
                .iter()
                .find(|row| row.raw_block_name == raw)
                .unwrap();
            assert_eq!(row.block_name, expected);
            assert_eq!(row.canonical_block.as_deref(), dynamic.then_some(parent));
            assert_eq!(row.is_dynamic_block, dynamic);
        }

        let scope = QuantityScope {
            effective_layout: "Model",
            layer_set: &HashSet::new(),
            norm_region: None,
            include_nonplot_layers: false,
            include_occluded: false,
        };
        let rows = collect_quantities(&scene, &scope, None, Some("blocks"))
            .unwrap()
            .by_block;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].block, parent);
        assert_eq!(rows[0].canonical_block.as_deref(), Some(parent));
        assert_eq!((rows[0].count, rows[0].dynamic_count), (2, 2));
        assert_eq!(rows[1].block, "*U3");
        assert_eq!(rows[1].canonical_block, None);
        assert_eq!((rows[1].count, rows[1].dynamic_count), (1, 0));
    }
}

#[test]
fn static_reference_keeps_its_spelling_with_a_dangling_tag() {
    let mut doc = CadDocument::new();
    let mut record = BlockRecord::new("Bench");
    record.handle = doc.allocate_handle();
    doc.block_records.add(record).unwrap();
    let mut insert = Insert::new("BENCH", Vector3::ZERO);
    let mut tag = ExtendedDataRecord::new("AcDbBlockRepBTag");
    tag.add_value(XDataValue::Handle(doc.allocate_handle()));
    insert.common.extended_data.add_record(tag);
    assert!(cad_kernel::resolve_insert_block(&doc, &insert).is_some());
    let info = cad_enablers::extract_dynamic_block_instance(&doc, &insert);
    assert!(!info.is_dynamic);
    assert_eq!(info.canonical_block_name, "BENCH");
    assert_eq!(
        cad_scene_ir::resolve_effective_block_name_rs(&doc, &insert),
        ("BENCH".to_owned(), false)
    );
}

#[test]
fn definition_graph_decides_direct_references_in_every_track() {
    /// What a definition's `ACAD_ENHANCEDBLOCK` entry points at.
    enum Enhanced {
        Graph,
        NotAGraph,
        Dangling,
    }

    fn add_record(doc: &mut CadDocument, name: &str) -> Handle {
        let mut record = BlockRecord::new(name);
        record.handle = doc.allocate_handle();
        let handle = record.handle;
        doc.block_records.add(record).unwrap();
        handle
    }

    fn add_insert(doc: &mut CadDocument, name: &str, x: f64) {
        doc.add_entity(EntityType::Insert(Box::new(Insert::new(name, Vector3::new(x, 0.0, 0.0))))).unwrap();
    }

    /// `saved_link: false` leaves the dictionary reachable only through its owner,
    /// as a DWG record can arrive without its extension-dictionary handle.
    fn enhanced_block(doc: &mut CadDocument, definition: Handle, kind: Enhanced, saved_link: bool) {
        let root = doc.allocate_handle();
        let node = doc.allocate_handle();
        let mut dict = Dictionary::new();
        dict.handle = root;
        dict.owner = definition;
        dict.add_entry("ACAD_ENHANCEDBLOCK", node);
        doc.objects.insert(root, ObjectType::Dictionary(dict));
        match kind {
            Enhanced::Graph => {
                doc.objects.insert(
                    node,
                    ObjectType::DynamicBlock(DynamicBlockObject {
                        handle: node,
                        owner: root,
                        dxf_name: "ACAD_EVALUATION_GRAPH".into(),
                        cpp_class_name: "AcDbEvalGraph".into(),
                        data: DynamicBlockData::EvaluationGraph(BlockEvaluationGraph::default()),
                        ..Default::default()
                    }),
                );
            }
            Enhanced::NotAGraph => {
                let mut record = XRecord::new();
                record.handle = node;
                record.owner = root;
                doc.objects.insert(node, ObjectType::XRecord(record));
            }
            Enhanced::Dangling => {}
        }
        if saved_link {
            doc.set_extension_dictionary(definition, root);
        }
    }

    /// Kernel, scene, enablers and takeoff must agree on every INSERT:
    /// `(raw name, dynamic definition name or None for a static block)`.
    fn assert_tracks_agree(doc: &CadDocument, expected: &[(&str, Option<&str>)]) {
        let shared = cad_kernel::DynamicBlockIndex::default();
        let scene = scene_ir::build_normalized_scene(doc, "Model", &[]).unwrap();
        assert_eq!(scene.block_instances.len(), expected.len());
        for insert in doc.entities().filter_map(cad_kernel::as_insert) {
            let raw = insert.block_name.as_str();
            let canonical = expected.iter().find(|(r, _)| *r == raw).unwrap().1;
            let dynamic = canonical.is_some();
            let name = canonical.unwrap_or(raw);
            for index in [None, Some(&shared)] {
                let definition = cad_kernel::resolve_dynamic_definition(doc, insert, index);
                assert_eq!(definition.map(|r| r.name.as_str()), canonical, "{raw}");
                assert_eq!(
                    cad_scene_ir::resolve_effective_block_name_in(doc, insert, index),
                    (name.to_owned(), dynamic),
                    "{raw}"
                );
                assert_resolution_reuses_graph(doc, insert, index);
            }
            assert_eq!(
                cad_scene_ir::resolve_effective_block_name_rs(doc, insert),
                (name.to_owned(), dynamic),
                "{raw}"
            );
            let info = cad_enablers::extract_dynamic_block_instance(doc, insert);
            assert_eq!((info.canonical_block_name.as_str(), info.is_dynamic), (name, dynamic));
            let row = scene
                .block_instances
                .iter()
                .find(|row| row.raw_block_name == raw)
                .unwrap();
            assert_eq!(row.block_name, name);
            assert_eq!(row.canonical_block.as_deref(), canonical, "{raw}");
            assert_eq!(row.is_dynamic_block, dynamic, "{raw}");
            // The definition export of the block the row names gives the same answer.
            assert_eq!(exported_is_dynamic(doc, name), Some(dynamic), "{raw}");
        }

        let scope = QuantityScope {
            effective_layout: "Model",
            layer_set: &HashSet::new(),
            norm_region: None,
            include_nonplot_layers: false,
            include_occluded: false,
        };
        let rows = collect_quantities(&scene, &scope, None, Some("blocks"))
            .unwrap()
            .by_block;
        assert_eq!(rows.len(), expected.len());
        for &(raw, canonical) in expected {
            let row = rows
                .iter()
                .find(|row| row.block == canonical.unwrap_or(raw))
                .unwrap();
            assert_eq!(row.canonical_block.as_deref(), canonical, "{raw}");
            assert_eq!((row.count, row.dynamic_count), (1, usize::from(canonical.is_some())));
        }
    }

    // A direct reference to an unmodified dynamic definition is dynamic.
    // In memory the saved link is the only link; a DWG record may lack it.
    for dwg in [false, true] {
        let mut doc = CadDocument::new();
        if dwg {
            doc.dwg_source_version = Some(DxfVersion::AC1032);
        }
        let parent = add_record(&mut doc, "Parent");
        add_record(&mut doc, "Bench");
        enhanced_block(&mut doc, parent, Enhanced::Graph, !dwg);
        // The native check misses a DWG record's dictionary found only by its owner.
        assert_eq!(doc.is_dynamic_block(parent), !dwg);
        assert!(cad_kernel::dynamic_evaluation_graph(&doc, parent, None).is_some());
        add_insert(&mut doc, "Parent", 0.0);
        add_insert(&mut doc, "Bench", 10.0);
        assert_tracks_agree(&doc, &[("Parent", Some("Parent")), ("Bench", None)]);
    }

    // An ACAD_ENHANCEDBLOCK entry that is not an evaluation graph proves nothing.
    for dwg in [false, true] {
        let mut doc = CadDocument::new();
        if dwg {
            doc.dwg_source_version = Some(DxfVersion::AC1032);
        }
        let record = add_record(&mut doc, "Record");
        let dangling = add_record(&mut doc, "Dangling");
        add_record(&mut doc, "Plain");
        enhanced_block(&mut doc, record, Enhanced::NotAGraph, !dwg);
        enhanced_block(&mut doc, dangling, Enhanced::Dangling, !dwg);
        for definition in [record, dangling, Handle::NULL] {
            assert!(cad_kernel::dynamic_evaluation_graph(&doc, definition, None).is_none());
            assert!(!doc.is_dynamic_block(definition));
        }
        for (name, x) in [("Record", 0.0), ("Dangling", 10.0), ("Plain", 20.0)] {
            add_insert(&mut doc, name, x);
        }
        assert_tracks_agree(&doc, &[("Record", None), ("Dangling", None), ("Plain", None)]);
    }
}

#[test]
fn shared_index_answers_every_insert_like_the_unindexed_lookup() {
    use acadrust::xdata::ExtendedDataRecord as Record;

    fn add_record(doc: &mut CadDocument, name: &str, anonymous: bool) -> Handle {
        let mut record = BlockRecord::new(name);
        record.handle = doc.allocate_handle();
        record.flags.anonymous = anonymous;
        let handle = record.handle;
        doc.block_records.add(record).unwrap();
        handle
    }

    /// An INSERT whose own extension dictionary holds an indexed representation.
    fn add_linked_insert(doc: &mut CadDocument, name: &str, definition: Handle) {
        let xdict = doc.allocate_handle();
        let rep = doc.allocate_handle();
        let mut insert = Insert::new(name, Vector3::ZERO);
        insert.common.xdictionary_handle = Some(xdict);
        let owner = doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
        let mut dict = Dictionary::new();
        dict.handle = xdict;
        dict.owner = owner;
        dict.add_entry("AcDbBlockRepresentation", rep);
        doc.objects.insert(xdict, ObjectType::Dictionary(dict));
        doc.objects.insert(
            rep,
            ObjectType::DynamicBlock(DynamicBlockObject {
                handle: rep,
                owner: xdict,
                data: DynamicBlockData::Representation(BlockRepresentationData {
                    flags: 0,
                    block: definition,
                }),
                ..Default::default()
            }),
        );
        doc.block_representations.insert(rep, definition);
    }

    fn add_plain_insert(doc: &mut CadDocument, name: &str, xdata: Option<Record>) {
        let mut insert = Insert::new(name, Vector3::ZERO);
        if let Some(record) = xdata {
            insert.common.extended_data.add_record(record);
        }
        doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
    }

    // Repeated static references are what made a large drawing walk its
    // objects once per INSERT; this many keeps the shared index in use.
    const STATIC_REFERENCES: usize = 256;

    let mut doc = CadDocument::new();
    let parent = add_record(&mut doc, "Parent", false);
    let graph_root = doc.allocate_handle();
    let graph = doc.allocate_handle();
    let mut dict = Dictionary::new();
    dict.handle = graph_root;
    dict.owner = parent;
    dict.add_entry("ACAD_ENHANCEDBLOCK", graph);
    doc.objects.insert(graph_root, ObjectType::Dictionary(dict));
    doc.objects.insert(
        graph,
        ObjectType::DynamicBlock(DynamicBlockObject {
            handle: graph,
            owner: graph_root,
            data: DynamicBlockData::EvaluationGraph(BlockEvaluationGraph::default()),
            ..Default::default()
        }),
    );
    doc.set_extension_dictionary(parent, graph_root);
    add_record(&mut doc, "*U4", true);
    add_record(&mut doc, "Bench", false);
    add_record(&mut doc, "Kept", false);

    // Positive: a direct reference, and two references of one evaluated block
    // where only the first carries the link (the second is linked through its block).
    add_plain_insert(&mut doc, "Parent", None);
    add_linked_insert(&mut doc, "*U4", parent);
    add_plain_insert(&mut doc, "*U4", None);
    // Positive with no definition: a purge preventer alone marks a dynamic INSERT.
    let mut preventer = Record::new("AcDbDynamicBlockPurgePreventer");
    preventer.add_value(XDataValue::String("1".into()));
    add_plain_insert(&mut doc, "Kept", Some(preventer));
    // Negative: static references, with and without a null or dangling tag.
    for i in 0..STATIC_REFERENCES {
        let tag = (i % 2 == 0).then(|| {
            let mut tag = Record::new("AcDbBlockRepBTag");
            let target = if i % 4 == 0 { Handle::NULL } else { doc.allocate_handle() };
            tag.add_value(XDataValue::Handle(target));
            tag
        });
        add_plain_insert(&mut doc, "Bench", tag);
    }

    let index = cad_kernel::DynamicBlockIndex::default();
    let inserts: Vec<&Insert> = doc.entities().filter_map(cad_kernel::as_insert).collect();
    // Twice through, so the second pass answers from what the first one stored.
    for _ in 0..2 {
        for insert in &inserts {
            let unindexed = cad_kernel::resolve_dynamic_definition(&doc, insert, None);
            let indexed = cad_kernel::resolve_dynamic_definition(&doc, insert, Some(&index));
            assert_eq!(indexed.map(|r| r.handle), unindexed.map(|r| r.handle));
            let expected = match insert.block_name.as_str() {
                "Parent" | "*U4" => Some(parent),
                _ => None,
            };
            assert_eq!(indexed.map(|r| r.handle), expected, "{}", insert.block_name);
            assert_eq!(
                cad_scene_ir::resolve_effective_block_name_in(&doc, insert, Some(&index)),
                cad_scene_ir::resolve_effective_block_name_rs(&doc, insert),
            );
        }
    }

    // The batch keeps exactly the INSERTs the single extraction calls dynamic,
    // each with the same metadata, and drops every static one.
    let single: Vec<_> = inserts
        .iter()
        .map(|insert| cad_enablers::extract_dynamic_block_instance(&doc, insert))
        .filter(|info| info.is_dynamic)
        .collect();
    let batch = cad_enablers::extract_dynamic_blocks_from_entities(&doc, doc.entities());
    assert_eq!(batch, single);
    let mut names: Vec<(&str, &str)> = batch
        .iter()
        .map(|info| (info.raw_block_name.as_str(), info.canonical_block_name.as_str()))
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [("*U4", "Parent"), ("*U4", "Parent"), ("Kept", "Kept"), ("Parent", "Parent")]
    );
    assert!(batch.iter().all(|info| info.raw_block_name != "Bench"));
    assert!(batch.iter().any(|info| info.has_purge_preventer));

    // Extremes: no INSERT at all, and nothing but static references.
    let empty = CadDocument::new();
    assert!(cad_enablers::extract_dynamic_blocks_from_entities(&empty, empty.entities()).is_empty());
    let mut only_static = CadDocument::new();
    add_record(&mut only_static, "Bench", false);
    for _ in 0..STATIC_REFERENCES {
        add_plain_insert(&mut only_static, "Bench", None);
    }
    assert!(
        cad_enablers::extract_dynamic_blocks_from_entities(&only_static, only_static.entities())
            .is_empty()
    );
}

/// The combined resolution names the same records as the separate lookups and hands
/// back the very graph `dynamic_evaluation_graph` finds for the record it reads, so
/// callers never look that graph up a second time.
fn assert_resolution_reuses_graph(
    doc: &CadDocument,
    insert: &Insert,
    index: Option<&cad_kernel::DynamicBlockIndex>,
) {
    let resolved = cad_kernel::resolve_dynamic_insert(doc, insert, index);
    let definition = cad_kernel::resolve_dynamic_definition(doc, insert, None);
    assert_eq!(resolved.definition.map(|r| r.handle), definition.map(|r| r.handle));
    let record = definition.or_else(|| cad_kernel::resolve_insert_block(doc, insert));
    assert_eq!(resolved.record.map(|r| r.handle), record.map(|r| r.handle));
    let graph = record.and_then(|r| cad_kernel::dynamic_evaluation_graph(doc, r.handle, None));
    assert_eq!(
        resolved.graph.map(std::ptr::from_ref),
        graph.map(std::ptr::from_ref),
        "{}",
        insert.block_name
    );
}

#[test]
fn owner_index_answers_every_lookup_without_walking_objects() {
    // A DWG definition whose dictionary is reachable only through its owner, and a
    // static INSERT without an extension dictionary: the two lookups that walked
    // every object once per INSERT while resolution ran without an index.
    let mut doc = CadDocument::new();
    doc.dwg_source_version = Some(DxfVersion::AC1032);
    let mut parent = BlockRecord::new("Parent");
    parent.handle = doc.allocate_handle();
    let definition = parent.handle;
    doc.block_records.add(parent).unwrap();
    let mut bench = BlockRecord::new("Bench");
    bench.handle = doc.allocate_handle();
    doc.block_records.add(bench).unwrap();
    let root = doc.allocate_handle();
    let node = doc.allocate_handle();
    let mut dict = Dictionary::new();
    dict.handle = root;
    dict.owner = definition;
    dict.add_entry("ACAD_ENHANCEDBLOCK", node);
    doc.objects.insert(root, ObjectType::Dictionary(dict));
    doc.objects.insert(
        node,
        ObjectType::DynamicBlock(DynamicBlockObject {
            handle: node,
            owner: root,
            data: DynamicBlockData::EvaluationGraph(BlockEvaluationGraph::default()),
            ..Default::default()
        }),
    );
    let dynamic = Insert::new("Parent", Vector3::ZERO);
    let fixed = Insert::new("Bench", Vector3::new(10.0, 0.0, 0.0));
    let owned = doc.owned_dictionaries();
    assert_eq!(owned.get(&definition), Some(&root));

    // Positive: the index finds the owner-only dictionary, as the walk does, and the
    // graph comes back from the one resolution.
    let full = cad_kernel::DynamicBlockIndex::with_owned_dictionaries(owned);
    let resolved = cad_kernel::resolve_dynamic_insert(&doc, &dynamic, Some(&full));
    assert_eq!(resolved.definition.map(|r| r.name.as_str()), Some("Parent"));
    assert_eq!(resolved.record.map(|r| r.handle), Some(definition));
    assert!(resolved.graph.is_some());
    assert!(cad_kernel::dynamic_evaluation_graph(&doc, definition, None).is_some());
    assert_eq!(
        cad_scene_ir::resolve_effective_block_name_in(&doc, &dynamic, Some(&full)),
        ("Parent".to_owned(), true)
    );

    // Negative: an index whose table lacks the owner proves every lookup asks only
    // the index. A fallback walk over every object would still find the graph here.
    let blind = cad_kernel::DynamicBlockIndex::with_owned_dictionaries(Default::default());
    let unseen = cad_kernel::resolve_dynamic_insert(&doc, &dynamic, Some(&blind));
    assert!(unseen.definition.is_none());
    assert!(unseen.graph.is_none());
    assert_eq!(unseen.record.map(|r| r.handle), Some(definition));
    assert!(cad_kernel::dynamic_evaluation_graph(&doc, definition, Some(&blind)).is_none());
    assert_eq!(
        cad_kernel::owner_extension_dictionary(&doc, definition, Some(&blind)),
        None
    );
    assert_eq!(
        cad_scene_ir::resolve_effective_block_name_in(&doc, &dynamic, Some(&blind)),
        ("Parent".to_owned(), false)
    );

    // A static INSERT stays static, naming its own record, whatever the index holds.
    for index in [None, Some(&full), Some(&blind)] {
        let resolved = cad_kernel::resolve_dynamic_insert(&doc, &fixed, index);
        assert!(resolved.definition.is_none() && resolved.graph.is_none());
        assert_eq!(resolved.record.map(|r| r.name.as_str()), Some("Bench"));
    }
}

#[test]
fn unresolvable_inserts_resolve_to_nothing_in_every_entry_point() {
    let mut doc = CadDocument::new();
    // An INSERT naming no block record, with a null handle in its tag.
    let mut orphan = Insert::new("Missing", Vector3::ZERO);
    let mut tag = ExtendedDataRecord::new("AcDbBlockRepBTag");
    tag.add_value(XDataValue::Handle(Handle::NULL));
    orphan.common.extended_data.add_record(tag);
    let index = cad_kernel::DynamicBlockIndex::default();
    for index in [None, Some(&index)] {
        let resolved = cad_kernel::resolve_dynamic_insert(&doc, &orphan, index);
        assert!(resolved.definition.is_none());
        assert!(resolved.record.is_none());
        assert!(resolved.graph.is_none());
        assert!(cad_kernel::resolve_dynamic_definition(&doc, &orphan, index).is_none());
        assert!(cad_kernel::dynamic_evaluation_graph(&doc, Handle::NULL, index).is_none());
        assert_eq!(cad_kernel::owner_extension_dictionary(&doc, Handle::NULL, index), None);
        assert_eq!(
            cad_scene_ir::resolve_effective_block_name_in(&doc, &orphan, index),
            ("Missing".to_owned(), false)
        );
    }
    let info = cad_enablers::extract_dynamic_block_instance(&doc, &orphan);
    assert!(!info.is_dynamic);
    assert_eq!(info.definition_handle, None);
    assert_eq!(info.canonical_block_name, "Missing");
    doc.add_entity(EntityType::Insert(Box::new(orphan))).unwrap();
    assert!(cad_enablers::extract_all_dynamic_blocks(&doc).is_empty());
}

/// An evaluation graph reachable only through its owner, as a DWG record can
/// arrive without its extension-dictionary handle.
fn owner_only_graph(doc: &mut CadDocument, definition: Handle) {
    let root = doc.allocate_handle();
    let node = doc.allocate_handle();
    let mut dict = Dictionary::new();
    dict.handle = root;
    dict.owner = definition;
    dict.add_entry("ACAD_ENHANCEDBLOCK", node);
    doc.objects.insert(root, ObjectType::Dictionary(dict));
    doc.objects.insert(
        node,
        ObjectType::DynamicBlock(DynamicBlockObject {
            handle: node,
            owner: root,
            data: DynamicBlockData::EvaluationGraph(BlockEvaluationGraph::default()),
            ..Default::default()
        }),
    );
}

#[test]
fn resolved_insert_hands_on_the_graph_its_definition_was_decided_by() {
    fn add_record(doc: &mut CadDocument, name: &str, anonymous: bool) -> Handle {
        let mut record = BlockRecord::new(name);
        record.handle = doc.allocate_handle();
        record.flags.anonymous = anonymous;
        let handle = record.handle;
        doc.block_records.add(record).unwrap();
        handle
    }

    fn graph_ptr(graph: Option<&BlockEvaluationGraph>) -> Option<*const BlockEvaluationGraph> {
        graph.map(std::ptr::from_ref)
    }

    let mut doc = CadDocument::new();
    doc.dwg_source_version = Some(DxfVersion::AC1032);
    let parent = add_record(&mut doc, "Parent", false);
    let bench = add_record(&mut doc, "Bench", false);
    add_record(&mut doc, "*U7", true);
    owner_only_graph(&mut doc, parent);
    // Positive: a direct reference (decided by the graph of the record it names)
    // and an evaluated *U reference (whose graph is the definition's, not its own).
    for (name, x) in [("Parent", 0.0), ("*U7", 10.0), ("Bench", 20.0)] {
        let mut insert = Insert::new(name, Vector3::new(x, 0.0, 0.0));
        if name == "*U7" {
            let mut tag = ExtendedDataRecord::new("AcDbBlockRepBTag");
            tag.add_value(XDataValue::Handle(parent));
            insert.common.extended_data.add_record(tag);
        }
        doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
    }
    let parent_graph = graph_ptr(cad_kernel::dynamic_evaluation_graph(&doc, parent, None));
    assert!(parent_graph.is_some());

    let shared = cad_kernel::DynamicBlockIndex::default();
    // Extreme: an INSERT naming no record at all.
    let missing = Insert::new("Missing", Vector3::new(30.0, 0.0, 0.0));
    let mut inserts: Vec<&Insert> = doc.entities().filter_map(cad_kernel::as_insert).collect();
    inserts.push(&missing);
    assert_eq!(inserts.len(), 4);
    // Twice through, so the second pass answers from what the shared index stored.
    for _ in 0..2 {
        for insert in &inserts {
            let raw = insert.block_name.as_str();
            for index in [None, Some(&shared)] {
                let resolved = cad_kernel::resolve_dynamic_insert(&doc, insert, index);
                // The one-pass answer equals the three separate lookups it replaces.
                let definition = cad_kernel::resolve_dynamic_definition(&doc, insert, index);
                let record = definition.or_else(|| cad_kernel::resolve_insert_block(&doc, insert));
                let graph = record
                    .and_then(|r| cad_kernel::dynamic_evaluation_graph(&doc, r.handle, index));
                assert_eq!(resolved.definition.map(|r| r.handle), definition.map(|r| r.handle));
                assert_eq!(resolved.record.map(|r| r.handle), record.map(|r| r.handle));
                assert_eq!(graph_ptr(resolved.graph), graph_ptr(graph), "{raw}");

                let (definition, record, graph) = match raw {
                    "Parent" | "*U7" => (Some(parent), Some(parent), parent_graph),
                    // Negative: a static reference keeps its record and has no graph.
                    "Bench" => (None, Some(bench), None),
                    // Extreme: an INSERT naming no record resolves to nothing at all.
                    _ => (None, None, None),
                };
                assert_eq!(resolved.definition.map(|r| r.handle), definition, "{raw}");
                assert_eq!(resolved.record.map(|r| r.handle), record, "{raw}");
                assert_eq!(graph_ptr(resolved.graph), graph, "{raw}");
            }
        }
    }

    // The batch and the single extraction keep the same dynamic INSERTs.
    let single: Vec<_> = inserts
        .iter()
        .map(|insert| cad_enablers::extract_dynamic_block_instance(&doc, insert))
        .filter(|info| info.is_dynamic)
        .collect();
    let batch = cad_enablers::extract_dynamic_blocks_from_entities(&doc, doc.entities());
    assert_eq!(batch, single);
    let mut names: Vec<(&str, &str)> = batch
        .iter()
        .map(|info| (info.raw_block_name.as_str(), info.canonical_block_name.as_str()))
        .collect();
    names.sort_unstable();
    assert_eq!(names, [("*U7", "Parent"), ("Parent", "Parent")]);
}

#[test]
fn block_record_tag_names_a_parent_found_only_by_its_owner() {
    // Many evaluated copies of one definition, sharing one index: the scale at
    // which a drawing full of *U records must still resolve each one.
    const EVALUATED_COPIES: usize = 512;

    fn add_record(doc: &mut CadDocument, name: &str, anonymous: bool) -> Handle {
        let mut record = BlockRecord::new(name);
        record.handle = doc.allocate_handle();
        record.flags.anonymous = anonymous;
        let handle = record.handle;
        doc.block_records.add(record).unwrap();
        handle
    }

    /// `ACAD_ENHANCEDBLOCK` under `definition`'s dictionary, holding an evaluation
    /// graph or (`graph: false`) an XRecord. `saved_link: false` leaves the dictionary
    /// reachable only through its owner, as a DWG record can arrive.
    fn enhanced_block(doc: &mut CadDocument, definition: Handle, graph: bool, saved_link: bool) {
        let root = doc.allocate_handle();
        let node = doc.allocate_handle();
        let mut dict = Dictionary::new();
        dict.handle = root;
        dict.owner = definition;
        dict.add_entry("ACAD_ENHANCEDBLOCK", node);
        doc.objects.insert(root, ObjectType::Dictionary(dict));
        if graph {
            doc.objects.insert(
                node,
                ObjectType::DynamicBlock(DynamicBlockObject {
                    handle: node,
                    owner: root,
                    data: DynamicBlockData::EvaluationGraph(BlockEvaluationGraph::default()),
                    ..Default::default()
                }),
            );
        } else {
            let mut record = XRecord::new();
            record.handle = node;
            record.owner = root;
            doc.objects.insert(node, ObjectType::XRecord(record));
        }
        if saved_link {
            doc.set_extension_dictionary(definition, root);
        }
    }

    /// The block record's own `AcDbBlockRepBTag`, where a DWG read decodes its EED.
    fn tag_record(doc: &mut CadDocument, record: Handle, values: &[XDataValue]) {
        let mut tag = ExtendedDataRecord::new("AcDbBlockRepBTag");
        for value in values {
            tag.add_value(value.clone());
        }
        doc.set_object_xdata_record(record, tag);
    }

    for dwg in [false, true] {
        let mut doc = CadDocument::new();
        if dwg {
            doc.dwg_source_version = Some(DxfVersion::AC1032);
        }
        let parent = add_record(&mut doc, "Parent", false);
        let bench = add_record(&mut doc, "Bench", false);
        let not_graph = add_record(&mut doc, "NotGraph", false);
        enhanced_block(&mut doc, parent, true, !dwg);
        enhanced_block(&mut doc, not_graph, false, !dwg);
        let dangling = doc.allocate_handle();
        let one = XDataValue::Integer16(1);
        let h = XDataValue::Handle;

        // (record, tag values, expected definition name).
        let u1 = add_record(&mut doc, "*U1", true);
        let u8 = add_record(&mut doc, "*U8", true);
        let cases: Vec<(Handle, Vec<XDataValue>, Option<&str>)> = vec![
            // Positive: the payload AutoCAD writes, a flag then the definition.
            (u1, vec![one.clone(), h(parent)], Some("Parent")),
            // Positive: a static target before the definition is passed over.
            (add_record(&mut doc, "*U2", true), vec![h(bench), h(parent)], Some("Parent")),
            // Negative: a static block, a non-graph entry, a dangling and a null handle.
            (add_record(&mut doc, "*U3", true), vec![one.clone(), h(bench)], None),
            (add_record(&mut doc, "*U4", true), vec![h(not_graph)], None),
            (add_record(&mut doc, "*U5", true), vec![h(dangling)], None),
            (add_record(&mut doc, "*U6", true), vec![h(Handle::NULL)], None),
            // Negative, nested: a tag names the definition itself, never another
            // evaluated copy, so a tag naming *U1 is not followed through it.
            (add_record(&mut doc, "*U7", true), vec![h(u1)], None),
            // Extremes: a tag naming its own record, and a tag with no values.
            (u8, vec![h(u8)], None),
            (add_record(&mut doc, "*U9", true), vec![one.clone()], None),
        ];
        for (record, values, _) in &cases {
            tag_record(&mut doc, *record, values);
        }
        // The native lookup misses the parent of a DWG record (the defect); the
        // record-level tag reaches it everywhere else.
        assert_eq!(doc.dynamic_block_definition(u1), (!dwg).then_some(parent));
        assert!(cad_kernel::dynamic_evaluation_graph(&doc, parent, None).is_some());

        for name in ["*U1", "*U2", "*U3", "*U4", "*U5", "*U6", "*U7", "*U8", "*U9"] {
            doc.add_entity(EntityType::Insert(Box::new(Insert::new(name, Vector3::ZERO)))).unwrap();
        }

        let shared = cad_kernel::DynamicBlockIndex::default();
        let scene = scene_ir::build_normalized_scene(&doc, "Model", &[]).unwrap();
        assert_eq!(scene.block_instances.len(), cases.len());
        for insert in doc.entities().filter_map(cad_kernel::as_insert) {
            let raw = insert.block_name.as_str();
            let record = cad_kernel::resolve_insert_block(&doc, insert).unwrap().handle;
            let canonical = cases.iter().find(|(r, _, _)| *r == record).unwrap().2;
            let dynamic = canonical.is_some();
            let name = canonical.unwrap_or(raw);
            for index in [None, Some(&shared)] {
                let definition = cad_kernel::resolve_dynamic_definition(&doc, insert, index);
                assert_eq!(definition.map(|r| r.name.as_str()), canonical, "{raw} dwg={dwg}");
                assert_eq!(
                    cad_scene_ir::resolve_effective_block_name_in(&doc, insert, index),
                    (name.to_owned(), dynamic),
                    "{raw}"
                );
                assert_resolution_reuses_graph(&doc, insert, index);
            }
            let info = cad_enablers::extract_dynamic_block_instance(&doc, insert);
            let extracted = (info.canonical_block_name.as_str(), info.is_dynamic);
            assert_eq!(extracted, (name, dynamic), "{raw}");
            let row = scene
                .block_instances
                .iter()
                .find(|row| row.raw_block_name == raw)
                .unwrap();
            assert_eq!(row.canonical_block.as_deref(), canonical, "{raw} dwg={dwg}");
            assert_eq!(row.is_dynamic_block, dynamic, "{raw}");
        }

        let scope = QuantityScope {
            effective_layout: "Model",
            layer_set: &HashSet::new(),
            norm_region: None,
            include_nonplot_layers: false,
            include_occluded: false,
        };
        let rows = collect_quantities(&scene, &scope, None, Some("blocks"))
            .unwrap()
            .by_block;
        let parent_row = rows.iter().find(|row| row.block == "Parent").unwrap();
        assert_eq!(parent_row.canonical_block.as_deref(), Some("Parent"));
        assert_eq!((parent_row.count, parent_row.dynamic_count), (2, 2));
        for raw in ["*U3", "*U4", "*U5", "*U6", "*U7", "*U8", "*U9"] {
            let row = rows.iter().find(|row| row.block == raw).unwrap();
            assert_eq!(row.canonical_block, None, "{raw}");
            assert_eq!((row.count, row.dynamic_count), (1, 0), "{raw}");
        }

        // Scale: every evaluated copy resolves through the one shared index, and
        // the batch extraction agrees with the single one on each of them.
        for i in 0..EVALUATED_COPIES {
            let name = format!("*U{}", 100 + i);
            let record = add_record(&mut doc, &name, true);
            tag_record(&mut doc, record, &[one.clone(), h(parent)]);
            doc.add_entity(EntityType::Insert(Box::new(Insert::new(&name, Vector3::ZERO)))).unwrap();
        }
        let index = cad_kernel::DynamicBlockIndex::default();
        let resolved = doc
            .entities()
            .filter_map(cad_kernel::as_insert)
            .filter(|insert| {
                cad_kernel::resolve_dynamic_definition(&doc, insert, Some(&index))
                    .is_some_and(|r| r.handle == parent)
            })
            .count();
        assert_eq!(resolved, EVALUATED_COPIES + 2);
        let batch = cad_enablers::extract_dynamic_blocks_from_entities(&doc, doc.entities());
        assert_eq!(batch.len(), EVALUATED_COPIES + 2);
        assert!(batch.iter().all(|info| info.canonical_block_name == "Parent"));
    }
}

#[test]
fn block_rows_follow_the_record_space_when_a_paper_layout_is_named_model() {
    // A paper layout may carry the name "Model" while the model layout is renamed; the
    // space is decided by the block record, and dynamic rows still group by their parent.
    let mut doc = CadDocument::new();
    for (name, anonymous) in [("Door", false), ("*U1", true), ("*U2", true), ("*U3", true)] {
        let mut record = BlockRecord::new(name);
        record.handle = doc.allocate_handle();
        record.flags.anonymous = anonymous;
        doc.block_records.add(record).unwrap();
    }
    let definition = doc.block_records.get("Door").unwrap().handle;
    let tagged = |name: &str, x: f64| {
        let mut insert = Insert::new(name, Vector3::new(x, 0.0, 0.0));
        let mut tag = ExtendedDataRecord::new("AcDbBlockRepBTag");
        tag.add_value(XDataValue::Handle(definition));
        insert.common.extended_data.add_record(tag);
        EntityType::Insert(Box::new(insert))
    };
    doc.add_paper_space_entity(tagged("*U1", 0.0)).unwrap();
    doc.add_paper_space_entity(tagged("*U2", 10.0)).unwrap();
    // An untagged *U name proves nothing: it stays its own static row.
    doc.add_paper_space_entity(EntityType::Insert(Box::new(Insert::new("*U3", Vector3::new(20.0, 0.0, 0.0)))))
        .unwrap();
    doc.add_entity(tagged("*U1", 0.0)).unwrap();

    let model = doc.block_records.get("*Model_Space").unwrap().handle;
    let mut paper_name = None;
    for obj in doc.objects.values_mut() {
        if let ObjectType::Layout(layout) = obj {
            if layout.block_record == model {
                layout.name = "Modelo".into();
            } else if paper_name.is_none() {
                layout.name = "Model".into();
                paper_name = Some(layout.block_record);
            }
        }
    }
    assert!(paper_name.is_some(), "fixture needs a paper layout");

    let rows = |layout: &str| {
        let scene = scene_ir::build_normalized_scene(&doc, layout, &[]).unwrap();
        let scope = QuantityScope {
            effective_layout: layout,
            layer_set: &HashSet::new(),
            norm_region: None,
            include_nonplot_layers: false,
            include_occluded: false,
        };
        let mut rows: Vec<_> = collect_quantities(&scene, &scope, None, Some("blocks"))
            .unwrap()
            .by_block
            .into_iter()
            .map(|r| (r.block, r.canonical_block, r.count, r.dynamic_count))
            .collect();
        rows.sort();
        (scene.is_model_space, rows)
    };

    let (is_model, paper) = rows("Model");
    assert!(!is_model, "a paper layout named Model is still paper space");
    assert_eq!(
        paper,
        vec![
            ("*U3".to_owned(), None, 1, 0),
            ("Door".to_owned(), Some("Door".to_owned()), 2, 2),
        ]
    );

    let (is_model, model_rows) = rows("Modelo");
    assert!(is_model, "the renamed model layout is model space");
    assert_eq!(model_rows, vec![("Door".to_owned(), Some("Door".to_owned()), 1, 1)]);
}

#[test]
fn record_link_fallback_keeps_static_dxf_blocks_static_and_sibling_links() {
    // The last step of a block record's link goes through the expander's gated
    // lookup: an ordinary DXF document skips the native entity walk, while a
    // representation recorded on a sibling INSERT still names the parent.
    fn add_record(doc: &mut CadDocument, name: &str) -> Handle {
        let mut record = BlockRecord::new(name);
        record.handle = doc.allocate_handle();
        let handle = record.handle;
        doc.block_records.add(record).unwrap();
        handle
    }

    let mut doc = CadDocument::new();
    for i in 0..32 {
        let name = format!("B{i}");
        add_record(&mut doc, &name);
        doc.add_entity(EntityType::Insert(Box::new(Insert::new(name, Vector3::ZERO))))
            .unwrap();
    }
    let index = cad_kernel::DynamicBlockIndex::default();
    for insert in doc.entities().filter_map(cad_kernel::as_insert) {
        for index in [None, Some(&index)] {
            assert!(cad_kernel::resolve_dynamic_definition(&doc, insert, index).is_none());
            assert_eq!(
                cad_scene_ir::resolve_effective_block_name_in(&doc, insert, index),
                (insert.block_name.clone(), false)
            );
        }
        let info = cad_enablers::extract_dynamic_block_instance(&doc, insert);
        assert!(!info.is_dynamic);
        assert_eq!(info.canonical_block_name, insert.block_name);
    }

    let mut doc = CadDocument::new();
    let parent = add_record(&mut doc, "Parent");
    add_record(&mut doc, "*U1");
    let mut sibling = Insert::new("*U1", Vector3::ZERO);
    let mut dict = Dictionary::new();
    dict.handle = doc.allocate_handle();
    sibling.common.xdictionary_handle = Some(dict.handle);
    let dict_handle = dict.handle;
    dict.owner = doc.add_entity(EntityType::Insert(Box::new(sibling))).unwrap();
    doc.block_representations.insert(dict_handle, parent);
    doc.objects.insert(dict_handle, ObjectType::Dictionary(dict));

    let sibling = doc
        .entities()
        .filter_map(cad_kernel::as_insert)
        .find(|insert| insert.common.xdictionary_handle == Some(dict_handle))
        .unwrap();
    let index = cad_kernel::DynamicBlockIndex::default();
    for index in [None, Some(&index)] {
        let definition = cad_kernel::resolve_dynamic_definition(&doc, sibling, index);
        assert_eq!(definition.map(|r| r.handle), Some(parent));
        assert_eq!(
            cad_scene_ir::resolve_effective_block_name_in(&doc, sibling, index),
            ("Parent".to_owned(), true)
        );
    }
    let info = cad_enablers::extract_dynamic_block_instance(&doc, sibling);
    assert!(info.is_dynamic);
    assert_eq!(info.canonical_block_name, "Parent");
}

/// `is_dynamic_block` of the definition export (`block_defs`) for record `name`.
fn exported_is_dynamic(doc: &CadDocument, name: &str) -> Option<bool> {
    crate::block_defs::extract_referenced_block_definitions(doc, &[name.to_owned()])
        .into_iter()
        .find(|def| def.name == name)
        .map(|def| def.is_dynamic_block)
}

#[test]
fn block_definition_export_agrees_with_an_owner_only_graph() {
    for dwg in [true, false] {
        let mut doc = CadDocument::new();
        if dwg {
            doc.dwg_source_version = Some(DxfVersion::AC1032);
        }
        let mut handles = Vec::new();
        for (name, anonymous) in [("Parent", false), ("*U7", true), ("Bench", false)] {
            let mut record = BlockRecord::new(name);
            record.handle = doc.allocate_handle();
            record.flags.anonymous = anonymous;
            handles.push(record.handle);
            doc.block_records.add(record).unwrap();
        }
        let (parent, bench) = (handles[0], handles[2]);
        owner_only_graph(&mut doc, parent);
        for (name, x) in [("Parent", 0.0), ("*U7", 10.0), ("Bench", 20.0)] {
            let mut insert = Insert::new(name, Vector3::new(x, 0.0, 0.0));
            if name == "*U7" {
                let mut tag = ExtendedDataRecord::new("AcDbBlockRepBTag");
                tag.add_value(XDataValue::Handle(parent));
                insert.common.extended_data.add_record(tag);
            }
            doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
        }
        // The defect: the native test misses a DWG record's owner-only dictionary.
        if dwg {
            assert!(!doc.is_dynamic_block(parent));
        }
        assert!(cad_kernel::dynamic_evaluation_graph(&doc, parent, None).is_some());
        assert!(cad_kernel::dynamic_evaluation_graph(&doc, bench, None).is_none());

        // Positive: both INSERTs resolve to Parent in the scene, and the export of
        // Parent says it is dynamic, in DWG and DXF alike.
        let scene = scene_ir::build_normalized_scene(&doc, "Model", &[]).unwrap();
        for raw in ["Parent", "*U7"] {
            let row = scene
                .block_instances
                .iter()
                .find(|row| row.raw_block_name == raw)
                .unwrap();
            assert_eq!(row.canonical_block.as_deref(), Some("Parent"), "{raw} dwg={dwg}");
            assert!(row.is_dynamic_block, "{raw} dwg={dwg}");
        }
        assert_eq!(exported_is_dynamic(&doc, "Parent"), Some(true), "dwg={dwg}");
        // Negative: the static block and the evaluated *U record (no graph of its
        // own) stay static in the export, and an unknown name exports nothing.
        let row = scene
            .block_instances
            .iter()
            .find(|row| row.raw_block_name == "Bench")
            .unwrap();
        assert!(!row.is_dynamic_block);
        assert_eq!(exported_is_dynamic(&doc, "Bench"), Some(false), "dwg={dwg}");
        assert_eq!(exported_is_dynamic(&doc, "*U7"), Some(false), "dwg={dwg}");
        assert_eq!(exported_is_dynamic(&doc, "Missing"), None, "dwg={dwg}");
    }
}
