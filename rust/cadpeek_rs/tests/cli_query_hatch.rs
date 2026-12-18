#![cfg(feature = "cli")]

use acadrust::{
    entities::{
        hatch::{
            BoundaryEdge, BoundaryPath, BoundaryPathFlags, HatchPattern, HatchPatternLine,
            HatchPatternType, HatchStyleType, PolylineEdge,
        },
        Hatch,
    },
    types::Vector2,
    CadDocument, DxfWriter, EntityType,
};
use serde_json::{json, Value};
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
        "cli failed ({args:?}): stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("valid JSON stdout")
}

#[test]
fn query_hatch_exports_pattern_metadata_and_classified_boundary_loops() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");
    let path = dir.path().join("hatch-structured.dxf");
    let mut doc = CadDocument::new();

    let mut hatch = Hatch::new();
    hatch.is_solid = false;
    hatch.style = HatchStyleType::Normal;
    hatch.pattern_type = HatchPatternType::Predefined;
    hatch.pattern_scale = 2.5;
    hatch.pattern_angle = 45.0_f64.to_radians();
    let mut pat = HatchPattern::new("ANSI31");
    pat.add_line(HatchPatternLine {
        angle: 45.0_f64.to_radians(),
        base_point: Vector2::new(10.0, 20.0),
        offset: Vector2::new(0.0, 3.175),
        dash_lengths: Vec::new(),
    });
    hatch.pattern = pat;

    // Loop 0: primary outer square [0,0..100,100] with one bulged edge.
    let mut outer_flags = BoundaryPathFlags::POLYLINE;
    outer_flags.set_external(true);
    let mut outer = BoundaryPath::with_flags(outer_flags);
    let mut outer_pe = PolylineEdge::new(Vec::new(), true);
    outer_pe.add_vertex(Vector2::new(0.0, 0.0), 0.25);
    outer_pe.add_vertex(Vector2::new(100.0, 0.0), 0.0);
    outer_pe.add_vertex(Vector2::new(100.0, 100.0), 0.0);
    outer_pe.add_vertex(Vector2::new(0.0, 100.0), 0.0);
    outer.add_edge(BoundaryEdge::Polyline(outer_pe));
    hatch.add_path(outer);

    // Loop 1: interior hole [25,25..55,55] inside Loop 0.
    let mut hole = BoundaryPath::with_flags(BoundaryPathFlags::POLYLINE);
    hole.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(
        vec![
            Vector2::new(25.0, 25.0),
            Vector2::new(55.0, 25.0),
            Vector2::new(55.0, 55.0),
            Vector2::new(25.0, 55.0),
        ],
        true,
    )));
    hatch.add_path(hole);

    // Loop 2: separate disjoint square [200,0..250,50].
    let mut disjoint = BoundaryPath::with_flags(BoundaryPathFlags::POLYLINE);
    disjoint.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(
        vec![
            Vector2::new(200.0, 0.0),
            Vector2::new(250.0, 0.0),
            Vector2::new(250.0, 50.0),
            Vector2::new(200.0, 50.0),
        ],
        true,
    )));
    hatch.add_path(disjoint);

    doc.add_entity(EntityType::Hatch(Box::new(hatch)))
        .expect("add hatch");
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
        "HATCH",
        "--include-points",
        "--no-rotate",
        "--json",
    ]);
    let row = &q["entities"].as_array().expect("entities")[0];
    let h = row["hatch"].as_object().expect("hatch structured object");

    // Verify pattern metadata.
    let pat_meta = h["pattern"].as_object().expect("pattern");
    assert_eq!(pat_meta["name"], "ANSI31");
    assert_eq!(pat_meta["is_solid"], false);
    assert_eq!(pat_meta["style"], "Normal");
    assert!((pat_meta["scale"].as_f64().unwrap() - 2.5).abs() < 1e-6);
    assert!((pat_meta["angle_deg"].as_f64().unwrap() - 45.0).abs() < 1e-3);
    assert!((pat_meta["origin"][0].as_f64().unwrap() - 10.0).abs() < 1e-3);
    assert!((pat_meta["origin"][1].as_f64().unwrap() - 20.0).abs() < 1e-3);

    // Verify classified boundary_loops: outer, hole (with parent_index=0), disjoint.
    let loops = h["boundary_loops"].as_array().expect("boundary_loops");
    assert_eq!(loops.len(), 3);

    let l_outer = loops.iter().find(|l| l["index"] == 0).expect("loop 0");
    assert_eq!(l_outer["role"], "outer");
    assert!(l_outer.get("parent_index").is_none());
    assert_eq!(l_outer["closed"], true);
    assert_eq!(l_outer["edge_types"], json!(["polyline"]));
    let bulges = l_outer["bulges"].as_array().expect("outer bulges");
    assert!((bulges[0].as_f64().unwrap() - 0.25).abs() < 1e-6);

    let l_hole = loops.iter().find(|l| l["index"] == 1).expect("loop 1");
    assert_eq!(l_hole["role"], "hole");
    assert_eq!(l_hole["parent_index"], 0);
    assert!((l_hole["area"].as_f64().unwrap() - 900.0).abs() < 1.0);

    let l_disjoint = loops.iter().find(|l| l["index"] == 2).expect("loop 2");
    assert_eq!(l_disjoint["role"], "disjoint");
    assert!(l_disjoint.get("parent_index").is_none());
    assert!((l_disjoint["area"].as_f64().unwrap() - 2500.0).abs() < 1.0);

    // Without --include-points, hatch detail and hatch_paths are omitted.
    let q_no_pts = run_cli(&[
        "query",
        path_str,
        "--layout",
        "Model",
        "--type",
        "HATCH",
        "--no-rotate",
        "--json",
    ]);
    let row_no = &q_no_pts["entities"].as_array().expect("entities")[0];
    assert!(row_no["points"].as_array().unwrap().is_empty());
    assert!(row_no.get("hatch").is_none());
    assert!(row_no.get("hatch_paths").is_none());
}

#[test]
fn create_hatch_normalizes_closed_and_consecutive_duplicate_vertices() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");
    let out_dxf = dir.path().join("hatch-dedup.dxf");
    let spec_path = dir.path().join("spec.json");

    let spec = json!({
        "units": "mm",
        "entities": [
            {
                "type": "hatch",
                "points": [
                    [0.0, 0.0],
                    [100.0, 0.0],
                    [100.0, 0.0],
                    [100.0, 100.0],
                    [0.0, 100.0],
                    [0.0, 0.0]
                ],
                "holes": [
                    [
                        [20.0, 20.0],
                        [40.0, 20.0],
                        [40.0, 40.0],
                        [20.0, 40.0],
                        [20.0, 20.0]
                    ]
                ]
            }
        ]
    });
    std::fs::write(&spec_path, serde_json::to_string_pretty(&spec).unwrap())
        .expect("write spec");

    let res = run_cli(&[
        "annotate",
        "--create",
        spec_path.to_str().unwrap(),
        "-o",
        out_dxf.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(res["ok"], true);
}
