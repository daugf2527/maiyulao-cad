use super::{collect_quantities, scene_ir, QuantityScope};
use acadrust::entities::{EntityType, Insert};
use acadrust::objects::{
    BlockRepresentationData, Dictionary, DynamicBlockData, DynamicBlockObject, ObjectType,
};
use acadrust::tables::BlockRecord;
use acadrust::types::{Handle, Vector3};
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
