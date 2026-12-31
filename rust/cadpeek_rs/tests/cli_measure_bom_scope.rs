#![cfg(feature = "cli")]
//! Dynamic variants follow the measured placements, independently of the output page.

use acadrust::{
    entities::{Insert, Line},
    tables::BlockRecord,
    xdata::{ExtendedDataRecord, XDataValue},
    CadDocument, DxfWriter, EntityType, Vector3,
};
use serde_json::Value;
mod support;

#[test]
fn variants_count_the_filtered_placements_of_a_nested_dynamic_insert() {
    let mut doc = CadDocument::new();
    let mut leaf = BlockRecord::new("VALVE");
    leaf.handle = doc.allocate_handle();
    let mut line = Line::from_coords(0., 0., 0., 2., 0., 0.);
    line.common.owner_handle = leaf.handle;
    doc.block_records.add(leaf).unwrap();
    doc.add_entity(EntityType::Line(line)).unwrap();
    let mut assembly = BlockRecord::new("ASSEMBLY");
    assembly.handle = doc.allocate_handle();
    let mut part = Insert::new("VALVE", Vector3::ZERO);
    part.common.owner_handle = assembly.handle;
    part.common.extended_data.add_record(ExtendedDataRecord {
        application_name: "AcDbDynamicBlockPurgePreventer".into(),
        values: vec![XDataValue::String("marker".into())],
    });
    doc.block_records.add(assembly).unwrap();
    let handle = doc.add_entity(EntityType::Insert(part)).unwrap();
    for x in [10., 110.] {
        let placed = Insert::new("ASSEMBLY", Vector3::new(x, 1., 0.));
        doc.add_entity(EntityType::Insert(placed)).unwrap();
    }
    let ws = support::hermetic_tempdir();
    let path = ws.path().join("nested.dxf");
    DxfWriter::new(&doc).write_to_file(&path).unwrap();
    let run = |args: &[&str]| -> Value {
        let out = support::hermetic_cmd()
            .arg("measure")
            .arg(support::path_str(&path))
            .args(["--no-rotate", "--json"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let page = run(&[
        "--instances",
        "--block",
        "valv",
        "--limit",
        "1",
        "--offset",
        "1",
    ]);
    assert_eq!(page["total"], 2);
    assert_eq!(page["instances"].as_array().unwrap().len(), 1);
    let v = &page["dynamic_bom_variants"][0];
    assert_eq!(v["canonical_block_name"], "VALVE");
    assert_eq!(v["count"], 2);
    let id = format!("{:X}", handle.value());
    assert_eq!(v["insert_handles"], serde_json::json!([id, id]));
    let one = run(&["--bbox", "9,0,14,3", "--only", "blocks"]);
    assert_eq!(one["dynamic_bom_variants"][0]["count"], 1);
    let empty = run(&["--layer", "NO_MATCH"]);
    assert!(empty.get("dynamic_bom_variants").is_none());
}
