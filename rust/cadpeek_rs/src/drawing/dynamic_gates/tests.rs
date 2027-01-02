//! Every edit gate that refuses dynamic blocks decides "dynamic" as inspect and the
//! block-definition export do: a DWG definition whose `ACAD_ENHANCEDBLOCK` dictionary
//! is reachable only through its owner (which `CadDocument::is_dynamic_block` misses)
//! is dynamic, so it is refused by the static-only gates and accepted as dynamic by
//! `dynamic_params`, which then refuses it by name because its parameters cannot be
//! read (`dynamic_block_properties` misses the owner-only graph).

use super::batch::Batch;
use acadrust::{
    entities::{Insert, Line},
    objects::{BlockEvaluationGraph, Dictionary, DynamicBlockData, DynamicBlockObject, ObjectType},
    tables::BlockRecord,
    types::DxfVersion,
    CadDocument, EntityType, Handle, Vector3,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn hex(h: Handle) -> String {
    format!("{:X}", h.value())
}

/// A DWG document with `Parent` (a dynamic definition whose graph is found only by
/// its owner) and `Bench` (a static block), one model-space INSERT of each.
fn fixture() -> (CadDocument, [Handle; 2], [Handle; 2]) {
    let mut doc = CadDocument::new();
    doc.dwg_source_version = Some(DxfVersion::AC1032);
    let mut records = [Handle::NULL; 2];
    for (slot, name) in records.iter_mut().zip(["Parent", "Bench"]) {
        let mut record = BlockRecord::new(name);
        record.handle = doc.allocate_handle();
        *slot = record.handle;
        doc.block_records.add(record).expect("add block");
        let mut line = Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
        line.common.owner_handle = *slot;
        doc.add_entity(EntityType::Line(line)).expect("block line");
    }
    let (root, node) = (doc.allocate_handle(), doc.allocate_handle());
    let mut dict = Dictionary::new();
    dict.handle = root;
    dict.owner = records[0];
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
    let model = doc.block_records.get("*Model_Space").expect("model").handle;
    let mut inserts = [Handle::NULL; 2];
    for (slot, (name, x)) in inserts.iter_mut().zip([("Parent", 0.0), ("Bench", 50.0)]) {
        let mut insert = Insert::new(name, Vector3::new(x, 0.0, 0.0));
        insert.common.owner_handle = model;
        *slot = doc.add_entity(EntityType::Insert(Box::new(insert))).expect("insert");
    }
    // The fixture is the case the native flag misses.
    assert!(!doc.is_dynamic_block(records[0]));
    (doc, records, inserts)
}

fn run(doc: &mut CadDocument, op: Value) -> Result<(), String> {
    Batch::new().run(doc, vec![op], true)
}

#[test]
fn dynamic_record_test_follows_the_owner_aware_graph() {
    let (doc, [parent, bench], _) = fixture();
    assert!(super::is_dynamic_block_record(&doc, parent));
    assert!(!super::is_dynamic_block_record(&doc, bench));
    // Extremes: a null handle and a handle naming no record.
    assert!(!super::is_dynamic_block_record(&doc, Handle::NULL));
    assert!(!super::is_dynamic_block_record(&doc, Handle::new(0xFFFF_FF00)));
}

#[test]
fn blockify_gate_decides_every_target_by_one_shared_index() {
    let (doc, [parent, bench], [parent_ins, bench_ins]) = fixture();
    let gate = |h: Handle, index: &cad_kernel::DynamicBlockIndex| {
        let ent = doc.get_entity(h).expect("target");
        super::block_ops::ensure_blockifiable_entity(&doc, ent, h, index)
    };
    // Positive: one index built from this drawing answers both targets, the nested
    // owner-only dynamic INSERT refused and the static one accepted, as the
    // unindexed record test does.
    let full = cad_kernel::DynamicBlockIndex::with_owned_dictionaries(doc.owned_dictionaries());
    assert!(super::is_dynamic_block_record_in(&doc, parent, Some(&full)));
    let err = gate(parent_ins, &full).unwrap_err().to_string();
    assert!(err.contains("blockify refuses dynamic"), "{err}");
    gate(bench_ins, &full).expect("static target");
    let fresh = cad_kernel::DynamicBlockIndex::default();
    assert!(gate(parent_ins, &fresh).is_err());
    gate(bench_ins, &fresh).expect("static target");

    // Negative: an index whose owner table lacks Parent proves each target asks only
    // the shared index; a per-target walk over every object would still refuse it.
    let blind = cad_kernel::DynamicBlockIndex::with_owned_dictionaries(Default::default());
    assert!(!super::is_dynamic_block_record_in(&doc, parent, Some(&blind)));
    assert!(super::is_dynamic_block_record_in(&doc, parent, None));
    gate(parent_ins, &blind).expect("blind index sees a static record");
    gate(bench_ins, &blind).expect("static target");
    assert!(!super::is_dynamic_block_record_in(&doc, bench, Some(&full)));
}

#[test]
fn rename_block_refuses_an_owner_only_dynamic_definition() {
    let (mut doc, _, _) = fixture();
    let err = run(
        &mut doc,
        json!({"op": "rename_block", "old_name": "Parent", "new_name": "Renamed"}),
    )
    .unwrap_err();
    assert!(err.contains("dynamic block 'Parent'"), "{err}");
    assert!(doc.block_records.contains("Parent"));
    // Negative: the static block still renames.
    run(&mut doc, json!({"op": "rename_block", "old_name": "Bench", "new_name": "Seat"}))
        .expect("static rename");
    assert!(doc.block_records.contains("Seat"));
}

#[test]
fn blockify_refuses_a_nested_owner_only_dynamic_insert() {
    let (mut doc, _, [parent_ins, bench_ins]) = fixture();
    let err = run(
        &mut doc,
        json!({"op": "blockify", "name": "Wrapped", "handles": [hex(parent_ins)], "base_point": [0, 0]}),
    )
    .unwrap_err();
    assert!(err.contains("blockify refuses dynamic"), "{err}");
    run(
        &mut doc,
        json!({"op": "blockify", "name": "Wrapped", "handles": [hex(bench_ins)], "base_point": [0, 0]}),
    )
        .expect("static blockify");
}

#[test]
fn batch_insert_expects_a_static_block_by_the_owner_aware_graph() {
    let (mut doc, _, _) = fixture();
    let add = |block: &str| {
        json!({"op": "add", "type": "insert", "layer": "0", "block": block, "at": [5, 5]})
    };
    let err = run(&mut doc, add("Parent")).unwrap_err();
    assert!(err.contains("expected static block"), "{err}");
    run(&mut doc, add("Bench")).expect("static insert");
}

/// Give `Parent`'s owner-only graph one Linear parameter named `Width` (0..10).
fn add_width_parameter(doc: &mut CadDocument) {
    use acadrust::objects::{
        BlockElement, BlockEvalExpression, BlockEvaluationNode, BlockLinearParameter,
        BlockParameter, BlockTwoPointParameter,
    };
    let lin_h = doc.allocate_handle();
    let mut lp = BlockLinearParameter::default();
    lp.distance_name = "Width".to_owned();
    lp.parameter = BlockTwoPointParameter {
        parameter: BlockParameter {
            element: BlockElement {
                eval: BlockEvalExpression { node_id: 1, ..Default::default() },
                ..Default::default()
            },
            show_properties: true,
            ..Default::default()
        },
        definition_base_point: Vector3::new(0.0, 0.0, 0.0),
        definition_end_point: Vector3::new(10.0, 0.0, 0.0),
        ..Default::default()
    };
    let mut lin_obj = DynamicBlockObject::new("BLOCKLINEARPARAMETER", "AcDbBlockLinearParameter");
    lin_obj.handle = lin_h;
    lin_obj.data = DynamicBlockData::LinearParameter(Box::new(lp));
    doc.objects.insert(lin_h, ObjectType::DynamicBlock(lin_obj));
    let graph = doc
        .objects
        .values_mut()
        .find_map(|o| match o {
            ObjectType::DynamicBlock(DynamicBlockObject {
                data: DynamicBlockData::EvaluationGraph(g),
                ..
            }) => Some(g),
            _ => None,
        })
        .expect("Parent graph");
    graph.nodes.push(BlockEvaluationNode { id: 1, expression: lin_h, ..Default::default() });
}

#[test]
fn dynamic_params_accept_what_inspect_lists_as_dynamic() {
    let (mut doc, _, [parent_ins, bench_ins]) = fixture();
    let params: BTreeMap<String, Value> = [("Width".to_owned(), json!(10.0))].into();
    let mut batch = Batch::new();
    // The owner-only definition is accepted as dynamic, then refused by name because
    // its parameters cannot be read, not with a misleading unknown-parameter error.
    let err = super::dyn_block_eval::apply_dynamic_params(&mut doc, &mut batch, parent_ins, &params)
        .unwrap_err()
        .to_string();
    assert!(!err.contains("is not a dynamic block"), "{err}");
    assert!(err.contains("dynamic parameters of block 'Parent' cannot be read"), "{err}");
    assert!(!err.contains("unknown dynamic parameter"), "{err}");
    // Negative: a static block is still refused as not dynamic.
    let err = super::dyn_block_eval::apply_dynamic_params(&mut doc, &mut batch, bench_ins, &params)
        .unwrap_err()
        .to_string();
    assert!(err.contains("'Bench' is not a dynamic block"), "{err}");
}

#[test]
fn dynamic_params_name_the_unreadable_owner_only_graph_even_when_it_has_the_parameter() {
    let (mut doc, [parent, _], [parent_ins, _]) = fixture();
    add_width_parameter(&mut doc);
    // The DWG property reader sees no graph, so it lists nothing for this definition.
    assert!(doc.dynamic_block_properties(parent, Some(parent_ins)).expect("props").is_empty());
    let params: BTreeMap<String, Value> = [("Width".to_owned(), json!(20.0))].into();
    let apply = |doc: &mut CadDocument| {
        super::dyn_block_eval::apply_dynamic_params(doc, &mut Batch::new(), parent_ins, &params)
    };
    let err = apply(&mut doc).unwrap_err().to_string();
    assert!(err.contains("dynamic parameters of block 'Parent' cannot be read"), "{err}");
    assert!(!err.contains("unknown dynamic parameter"), "{err}");
    // Nothing was written: the INSERT still names the definition.
    let name = doc
        .get_entity(parent_ins)
        .and_then(cad_kernel::as_insert)
        .map(|i| i.block_name.clone());
    assert_eq!(name.as_deref(), Some("Parent"));

    // Control: the same graph outside a DWG read is found by the reader through
    // `extension_dictionary_handle`, so the parameter is listed and edits.
    doc.dwg_source_version = None;
    assert!(doc.is_dynamic_block(parent));
    apply(&mut doc).expect("readable graph edits");
}
