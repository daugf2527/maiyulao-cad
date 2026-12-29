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
fn one_resolution_serves_name_graph_and_batch_with_or_without_the_index() {
    let mut doc = CadDocument::new();
    // A DWG record may arrive without its dictionary handle; only the owner links it.
    doc.dwg_source_version = Some(DxfVersion::AC1032);
    let mut add_record = |name: &str, anonymous: bool| {
        let mut record = BlockRecord::new(name);
        record.handle = doc.allocate_handle();
        record.flags.anonymous = anonymous;
        let handle = record.handle;
        doc.block_records.add(record).unwrap();
        handle
    };
    let parent = add_record("Parent", false);
    let bench = add_record("Bench", false);
    add_record("*U1", true);
    add_record("*U2", true);

    let root = doc.allocate_handle();
    let node = doc.allocate_handle();
    let mut dict = Dictionary::new();
    dict.handle = root;
    dict.owner = parent;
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

    let insert = |name: &str, x: f64| EntityType::Insert(Insert::new(name, Vector3::new(x, 0.0, 0.0)));
    doc.add_entity(insert("Parent", 0.0)).unwrap();
    doc.add_entity(insert("Bench", 10.0)).unwrap();
    let evaluated = doc.add_entity(insert("*U1", 20.0)).unwrap();
    attach_representation(&mut doc, evaluated, parent);
    let mut tagged = Insert::new("*U2", Vector3::new(30.0, 0.0, 0.0));
    let mut tag = ExtendedDataRecord::new("AcDbBlockRepBTag");
    tag.add_value(XDataValue::Handle(parent));
    tagged.common.extended_data.add_record(tag);
    doc.add_entity(EntityType::Insert(tagged)).unwrap();
    // Extreme: a reference to a record the drawing does not have.
    doc.add_entity(insert("Ghost", 40.0)).unwrap();
    // A static reference kept only by its purge preventer still counts as dynamic.
    let mut kept = Insert::new("Bench", Vector3::new(50.0, 0.0, 0.0));
    kept.common
        .extended_data
        .add_record(ExtendedDataRecord::new("AcDbDynamicBlockPurgePreventer"));
    doc.add_entity(EntityType::Insert(kept)).unwrap();

    let owned = doc.owned_dictionaries();
    // The index maps the root dictionary under the NULL owner; NULL owns nothing.
    for index in [None, Some(&owned)] {
        assert_eq!(cad_kernel::extension_dictionary(&doc, Handle::NULL, index), None);
        assert_eq!(cad_kernel::extension_dictionary(&doc, parent, index), Some(root));
        assert_eq!(cad_kernel::extension_dictionary(&doc, bench, index), None);
    }

    let inserts: Vec<&Insert> = doc.entities().filter_map(cad_kernel::as_insert).collect();
    assert_eq!(inserts.len(), 6);
    for &ins in &inserts {
        let raw = ins.block_name.as_str();
        // (dynamic definition, record parameters are read from, has a graph)
        let (definition, record, graph) = match raw {
            "Parent" | "*U1" | "*U2" => (Some(parent), Some(parent), true),
            "Bench" => (None, Some(bench), false),
            "Ghost" => (None, None, false),
            other => panic!("unexpected INSERT {other}"),
        };
        for index in [None, Some(&owned)] {
            let resolved = cad_kernel::resolve_dynamic_insert(&doc, ins, index);
            assert_eq!(resolved.definition.map(|r| r.handle), definition, "{raw}");
            assert_eq!(
                cad_kernel::resolve_dynamic_definition(&doc, ins, index).map(|r| r.handle),
                definition,
                "{raw}"
            );
            assert_eq!(resolved.record.map(|r| r.handle), record, "{raw}");
            assert_eq!(resolved.graph.is_some(), graph, "{raw}");
            // The graph handed back is the record's own graph, not a second copy.
            let looked_up = record.and_then(|h| cad_kernel::dynamic_evaluation_graph(&doc, h, index));
            assert!(
                match (resolved.graph, looked_up) {
                    (Some(a), Some(b)) => std::ptr::eq(a, b),
                    (None, None) => true,
                    _ => false,
                },
                "{raw}"
            );
        }
        assert_eq!(
            cad_enablers::extract_dynamic_block_instance_with(&doc, ins, Some(&owned)),
            cad_enablers::extract_dynamic_block_instance(&doc, ins),
            "{raw}"
        );
    }

    // The batch decides static INSERTs before reading any parameter, and keeps
    // exactly the INSERTs the per-INSERT extraction marks dynamic, in order.
    let expected: Vec<_> = inserts
        .iter()
        .map(|ins| cad_enablers::extract_dynamic_block_instance(&doc, ins))
        .filter(|info| info.is_dynamic)
        .collect();
    let batch = cad_enablers::extract_dynamic_blocks_from_entities(&doc, doc.entities());
    assert_eq!(batch, expected);
    let kept: Vec<_> = batch
        .iter()
        .map(|info| (info.raw_block_name.as_str(), info.has_purge_preventer))
        .collect();
    assert_eq!(
        kept,
        [("Parent", false), ("*U1", false), ("*U2", false), ("Bench", true)]
    );
    // Extreme: no INSERT at all yields nothing.
    assert!(cad_enablers::extract_dynamic_blocks_from_entities(&doc, std::iter::empty::<&EntityType>()).is_empty());
}
