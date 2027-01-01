//! Every edit gate that refuses dynamic blocks decides "dynamic" as inspect and the
//! block-definition export do: a DWG definition whose `ACAD_ENHANCEDBLOCK` dictionary
//! is reachable only through its owner (which `CadDocument::is_dynamic_block` misses)
//! is dynamic, so it is refused by the static-only gates and accepted by
//! `dynamic_params`.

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
        *slot = doc.add_entity(EntityType::Insert(insert)).expect("insert");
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

#[test]
fn dynamic_params_accept_what_inspect_lists_as_dynamic() {
    let (mut doc, _, [parent_ins, bench_ins]) = fixture();
    let params: BTreeMap<String, Value> = [("Width".to_owned(), json!(10.0))].into();
    let mut batch = Batch::new();
    // The owner-only definition is found; its empty graph has no such parameter.
    let err = super::dyn_block_eval::apply_dynamic_params(&mut doc, &mut batch, parent_ins, &params)
        .unwrap_err()
        .to_string();
    assert!(!err.contains("is not a dynamic block"), "{err}");
    // Negative: a static block is still refused as not dynamic.
    let err = super::dyn_block_eval::apply_dynamic_params(&mut doc, &mut batch, bench_ins, &params)
        .unwrap_err()
        .to_string();
    assert!(err.contains("'Bench' is not a dynamic block"), "{err}");
}
