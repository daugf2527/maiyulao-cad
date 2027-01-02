#![cfg(feature = "cli")]

use acadrust::{
    entities::{Dimension, DimensionAligned, DimensionLinear, Line, Solid},
    tables::BlockRecord,
    types::Vector3,
    CadDocument, DxfWriter, EntityType,
};
use serde_json::Value;
use std::process::Command;

fn run_cli(args: &[&str]) -> Value {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"));
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("CADPEEK_") || name.starts_with("MAIYULAO_") {
            cmd.env_remove(key);
        }
    }
    let out = cmd.args(args).output().expect("run maiyulao-cad");
    assert!(
        out.status.success(),
        "cli failed ({args:?}): {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("valid JSON stdout")
}

#[test]
fn query_dimension_exports_structured_geometry_and_typed_block_graphics() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");
    let path = dir.path().join("dims-structured.dxf");
    let mut doc = CadDocument::new();

    // Anonymous *D1 block containing 2 extension lines + 1 arrowhead solid.
    let mut record = BlockRecord::new("*D1");
    record.handle = doc.allocate_handle();
    record.block_entity_handle = doc.allocate_handle();
    record.block_end_handle = doc.allocate_handle();
    record.flags.anonymous = true;
    let blk_handle = record.handle;
    doc.block_records.add(record).expect("add *D1 block");
    let mut l1 = Line::from_coords(100.0, 50.0, 0.0, 100.0, 90.0, 0.0);
    l1.common.owner_handle = blk_handle;
    let mut l2 = Line::from_coords(200.0, 50.0, 0.0, 200.0, 90.0, 0.0);
    l2.common.owner_handle = blk_handle;
    let mut arrow = Solid::new(
        Vector3::new(100.0, 85.0, 0.0),
        Vector3::new(106.0, 87.0, 0.0),
        Vector3::new(106.0, 83.0, 0.0),
        Vector3::new(106.0, 83.0, 0.0),
    );
    arrow.common.owner_handle = blk_handle;
    let _ = doc.add_entity(EntityType::Line(l1));
    let _ = doc.add_entity(EntityType::Line(l2));
    let _ = doc.add_entity(EntityType::Solid(Box::new(arrow)));

    // 1. Rotated 30-deg linear dimension referencing *D1.
    let mut dl = DimensionLinear::horizontal(
        Vector3::new(100.0, 50.0, 0.0),
        Vector3::new(200.0, 50.0, 0.0),
    );
    dl.rotation = 30.0_f64.to_radians();
    dl.definition_point = Vector3::new(200.0, 85.0, 0.0);
    dl.base.text_middle_point = Vector3::new(150.0, 92.0, 0.0);
    dl.base.block_name = "*D1".to_string();
    let h_lin = doc
        .add_entity(EntityType::Dimension(Box::new(Dimension::Linear(dl))))
        .expect("add linear dim");

    // 2. Aligned dimension without anonymous block.
    let mut da = DimensionAligned::new(
        Vector3::new(10.0, 10.0, 0.0),
        Vector3::new(40.0, 50.0, 0.0),
    );
    da.definition_point = Vector3::new(20.0, 60.0, 0.0);
    da.base.text_middle_point = Vector3::new(25.0, 45.0, 0.0);
    let h_aln = doc
        .add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(da))))
        .expect("add aligned dim");

    DxfWriter::new(&doc)
        .write_to_file(&path)
        .expect("write dxf");
    let path_str = path.to_str().expect("utf8 path");

    let q = run_cli(&[
        "query",
        path_str,
        "--layout",
        "Model",
        "--type",
        "DIMENSION",
        "--include-points",
        "--no-rotate",
        "--json",
    ]);
    let rows = q["entities"].as_array().expect("entities");
    assert_eq!(rows.len(), 2);

    let r_lin = rows
        .iter()
        .find(|r| r["handle"].as_u64() == Some(h_lin.value()))
        .expect("linear dim row");
    let d_lin = r_lin["dimension"].as_object().expect("dimension object");
    assert_eq!(d_lin["dimension_type"], "linear");
    assert!((d_lin["defpoint1"][0].as_f64().unwrap() - 100.0).abs() < 1e-3);
    assert!((d_lin["defpoint2"][0].as_f64().unwrap() - 200.0).abs() < 1e-3);
    assert!((d_lin["dim_line_point"][1].as_f64().unwrap() - 85.0).abs() < 1e-3);
    assert!((d_lin["text_middle_point"][0].as_f64().unwrap() - 150.0).abs() < 1e-3);
    assert!((d_lin["angle_deg"].as_f64().unwrap() - 30.0).abs() < 1e-2);

    let gfx = d_lin["graphics"].as_object().expect("typed *D1 graphics");
    assert_eq!(gfx["lines"].as_array().unwrap().len(), 2);
    let solids = gfx["solids"].as_array().unwrap();
    assert_eq!(solids.len(), 1);
    assert_eq!(solids[0].as_array().unwrap().len(), 3, "arrowhead triangle deduplicated to 3 verts");

    let r_aln = rows
        .iter()
        .find(|r| r["handle"].as_u64() == Some(h_aln.value()))
        .expect("aligned dim row");
    let d_aln = r_aln["dimension"].as_object().expect("aligned dimension");
    assert_eq!(d_aln["dimension_type"], "aligned");
    assert!((d_aln["measured_cad"].as_f64().unwrap() - 50.0).abs() < 1e-2);

    // Without --include-points, both points and dimension detail are omitted.
    let q_no_pts = run_cli(&[
        "query",
        path_str,
        "--layout",
        "Model",
        "--type",
        "DIMENSION",
        "--no-rotate",
        "--json",
    ]);
    let rows_no = q_no_pts["entities"].as_array().expect("entities");
    assert!(rows_no.iter().all(|r| r["points"].as_array().unwrap().is_empty()));
    assert!(rows_no.iter().all(|r| r.get("dimension").is_none()));
}

#[test]
fn rotated_parent_keeps_both_endpoints_of_a_dimension_stroke() {
    use acadrust::entities::Insert;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    let mut doc = CadDocument::new();
    let mut add_block = |name: &str| {
        let mut block = BlockRecord::new(name);
        block.handle = doc.allocate_handle();
        block.block_entity_handle = doc.allocate_handle();
        block.block_end_handle = doc.allocate_handle();
        block.flags.anonymous = name.starts_with('*');
        let handle = block.handle;
        doc.block_records.add(block).unwrap();
        handle
    };
    let graphics = add_block("*D1");
    let parent = add_block("PARENT");
    let mut line = Line::from_coords(0., 100., 0., 100., 0., 0.);
    line.common.owner_handle = graphics;
    doc.add_entity(EntityType::Line(line)).unwrap();
    let mut dim = DimensionLinear::horizontal(Vector3::ZERO, Vector3::new(10., 0., 0.));
    dim.base.block_name = "*D1".into();
    let mut entity = EntityType::Dimension(Box::new(Dimension::Linear(dim)));
    entity.common_mut().owner_handle = parent;
    doc.add_entity(entity).unwrap();
    let mut insert = Insert::new("PARENT", Vector3::new(200., 200., 0.));
    insert.rotation = std::f64::consts::FRAC_PI_4;
    doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
    let path = dir.path().join("rotated.dxf");
    DxfWriter::new(&doc).write_to_file(&path).unwrap();
    let count = |window| {
        let out = run_cli(&[
            "query",
            path.to_str().unwrap(),
            "--type",
            "DIMENSION",
            "--no-rotate",
            "--bbox",
            window,
            "--json",
        ]);
        out["entities"].as_array().unwrap().len()
    };
    // (0,100) to (100,0) becomes a horizontal line at y = 200 + 100/sqrt(2).
    assert_eq!(count("129,270,130,271"), 1);
    assert_eq!(count("270,270,271,271"), 1);
    // Transforming all four corners of the line's local box would reach y=341.
    assert_eq!(count("199,340,201,342"), 0);
}
