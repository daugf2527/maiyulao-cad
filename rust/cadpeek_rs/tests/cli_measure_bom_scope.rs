#![cfg(feature = "cli")]
//! Dynamic variants follow the measured placements, independently of the output page.

use acadrust::{
    entities::{Insert, Line},
    tables::{BlockRecord, Layer},
    xdata::{ExtendedDataRecord, XDataValue},
    CadDocument, DxfReader, DxfWriter, EntityType, Handle, Vector3,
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
    let id = add_nested_valve(&mut doc);
    (doc, id)
}

fn add_nested_valve(doc: &mut CadDocument) -> String {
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
    let handle = doc.add_entity(EntityType::Insert(Box::new(part))).unwrap();
    hex(handle)
}

/// Sheet `A` with two viewports on the same Model window around (11, 1), built by the CLI's own
/// `annotate --create`, so the views are what the scene expands rather than a hand-made VIEWPORT.
fn sheet_with_two_views() -> CadDocument {
    let ws = support::hermetic_tempdir();
    let view =
        |x: u32| json!({"center": [x, 150], "size": [80, 80], "view_center": [11, 1], "scale": 1});
    let spec = json!({"units": "mm",
        "layouts": [{"name": "A", "paper_mm": [420, 297], "viewports": [view(100), view(300)]}],
        "entities": [{"type": "line", "from": [900, 900], "to": [901, 900]}]});
    let (input, out) = (ws.path().join("create.json"), ws.path().join("sheet.dxf"));
    std::fs::write(&input, spec.to_string()).unwrap();
    let created = support::hermetic_cmd()
        .args(["annotate", "--create", support::path_str(&input), "-o", support::path_str(&out)])
        .output()
        .unwrap();
    assert!(created.status.success(), "{}", String::from_utf8_lossy(&created.stderr));
    DxfReader::from_file(&out).unwrap().read().unwrap()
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

/// Every reported scene row carries exactly one handle, one path and one space, index-aligned,
/// and the path ends in that handle. `count` is the number of distinct physical placements
/// (distinct paths), never the number of rows: a Model placement seen through two viewports, or
/// listed for Model and a viewport, is one valve. Returns the `(space, path)` pairs in reported
/// order, after checking that no two entries name the same row.
fn placements(variant: &Value) -> Vec<(Value, Value)> {
    let handles = variant["insert_handles"].as_array().unwrap();
    let paths = variant["insert_handle_paths"].as_array().unwrap();
    let spaces = variant["insert_spaces"].as_array().unwrap();
    let count = usize::try_from(variant["count"].as_u64().unwrap()).unwrap();
    assert_eq!(paths.len(), handles.len(), "{variant}");
    assert_eq!(spaces.len(), handles.len(), "{variant}");
    for (handle, path) in handles.iter().zip(paths) {
        assert_eq!(path.as_array().unwrap().last(), Some(handle), "{variant}");
    }
    let physical: std::collections::HashSet<String> = paths.iter().map(Value::to_string).collect();
    assert_eq!(physical.len(), count, "count must be the distinct physical placements: {variant}");
    let pairs: Vec<_> = spaces.iter().cloned().zip(paths.iter().cloned()).collect();
    for (i, pair) in pairs.iter().enumerate() {
        assert!(!pairs[..i].contains(pair), "placement reported twice: {variant}");
    }
    pairs
}

fn placement_paths(variant: &Value) -> Vec<Value> {
    placements(variant).into_iter().map(|(_, path)| path).collect()
}

fn row_placements(page: &Value) -> Vec<(Value, Value)> {
    let rows = page["instances"].as_array().unwrap();
    rows.iter().map(|r| (r["space"].clone(), r["insert_handle_path"].clone())).collect()
}

#[test]
fn variants_count_the_filtered_placements_of_a_nested_dynamic_insert() {
    let (mut doc, id) = nested_valve();
    let mut outer = Vec::new();
    for x in [10., 110.] {
        let placed = Insert::new("ASSEMBLY", Vector3::new(x, 1., 0.));
        outer.push(hex(doc.add_entity(EntityType::Insert(Box::new(placed))).unwrap()));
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
    assert_eq!(placements(v)[1], row_placements(&page)[0]);
    let one = run(&["--bbox", "9,0,14,3", "--only", "blocks"]);
    let v = &one["dynamic_bom_variants"][0];
    assert_eq!(v["count"], 1);
    assert_eq!(v["insert_handles"], json!([id]));
    assert_eq!(placement_paths(v), vec![json!([outer[0], id])]);
    let empty = run(&["--layer", "NO_MATCH"]);
    assert!(empty.get("dynamic_bom_variants").is_none());
    // Nothing was cut off, so nothing claims to be a lower bound.
    for out in [&page, &one, &empty] {
        assert!(out.get("dynamic_bom_degraded_reasons").is_none(), "{out}");
    }
}

#[test]
fn variants_of_a_truncated_minsert_say_they_are_a_lower_bound() {
    let (mut doc, id) = nested_valve();
    // 205 rows of ASSEMBLY: the scene expands at most 200 MINSERT rows.
    let mut grid = Insert::new("ASSEMBLY", Vector3::new(0., 0., 0.));
    grid.row_count = 205;
    grid.row_spacing = 10.;
    doc.add_entity(EntityType::Insert(Box::new(grid))).unwrap();
    let run = measure(&doc);
    for args in [&["--only", "blocks"][..], &["--instances", "--block", "valv", "--limit", "1"]] {
        let out = run(args);
        let v = &out["dynamic_bom_variants"][0];
        assert_eq!(v["insert_handles"][0], json!(id), "{out}");
        let count = v["count"].as_u64().unwrap();
        assert!(count > 0 && count < 205, "{args:?}: {v}");
        let reasons = out["dynamic_bom_degraded_reasons"].as_array();
        assert!(reasons.is_some_and(|r| !r.is_empty()), "{args:?}: {out}");
    }
}

/// Two identical HYDRANTs stacked at one point and a third elsewhere, on layer 0.
fn stacked_hydrants() -> CadDocument {
    let mut doc = CadDocument::new();
    let mut block = BlockRecord::new("HYDRANT");
    block.handle = doc.allocate_handle();
    let mut line = Line::from_coords(0., 0., 0., 2., 0., 0.);
    line.common.owner_handle = block.handle;
    doc.block_records.add(block).unwrap();
    doc.add_entity(EntityType::Line(line)).unwrap();
    for x in [100., 100., 500.] {
        doc.add_entity(EntityType::Insert(Box::new(Insert::new("HYDRANT", Vector3::new(x, 1., 0.)))))
            .unwrap();
    }
    doc
}

#[test]
fn duplicate_count_follows_the_same_layer_and_region_as_the_variants() {
    let run = measure(&stacked_hydrants());
    let dups = |args: &[&str]| run(args)["overlapping_block_duplicates_count"].clone();
    assert_eq!(dups(&["--only", "blocks"]), 1);
    assert_eq!(dups(&["--only", "blocks", "--layer", "0"]), 1);
    assert_eq!(dups(&["--only", "blocks", "--bbox", "99,0,103,3"]), 1);
    // A layer or a region that leaves the stacked pair out reports none of it.
    assert_eq!(dups(&["--only", "blocks", "--layer", "NO_MATCH"]), 0);
    assert_eq!(dups(&["--only", "blocks", "--bbox", "499,0,503,3"]), 0);
    assert_eq!(dups(&["--instances", "--layer", "NO_MATCH"]), 0);
    assert_eq!(dups(&["--instances", "--block", "hydr"]), 1);
}

/// #1578 review: a stack whose copies sit on different layers. acadrust names the first copy
/// (`PIPE_A`) the original and the rest duplicates; the count must not depend on that order.
#[test]
fn duplicate_count_does_not_depend_on_which_copy_of_a_stack_is_the_original() {
    let mut doc = stacked_hydrants();
    for name in ["PIPE_A", "PIPE_B"] {
        doc.layers.add(Layer::new(name)).unwrap();
    }
    // A HYDRANT stack at (300, 1): the first copy on PIPE_A, then two on PIPE_B.
    for layer in ["PIPE_A", "PIPE_B", "PIPE_B"] {
        let mut copy = Insert::new("HYDRANT", Vector3::new(300., 1., 0.));
        copy.common.layer = layer.into();
        doc.add_entity(EntityType::Insert(Box::new(copy))).unwrap();
    }
    let run = measure(&doc);
    let dups = |args: &[&str]| run(args)["overlapping_block_duplicates_count"].clone();
    // Layer 0 pair + the three-copy stack (two extra copies).
    assert_eq!(dups(&["--only", "blocks"]), 3);
    assert_eq!(dups(&["--only", "blocks", "--bbox", "299,0,303,3"]), 2);
    // Only the original selected: nothing overlaps it.
    assert_eq!(dups(&["--only", "blocks", "--layer", "PIPE_A"]), 0);
    assert_eq!(dups(&["--instances", "--layer", "PIPE_A"]), 0);
    // Original left out: the two PIPE_B copies still overlap each other once.
    assert_eq!(dups(&["--only", "blocks", "--layer", "PIPE_B"]), 1);
    assert_eq!(dups(&["--instances", "--layer", "PIPE_B"]), 1);
}

/// The script host (`cad.measure`, `doc.measure`) answers `instances: true` from the same
/// placements as the CLI: same layer, block and region, nested dynamic INSERTs included.
#[cfg(feature = "agent-compiler")]
#[test]
fn script_measure_instances_reports_the_same_scoped_variants_as_the_cli() {
    use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
    let (mut doc, id) = nested_valve();
    let mut outer = Vec::new();
    for x in [10., 110.] {
        let placed = Insert::new("ASSEMBLY", Vector3::new(x, 1., 0.));
        outer.push(hex(doc.add_entity(EntityType::Insert(Box::new(placed))).unwrap()));
    }
    let ws = support::hermetic_tempdir();
    DxfWriter::new(&doc).write_to_file(ws.path().join("nested.dxf")).unwrap();
    let script = r#"
const o = {instances: true, block: "valv", no_rotate: true};
const d = cad.open("nested.dxf");
const pick = (r) => [r.dynamic_bom_variants ?? null, r.overlapping_block_duplicates_count];
return [
  pick(cad.measure("nested.dxf", o)),
  pick(d.measure(o)),
  pick(d.measure({...o, bbox: [9, 0, 14, 3]})),
  pick(d.measure({...o, layer: "NO_MATCH"})),
  pick(cad.measure("nested.dxf", {instances: true, block: "ASSEMBLY", no_rotate: true})),
];
"#;
    let opts = CompilerEvalOpts {
        workspace: Some(ws.path().to_path_buf()),
        filename: "test.js".to_owned(),
        ..CompilerEvalOpts::default()
    };
    let got = eval_cad_script(script, &opts).expect("script")["result"].clone();
    let cli = measure(&doc)(&["--instances", "--block", "valv"]);
    let both = &cli["dynamic_bom_variants"];
    assert_eq!(both[0]["count"], 2, "{cli}");
    assert_eq!(got[0], json!([both, 0]));
    assert_eq!(got[1], got[0]);
    let one = &got[2][0][0];
    assert_eq!(one["count"], 1, "{got}");
    assert_eq!(placement_paths(one), vec![json!([outer[0], id])]);
    assert_eq!(got[3], json!([null, 0]));
    // ASSEMBLY rows are not VALVE placements: the block filter scopes the variants too.
    assert_eq!(got[4], json!([null, 0]));
}

/// #1578 review: `layout: "all"` in the script host reports the variants and the duplicate count
/// of every layout's rows, as `measure --layout all --instances` does on the CLI and MCP.
#[cfg(feature = "agent-compiler")]
#[test]
fn script_measure_all_layouts_instances_reports_the_same_scoped_variants_as_the_cli() {
    use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
    let mut doc = sheet_with_two_views();
    add_nested_valve(&mut doc);
    for x in [10., 500.] {
        doc.add_entity(EntityType::Insert(Box::new(Insert::new("ASSEMBLY", Vector3::new(x, 1., 0.)))))
            .unwrap();
    }
    let ws = support::hermetic_tempdir();
    DxfWriter::new(&doc).write_to_file(ws.path().join("sheet.dxf")).unwrap();
    let script = r#"
const o = {layout: "all", instances: true, block: "valv", no_rotate: true};
const pick = (r) => [r.dynamic_bom_variants ?? null, r.overlapping_block_duplicates_count];
return [
  pick(cad.measure("sheet.dxf", o)),
  pick(cad.open("sheet.dxf").measure(o)),
  pick(cad.measure("sheet.dxf", {...o, layer: "NO_MATCH"})),
];
"#;
    let opts = CompilerEvalOpts {
        workspace: Some(ws.path().to_path_buf()),
        filename: "test.js".to_owned(),
        ..CompilerEvalOpts::default()
    };
    let got = eval_cad_script(script, &opts).expect("script")["result"].clone();
    let cli = measure(&doc)(&["--layout", "all", "--instances", "--block", "valv"]);
    let variants = &cli["dynamic_bom_variants"];
    // Two physical valves across Model and the sheet's two views (four joinable rows).
    assert_eq!(variants[0]["count"], 2, "{cli}");
    assert_eq!(variants[0]["insert_handles"].as_array().unwrap().len(), 4, "{cli}");
    assert_eq!(got[0], json!([variants, 0]), "{got}");
    assert_eq!(got[1], got[0]);
    assert_eq!(got[2], json!([null, 0]));
}

/// An INSERT of a block the drawing never defines is dropped without truncating the scene, so
/// the counts are still a lower bound and say so; nothing else degrades them.
#[test]
fn variants_beside_an_unresolved_block_reference_say_they_are_a_lower_bound() {
    let (mut doc, id) = nested_valve();
    doc.add_entity(EntityType::Insert(Box::new(Insert::new("ASSEMBLY", Vector3::new(10., 1., 0.)))))
        .unwrap();
    doc.add_entity(EntityType::Insert(Box::new(Insert::new("MISSING", Vector3::new(50., 1., 0.)))))
        .unwrap();
    let run = measure(&doc);
    for args in [&["--only", "blocks"][..], &["--instances", "--block", "valv"]] {
        let out = run(args);
        let v = &out["dynamic_bom_variants"][0];
        assert_eq!(v["insert_handles"], json!([id]), "{args:?}: {out}");
        let reasons = &out["dynamic_bom_degraded_reasons"];
        assert_eq!(reasons, &json!(["unresolved_block_refs(1)"]), "{args:?}: {out}");
    }
}

#[test]
fn variants_tell_minsert_cells_of_a_nested_dynamic_insert_apart() {
    let (mut doc, id) = nested_valve();
    let single = Insert::new("ASSEMBLY", Vector3::new(10., 1., 0.));
    let single = hex(doc.add_entity(EntityType::Insert(Box::new(single))).unwrap());
    let mut grid = Insert::new("ASSEMBLY", Vector3::new(300., 1., 0.));
    grid.column_count = 2;
    grid.column_spacing = 50.;
    let grid = hex(doc.add_entity(EntityType::Insert(Box::new(grid))).unwrap());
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

#[test]
fn variants_tell_viewport_placements_of_one_model_insert_apart() {
    let mut doc = sheet_with_two_views();
    let id = add_nested_valve(&mut doc);
    // One placement inside the window both viewports show, one outside it.
    let mut outer = Vec::new();
    for x in [10., 500.] {
        let placed = Insert::new("ASSEMBLY", Vector3::new(x, 1., 0.));
        outer.push(hex(doc.add_entity(EntityType::Insert(Box::new(placed))).unwrap()));
    }
    let run = measure(&doc);
    let sheet = run(&["--layout", "A", "--instances", "--block", "valv"]);
    let v = &sheet["dynamic_bom_variants"][0];
    // One physical valve, drawn twice on the sheet: one BOM unit, two joinable rows.
    assert_eq!(v["count"], 1);
    assert_eq!(v["insert_handles"], json!([id, id]));
    // The same Model placement through both views: the path repeats, the space does not.
    assert_eq!(placement_paths(v), vec![json!([outer[0], id]), json!([outer[0], id])]);
    let seen = placements(v);
    assert!(seen.iter().all(|(s, _)| s.as_str().unwrap().starts_with("A:VP")), "{v}");
    assert_eq!(seen, row_placements(&sheet));
    // --layout all lists the Model placements too, the one outside the views included.
    let all = run(&["--layout", "all", "--instances", "--block", "valv"]);
    let v = &all["dynamic_bom_variants"][0];
    // Two physical valves: Model and the sheet never add the same placement twice (#6.24),
    // while the rows still list all four (space, path) pairs.
    assert_eq!(v["count"], 2);
    assert_eq!(v["insert_handles"].as_array().unwrap().len(), 4, "{v}");
    let mut expected = vec![
        (json!("Model"), json!([outer[0], id])),
        (json!("Model"), json!([outer[1], id])),
    ];
    expected.extend(seen);
    assert_eq!(placements(v), expected);
    assert_eq!(expected, row_placements(&all));
    // Without --instances, sheet statistics count only what is drawn on the paper itself.
    let stats = run(&["--layout", "A", "--only", "blocks"]);
    assert!(stats.get("dynamic_bom_variants").is_none(), "{stats}");
}
