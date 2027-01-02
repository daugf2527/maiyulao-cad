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

fn ring_area(ring: &Value) -> f64 {
    let pts: Vec<[f64; 2]> = serde_json::from_value(ring.clone()).expect("ring of points");
    assert_eq!(pts.first(), pts.last(), "a GeoJSON ring is closed");
    pts.windows(2)
        .map(|w| w[0][0] * w[1][1] - w[1][0] * w[0][1])
        .sum::<f64>()
        .abs()
        / 2.0
}

/// GeoJSON reads the first ring of a polygon as its outline and all others as holes in it, so a
/// region of the same HATCH that lies elsewhere, or inside a hole, needs a polygon of its own.
#[test]
fn geojson_writes_separate_hatch_regions_as_separate_polygons() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");
    let path = dir.path().join("regions.dxf");
    let square = |x: f64, y: f64, size: f64| {
        let mut loop_path = BoundaryPath::with_flags(BoundaryPathFlags::POLYLINE);
        loop_path.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(
            vec![
                Vector2::new(x, y),
                Vector2::new(x + size, y),
                Vector2::new(x + size, y + size),
                Vector2::new(x, y + size),
            ],
            true,
        )));
        loop_path
    };
    let outer = || square(0.0, 0.0, 10000.0);
    let hole = || square(2000.0, 2000.0, 5000.0);
    let mut doc = CadDocument::new();
    for loops in [
        // The separate region comes first and the outline of the hole last.
        vec![square(20000.0, 0.0, 3000.0), square(4000.0, 4000.0, 1000.0), hole(), outer()],
        vec![outer(), hole()],
        vec![outer()],
    ] {
        let mut hatch = Hatch::new();
        hatch.is_solid = true;
        hatch.style = HatchStyleType::Normal;
        hatch.pattern = HatchPattern::new("SOLID");
        for boundary in loops {
            hatch.add_path(boundary);
        }
        doc.add_entity(EntityType::Hatch(Box::new(hatch))).expect("add hatch");
    }
    DxfWriter::new(&doc).write_to_file(&path).expect("write dxf");

    let out = dir.path().join("web");
    run_cli(&[
        "render", path.to_str().unwrap(), "--layout", "Model", "--no-rotate", "--tiles",
        "--format", "geojson", "-o", out.to_str().unwrap(), "--json",
    ]);
    let text = std::fs::read_to_string(out.join("features.geojson")).expect("features.geojson");
    let geojson: Value = serde_json::from_str(&text).expect("valid GeoJSON");
    let geometries: Vec<&Value> = geojson["features"]
        .as_array()
        .expect("features")
        .iter()
        .map(|f| &f["geometry"])
        .collect();
    let areas = |polygon: &Value| -> Vec<f64> {
        polygon.as_array().expect("rings").iter().map(ring_area).collect()
    };

    assert_eq!(geometries.len(), 3, "{text}");
    assert_eq!(geometries[0]["type"], "MultiPolygon");
    let regions: Vec<Vec<f64>> =
        geometries[0]["coordinates"].as_array().unwrap().iter().map(areas).collect();
    assert_eq!(regions, vec![vec![9e6], vec![1e6], vec![1e8, 2.5e7]]);
    assert_eq!(geometries[1]["type"], "Polygon");
    assert_eq!(areas(&geometries[1]["coordinates"]), vec![1e8, 2.5e7]);
    assert_eq!(geometries[2]["type"], "Polygon");
    assert_eq!(areas(&geometries[2]["coordinates"]), vec![1e8]);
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

// The projection is a different contract from the exact source's native OCS field.
#[test]
fn query_hatch_prefers_stored_origin_before_projecting() {
    use acadrust::{
        entities::Insert,
        tables::BlockRecord,
        xdata::{ExtendedDataRecord, XDataValue},
        Vector3,
    };

    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");
    let path = dir.path().join("hatch-origins.dxf");
    let mut doc = CadDocument::new();
    let mut block = BlockRecord::new("PlacedHatch");
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    let owner = block.handle;
    doc.block_records.add(block).expect("add block record");

    let mut pattern = HatchPattern::new("ANSI31");
    pattern.add_line(HatchPatternLine {
        angle: std::f64::consts::FRAC_PI_4,
        base_point: Vector2::new(7., 8.),
        offset: Vector2::new(-2., 2.),
        dash_lengths: vec![],
    });
    let cases = [
        ("stored", false, Some([12.25, -3.5])),
        ("zero", false, Some([0., 0.])),
        ("line_and_seed", false, Some([7., 8.])),
        ("nested", false, Some([7., 8.])),
        ("seed", false, Some([3.25, 4.5])),
        ("absent", false, None),
        ("stored", true, Some([110.5, 224.5])),
    ];
    let mut checks = Vec::new();
    for (i, (kind, placed, expected)) in cases.into_iter().enumerate() {
        let mut hatch = if matches!(kind, "seed" | "absent") {
            Hatch::solid()
        } else {
            Hatch::with_pattern(pattern.clone())
        };
        let x = if placed { 0. } else { 40. * i as f64 };
        let mut boundary = BoundaryPath::external();
        boundary.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(
            [[x, 0.], [x + 18., 0.], [x + 18., 12.], [x, 12.]]
                .map(|[x, y]| Vector2::new(x, y))
                .to_vec(),
            true,
        )));
        hatch.add_path(boundary);
        match kind {
            "stored" => assert!(hatch.record_pattern_origin(Vector2::new(12.25, -3.5))),
            "zero" => assert!(hatch.record_pattern_origin(Vector2::ZERO)),
            "seed" | "line_and_seed" => hatch.add_seed_point(Vector2::new(3.25, 4.5)),
            "nested" => {
                let mut data = ExtendedDataRecord::new("ACAD");
                data.values.extend([
                    XDataValue::ControlString("{".into()),
                    XDataValue::Point3D(Vector3::new(100., 200., 0.)),
                    XDataValue::ControlString("}".into()),
                ]);
                hatch.common.extended_data.upsert_record(data);
            }
            _ => {}
        }
        if placed {
            hatch.common.owner_handle = owner;
        }
        let handle = doc.add_entity(EntityType::Hatch(Box::new(hatch))).expect("add hatch");
        checks.push((format!("{:X}", handle.value()), kind, placed, expected));
    }
    // Local [12.25,-3.5] -> scale (2,3) -> rotate CCW 90 degrees -> add [100,200].
    let insert = Insert::new("PlacedHatch", Vector3::new(100., 200., 0.))
        .with_scale(2., 3., 1.)
        .with_rotation(std::f64::consts::FRAC_PI_2);
    doc.add_entity(EntityType::Insert(Box::new(insert))).expect("place block");
    DxfWriter::new(&doc).write_to_file(&path).expect("write fixture");

    let report = run_cli(&[
        "query", path.to_str().expect("utf8 path"), "--layout", "Model",
        "--type", "HATCH", "--include-points", "--no-rotate", "--json",
    ]);
    let rows = report["entities"].as_array().expect("query entities");
    assert_eq!(rows.len(), checks.len(), "{report}");
    for (hex, kind, placed, expected) in checks {
        let row = rows.iter().find(|row| row["handle_hex"] == hex).expect("HATCH row");
        if placed {
            assert_eq!(row["block_path"], json!(["PlacedHatch"]));
        }
        let pattern = &row["hatch"]["pattern"];
        if let Some(expected) = expected {
            let got = pattern["origin"].as_array().expect("projected origin");
            assert_eq!(got.len(), 2);
            for (p, want) in got.iter().zip(expected) {
                let actual = p.as_f64().expect("numeric origin coordinate");
                assert!((actual - want).abs() < 1e-8, "{kind}, {placed}: {pattern}");
            }
        } else {
            assert!(pattern.get("origin").is_none(), "{pattern}");
        }
    }
}

#[test]
fn query_reports_the_perimeter_of_a_hatch_with_a_hole() {
    use _rust_core::command_dispatch::{pyo3_query_json, Pyo3QueryOpts};

    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");
    let path = dir.path().join("hole.dxf");
    let square = |from: f64, to: f64| {
        let corners = [[from, from], [to, from], [to, to], [from, to]];
        let corners = corners.map(|[x, y]| Vector2::new(x, y)).to_vec();
        let mut boundary = BoundaryPath::with_flags(BoundaryPathFlags::POLYLINE);
        boundary.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(corners, true)));
        boundary
    };
    let mut hatch = Hatch::solid();
    hatch.add_path(square(0.0, 10.0));
    hatch.add_path(square(3.0, 7.0));
    let mut doc = CadDocument::new();
    doc.add_entity(EntityType::Hatch(Box::new(hatch))).expect("add hatch");
    DxfWriter::new(&doc).write_to_file(&path).expect("write dxf");
    let path = path.to_str().expect("utf8 path");

    let mut reports = Vec::new();
    for layout in ["Model", "all"] {
        let args = ["query", path, "--layout", layout, "--type", "HATCH", "--json"];
        reports.push(run_cli(&args));
        reports.push(run_cli(&[&args[..], &["--include-points"]].concat()));
    }
    let types = ["HATCH".to_owned()];
    let python = pyo3_query_json(&Pyo3QueryOpts {
        path,
        layout: "Model",
        bbox: None,
        layers: &[],
        types: &types,
        block_name: None,
        include_points: false,
        limit: 10,
        auto_rotate: true,
        offset: 0,
        include_occluded: false,
        source: None,
        count_only: false,
        group_by: None,
        suggest_links: None,
        dependencies: None,
        include_blocks: false,
        include_properties: false,
    });
    reports.push(serde_json::from_str(&python.expect("python query")).expect("JSON"));
    let want = json!({ "outer": 40.0, "holes": 16.0, "total": 56.0, "exact": true });
    for report in &reports {
        let row = &report["entities"][0];
        assert_eq!(row["perimeter"], want, "{row}");
        assert!(row.get("perimeter_unavailable_reason").is_none(), "{row}");
        assert_eq!((&row["area"], &row["length"]), (&json!(84.0), &json!(0.0)), "{row}");
    }
}

/// Two HATCH loops that only share edges are disjoint, whichever vertex the second loop
/// is stored from (#911): the notched rectangle and the U that fills the notch.
#[test]
fn query_hatch_loops_sharing_edges_are_disjoint_for_every_start_vertex() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");
    let notched = [[0., 0.], [3., 0.], [3., 6.], [7., 6.], [7., 0.], [10., 0.], [10., 10.], [0., 10.]];
    let u = [[3., 6.], [3., 0.], [4., 0.], [4., 5.], [6., 5.], [6., 0.], [7., 0.], [7., 6.]];
    let path_of = |pts: &[[f64; 2]]| {
        let mut boundary = BoundaryPath::with_flags(BoundaryPathFlags::POLYLINE);
        let corners = pts.iter().map(|&[x, y]| Vector2::new(x, y)).collect();
        boundary.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(corners, true)));
        boundary
    };
    for k in 0..u.len() {
        let path = dir.path().join(format!("u{k}.dxf"));
        let mut hatch = Hatch::solid();
        hatch.add_path(path_of(&notched));
        hatch.add_path(path_of(&[&u[k..], &u[..k]].concat()));
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Hatch(Box::new(hatch))).expect("add hatch");
        DxfWriter::new(&doc).write_to_file(&path).expect("write dxf");
        let path = path.to_str().expect("utf8 path");
        let q = run_cli(&[
            "query", path, "--layout", "Model", "--type", "HATCH", "--include-points", "--json",
        ]);
        let row = &q["entities"][0];
        let loops = row["hatch"]["boundary_loops"].as_array().expect("boundary_loops");
        let roles: Vec<_> = loops.iter().map(|l| (&l["index"], &l["role"], l.get("parent_index"))).collect();
        assert_eq!(
            roles,
            [(&json!(0), &json!("outer"), None), (&json!(1), &json!("disjoint"), None)],
            "start vertex {k}: {row}"
        );
        let want = json!({ "outer": 82.0, "holes": 0.0, "total": 82.0, "exact": true });
        assert_eq!(row["perimeter"], want, "start vertex {k}: {row}");
        assert_eq!(row["area"], json!(90.0), "start vertex {k}: {row}");
    }
}

/// `canteen.dwg` HATCH `50EC0` (#911): loop 2 only shares about 3066 units of boundary
/// with loop 5 and is disjoint from it, while loops 0, 1 and 6 stay holes of loop 5.
#[test]
fn query_canteen_hatch_keeps_an_edge_sharing_loop_out_of_the_holes() {
    let canteen = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs/canteen.dwg");
    let canteen = canteen.to_str().expect("utf8 path");
    let q = run_cli(&[
        "query", canteen, "--layout", "Model", "--type", "HATCH", "--include-points",
        "--limit", "0", "--json",
    ]);
    let row = q["entities"].as_array().expect("entities").iter()
        .find(|row| row["handle"].as_u64() == Some(0x50EC0))
        .expect("HATCH 50EC0 in canteen.dwg");
    let loops = row["hatch"]["boundary_loops"].as_array().expect("boundary_loops");
    let by_index = |i: u64| loops.iter().find(|l| l["index"] == i).unwrap_or_else(|| panic!("loop {i}: {row}"));
    let l2 = by_index(2);
    assert_eq!(l2["role"], "disjoint", "{l2}");
    assert!(l2.get("parent_index").is_none(), "{l2}");
    for i in [0, 1, 6] {
        let hole = by_index(i);
        assert_eq!((&hole["role"], &hole["parent_index"]), (&json!("hole"), &json!(5)), "{hole}");
    }
}

/// A HATCH loop that runs out and back along one line encloses nothing (#1153). Inside or
/// outside the fill, it adds no length, keeps its stored loop, and clears `exact`.
#[test]
fn query_hatch_perimeter_skips_collapsed_straight_loops() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");
    let path_of = |pts: &[[f64; 2]]| {
        let mut boundary = BoundaryPath::with_flags(BoundaryPathFlags::POLYLINE);
        let corners = pts.iter().map(|&[x, y]| Vector2::new(x, y)).collect();
        boundary.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(corners, true)));
        boundary
    };
    let square = [[0., 0.], [100., 0.], [100., 100.], [0., 100.]];
    for (name, line) in [
        ("inside", [[20., 50.], [80., 50.], [50., 50.]]),
        ("outside", [[200., 50.], [300., 50.], [250., 50.]]),
    ] {
        let path = dir.path().join(format!("{name}.dxf"));
        let mut hatch = Hatch::solid();
        hatch.add_path(path_of(&square));
        hatch.add_path(path_of(&line));
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Hatch(Box::new(hatch))).expect("add hatch");
        DxfWriter::new(&doc).write_to_file(&path).expect("write dxf");
        let path = path.to_str().expect("utf8 path");
        let args = ["query", path, "--layout", "Model", "--type", "HATCH", "--json"];
        let with_points = run_cli(&[&args[..], &["--include-points"]].concat());
        for (points, report) in [(false, run_cli(&args)), (true, with_points)] {
            let row = &report["entities"][0];
            let want = json!({ "outer": 400.0, "holes": 0.0, "total": 400.0, "exact": false });
            assert_eq!(row["perimeter"], want, "{name}: {row}");
            assert_eq!(row["area"], json!(10000.0), "{name}: {row}");
            if points {
                let loops = row["hatch"]["boundary_loops"].as_array().expect("boundary_loops");
                assert_eq!(loops.len(), 2, "{name}: the collapsed loop stays stored: {row}");
            }
        }
    }
}
