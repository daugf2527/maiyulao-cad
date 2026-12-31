#![cfg(feature = "cli")]
//! Dynamic variants follow the measured placements, independently of the output page.

use acadrust::{
    entities::{Insert, Line},
    tables::BlockRecord,
    xdata::{ExtendedDataRecord, XDataValue},
    CadDocument, DxfWriter, EntityType, Handle, Vector3,
};
use serde_json::{json, Value};
mod support;

fn hex(handle: Handle) -> String {
    format!("{:X}", handle.value())
}

/// `VALVE` (one LINE) nested as a dynamic INSERT inside `ASSEMBLY`. Returns the document and
/// the handle of that single source INSERT, which every placement of `ASSEMBLY` re-expands.
fn nested_valve() -> (CadDocument, String) {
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
    (doc, hex(handle))
}

fn measure(doc: &CadDocument) -> impl Fn(&[&str]) -> Value {
    let ws = support::hermetic_tempdir();
    let path = ws.path().join("nested.dxf");
    DxfWriter::new(doc).write_to_file(&path).unwrap();
    move |args: &[&str]| -> Value {
        let _keep = &ws;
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
    }
}

/// Every counted placement carries exactly one handle and one path, index-aligned, and the
/// path ends in that handle. Returns the paths in the order they were reported.
fn placement_paths(variant: &Value) -> Vec<Value> {
    let handles = variant["insert_handles"].as_array().unwrap();
    let paths = variant["insert_handle_paths"].as_array().unwrap();
    let count = usize::try_from(variant["count"].as_u64().unwrap()).unwrap();
    assert_eq!(handles.len(), count, "{variant}");
    assert_eq!(paths.len(), count, "{variant}");
    for (handle, path) in handles.iter().zip(paths) {
        assert_eq!(path.as_array().unwrap().last(), Some(handle), "{variant}");
    }
    paths.clone()
}

#[test]
fn variants_count_the_filtered_placements_of_a_nested_dynamic_insert() {
    let (mut doc, id) = nested_valve();
    let mut outer = Vec::new();
    for x in [10., 110.] {
        let placed = Insert::new("ASSEMBLY", Vector3::new(x, 1., 0.));
        outer.push(hex(doc.add_entity(EntityType::Insert(placed)).unwrap()));
    }
    let run = measure(&doc);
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
    let rows = page["instances"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    let v = &page["dynamic_bom_variants"][0];
    assert_eq!(v["canonical_block_name"], "VALVE");
    assert_eq!(v["count"], 2);
    // Both placements expand the same source INSERT, so the handle repeats by design...
    assert_eq!(v["insert_handles"], json!([id, id]));
    // ...and the path names which ASSEMBLY each one came through, in pager order. The page
    // returned the second placement; the variant still covers both, off-page included.
    let paths = placement_paths(v);
    assert_eq!(paths, vec![json!([outer[0], id]), json!([outer[1], id])]);
    assert_eq!(rows[0]["insert_handle_path"], paths[1]);
    let one = run(&["--bbox", "9,0,14,3", "--only", "blocks"]);
    let v = &one["dynamic_bom_variants"][0];
    assert_eq!(v["count"], 1);
    assert_eq!(v["insert_handles"], json!([id]));
    assert_eq!(placement_paths(v), vec![json!([outer[0], id])]);
    let empty = run(&["--layer", "NO_MATCH"]);
    assert!(empty.get("dynamic_bom_variants").is_none());
}

#[test]
fn variants_tell_minsert_cells_of_a_nested_dynamic_insert_apart() {
    let (mut doc, id) = nested_valve();
    let single = Insert::new("ASSEMBLY", Vector3::new(10., 1., 0.));
    let single = hex(doc.add_entity(EntityType::Insert(single)).unwrap());
    let mut grid = Insert::new("ASSEMBLY", Vector3::new(300., 1., 0.));
    grid.column_count = 2;
    grid.column_spacing = 50.;
    let grid = hex(doc.add_entity(EntityType::Insert(grid)).unwrap());
    let run = measure(&doc);
    let all = run(&["--only", "blocks"]);
    let v = &all["dynamic_bom_variants"][0];
    assert_eq!(v["count"], 3);
    assert_eq!(v["insert_handles"], json!([id, id, id]));
    // One MINSERT, two cells: the same INSERT path prefix, told apart by its `[row,col]`.
    assert_eq!(
        placement_paths(v),
        vec![
            json!([single, id]),
            json!([format!("{grid}[0,0]"), id]),
            json!([format!("{grid}[0,1]"), id]),
        ]
    );
    let cell = run(&["--bbox", "349,0,353,3", "--only", "blocks"]);
    let v = &cell["dynamic_bom_variants"][0];
    assert_eq!(v["count"], 1);
    assert_eq!(placement_paths(v), vec![json!([format!("{grid}[0,1]"), id])]);
}
