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
use std::collections::{HashMap, HashSet};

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
            .add_entity(EntityType::Insert(Insert::new("*U1", Vector3::ZERO)))
            .unwrap();
        attach_representation(&mut doc, first, definition);

        let mut second = Insert::new("*U2", Vector3::new(10.0, 0.0, 0.0));
        let mut tag = ExtendedDataRecord::new("AcDbBlockRepBTag");
        tag.add_value(XDataValue::Handle(definition));
        second.common.extended_data.add_record(tag);
        doc.add_entity(EntityType::Insert(second)).unwrap();
        doc.add_entity(EntityType::Insert(Insert::new(
            "*U3",
            Vector3::new(20.0, 0.0, 0.0),
        )))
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
        doc.add_entity(EntityType::Insert(Insert::new(name, Vector3::new(x, 0.0, 0.0)))).unwrap();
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
        let owned = doc.owned_dictionaries();
        let scene = scene_ir::build_normalized_scene(doc, "Model", &[]).unwrap();
        assert_eq!(scene.block_instances.len(), expected.len());
        for insert in doc.entities().filter_map(cad_kernel::as_insert) {
            let raw = insert.block_name.as_str();
            let canonical = expected.iter().find(|(r, _)| *r == raw).unwrap().1;
            let dynamic = canonical.is_some();
            let name = canonical.unwrap_or(raw);
            for index in [None, Some(&owned)] {
                let definition = cad_kernel::resolve_dynamic_definition(doc, insert, index);
                assert_eq!(definition.map(|r| r.name.as_str()), canonical, "{raw}");
            }
            assert_resolution_reuses_graph(doc, insert, &owned);
            assert_eq!(
                cad_scene_ir::resolve_effective_block_name_rs(doc, insert),
                (name.to_owned(), dynamic),
                "{raw}"
            );
            assert_eq!(
                cad_scene_ir::resolve_effective_block_name_in(doc, insert, &owned),
                (name.to_owned(), dynamic),
                "{raw}"
            );
            let info = cad_enablers::extract_dynamic_block_instance(doc, insert);
            assert_eq!((info.canonical_block_name.as_str(), info.is_dynamic), (name, dynamic));
            assert_eq!(
                cad_enablers::extract_dynamic_block_instance_in(doc, insert, &owned),
                info,
                "{raw}"
            );
            let row = scene
                .block_instances
                .iter()
                .find(|row| row.raw_block_name == raw)
                .unwrap();
            assert_eq!(row.block_name, name);
            assert_eq!(row.canonical_block.as_deref(), canonical, "{raw}");
            assert_eq!(row.is_dynamic_block, dynamic, "{raw}");
        }
        // The batch path builds one index for the drawing and keeps only dynamic INSERTs.
        let batch: Vec<_> = cad_enablers::extract_all_dynamic_blocks(doc)
            .into_iter()
            .map(|info| (info.raw_block_name, info.canonical_block_name))
            .collect();
        let dynamic_rows: Vec<_> = expected
            .iter()
            .filter_map(|&(raw, canonical)| Some((raw.to_owned(), canonical?.to_owned())))
            .collect();
        assert_eq!(batch, dynamic_rows);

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

/// The combined resolution names the same record as the separate lookups and hands
/// back the very graph `dynamic_evaluation_graph` finds for it, so callers need not
/// look the graph up again.
fn assert_resolution_reuses_graph(
    doc: &CadDocument,
    insert: &Insert,
    owned: &HashMap<Handle, Handle>,
) {
    let resolved = cad_kernel::resolve_dynamic_insert(doc, insert, owned);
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
    // every object once per INSERT before the index was threaded through.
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

    // Positive: the index finds the owner-only dictionary, as the walk does.
    let resolved = cad_kernel::resolve_dynamic_insert(&doc, &dynamic, &owned);
    assert_eq!(resolved.definition.map(|r| r.name.as_str()), Some("Parent"));
    assert!(resolved.graph.is_some());
    assert!(cad_kernel::dynamic_evaluation_graph(&doc, definition, None).is_some());
    let info = cad_enablers::extract_dynamic_block_instance_in(&doc, &dynamic, &owned);
    assert!(info.is_dynamic);
    assert_eq!(info.canonical_block_name, "Parent");
    assert_eq!(info.definition_handle, Some(format!("{:X}", definition.value())));

    // Negative: an index without the owner proves the lookup asks only the index.
    // A fallback walk over every object would still find the graph here.
    let empty = HashMap::new();
    let blind = cad_kernel::resolve_dynamic_insert(&doc, &dynamic, &empty);
    assert!(blind.definition.is_none());
    assert!(blind.graph.is_none());
    assert_eq!(blind.record.map(|r| r.handle), Some(definition));
    assert!(cad_kernel::dynamic_evaluation_graph(&doc, definition, Some(&empty)).is_none());
    assert_eq!(
        cad_scene_ir::resolve_effective_block_name_in(&doc, &dynamic, &empty),
        ("Parent".to_owned(), false)
    );
    assert!(!cad_enablers::extract_dynamic_block_instance_in(&doc, &dynamic, &empty).is_dynamic);

    // A static INSERT stays static with the index and without it.
    for index in [&owned, &empty] {
        let resolved = cad_kernel::resolve_dynamic_insert(&doc, &fixed, index);
        assert!(resolved.definition.is_none() && resolved.graph.is_none());
        assert_eq!(resolved.record.map(|r| r.name.as_str()), Some("Bench"));
        let info = cad_enablers::extract_dynamic_block_instance_in(&doc, &fixed, index);
        assert!(!info.is_dynamic);
        assert_eq!(info.canonical_block_name, "Bench");
    }
}

#[test]
fn unresolvable_inserts_resolve_to_nothing_in_every_entry_point() {
    let mut doc = CadDocument::new();
    let owned = doc.owned_dictionaries();
    // An INSERT naming no block record, with a null handle in its tag.
    let mut orphan = Insert::new("Missing", Vector3::ZERO);
    let mut tag = ExtendedDataRecord::new("AcDbBlockRepBTag");
    tag.add_value(XDataValue::Handle(Handle::NULL));
    orphan.common.extended_data.add_record(tag);
    let resolved = cad_kernel::resolve_dynamic_insert(&doc, &orphan, &owned);
    assert!(resolved.definition.is_none());
    assert!(resolved.record.is_none());
    assert!(resolved.graph.is_none());
    for index in [None, Some(&owned)] {
        assert!(cad_kernel::resolve_dynamic_definition(&doc, &orphan, index).is_none());
        assert!(cad_kernel::dynamic_evaluation_graph(&doc, Handle::NULL, index).is_none());
    }
    let info = cad_enablers::extract_dynamic_block_instance_in(&doc, &orphan, &owned);
    assert!(!info.is_dynamic);
    assert_eq!(info.definition_handle, None);
    assert_eq!(info.canonical_block_name, "Missing");
    assert_eq!(
        cad_scene_ir::resolve_effective_block_name_in(&doc, &orphan, &owned),
        ("Missing".to_owned(), false)
    );
    // A drawing with no INSERT extracts nothing.
    assert!(cad_enablers::extract_dynamic_blocks_from_entities(&doc, std::iter::empty()).is_empty());
    doc.add_entity(EntityType::Insert(orphan)).unwrap();
    assert!(cad_enablers::extract_all_dynamic_blocks(&doc).is_empty());
}
