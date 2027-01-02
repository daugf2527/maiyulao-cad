#![cfg(feature = "cli")]

use acadrust::entities::Dimension;
use acadrust::{CadDocument, DwgReader, DxfReader, EntityType};
use serde_json::{json, Value};
use std::path::Path;
use std::process::{Command, Output};

fn temp_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");
    dir
}

fn cli(args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"));
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("CADPEEK_") || name.starts_with("MAIYULAO_") {
            cmd.env_remove(key);
        }
    }
    cmd.args(args).output().expect("run CLI")
}

fn run_json(args: &[&str]) -> Value {
    let out = cli(args);
    assert!(
        out.status.success(),
        "CLI {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("CLI JSON")
}

fn path_str(path: &Path) -> &str {
    path.to_str().expect("UTF-8 path")
}

fn read_native(path: &Path) -> CadDocument {
    if path.extension().unwrap() == "dwg" {
        DwgReader::from_file(path).unwrap().read().unwrap()
    } else {
        DxfReader::from_file(path).unwrap().read().unwrap()
    }
}

#[test]
fn wipeout_round_trips_through_create_and_edit_in_dxf_and_dwg() {
    let dir = temp_dir();
    let poly = vec![[10.0, 20.0], [110.0, 20.0], [110.0, 80.0], [10.0, 80.0]];
    let poly2 = vec![
        [150.0, 10.0],
        [210.0, 10.0],
        [230.0, 45.0],
        [180.0, 75.0],
        [140.0, 50.0],
    ];
    for (label, ext, frame_mode) in [("dxf_hide", "dxf", 0i16), ("dwg_show", "dwg", 1i16)] {
        let path = dir.path().join(format!("{label}.{ext}"));
        let edited = dir.path().join(format!("{label}_edited.{ext}"));
        let spec = dir.path().join(format!("{label}.json"));
        let drawing = json!({
            "units": "mm",
            "wipeout_frame": frame_mode,
            "layers": [{"name": "MASK", "color": 7}],
            "entities": [
                {"type": "line", "layer": "MASK", "from": [0.0, 50.0], "to": [120.0, 50.0]},
                {"type": "wipeout", "layer": "MASK", "points": poly}
            ]
        });
        std::fs::write(&spec, drawing.to_string()).unwrap();
        let create = run_json(&[
            "annotate",
            "--create",
            path_str(&spec),
            "-o",
            path_str(&path),
            "--json",
        ]);
        assert_eq!(create["readback_verified"], true);
        assert_eq!(create["entities_created"], 2);

        let doc = read_native(&path);
        assert_eq!(doc.wipeout_frame(), frame_mode);
        let wipeouts: Vec<_> = doc
            .entities()
            .filter_map(|e| match e {
                EntityType::Wipeout(w) => Some(w),
                _ => None,
            })
            .collect();
        assert_eq!(wipeouts.len(), 1);
        let verts = wipeouts[0].world_boundary_vertices();
        assert!(verts.len() >= 4, "expected >=4 vertices, got {}", verts.len());
        for (i, &[ex, ey]) in poly.iter().enumerate() {
            assert!(
                (verts[i].x - ex).abs() < 1e-6 && (verts[i].y - ey).abs() < 1e-6,
                "{label} vertex {i} mismatch: got {:?}, expected ({ex}, {ey})",
                verts[i]
            );
        }

        let query = run_json(&[
            "query",
            path_str(&path),
            "--layout",
            "Model",
            "--no-rotate",
            "--type",
            "WIPEOUT",
            "--include-points",
            "--json",
        ]);
        assert_eq!(query["entities"].as_array().unwrap().len(), 1);

        // Edit transaction: add a second 5-vertex polygonal WIPEOUT
        let tx_spec = dir.path().join(format!("{label}_tx.json"));
        let tx = json!({
            "snapshot_version": create["snapshot_version"],
            "operations": [{
                "op": "add",
                "type": "wipeout",
                "layer": "MASK",
                "points": poly2
            }]
        });
        std::fs::write(&tx_spec, tx.to_string()).unwrap();
        let edit_res = run_json(&[
            "annotate",
            path_str(&path),
            "--edit",
            path_str(&tx_spec),
            "-o",
            path_str(&edited),
            "--json",
        ]);
        assert_eq!(edit_res["readback_verified"], true);
        let doc2 = read_native(&edited);
        let wipeout_count = doc2
            .entities()
            .filter(|e| matches!(e, EntityType::Wipeout(_)))
            .count();
        assert_eq!(wipeout_count, 2);
    }

    // Reject collinear zero-area wipeout
    let bad_spec = dir.path().join("bad_wipeout.json");
    let bad_out = dir.path().join("bad_wipeout.dxf");
    std::fs::write(
        &bad_spec,
        json!({
            "units": "mm",
            "entities": [{"type": "wipeout", "points": [[0.0, 0.0], [10.0, 0.0], [20.0, 0.0]]}]
        })
        .to_string(),
    )
    .unwrap();
    let bad = cli(&[
        "annotate",
        "--create",
        path_str(&bad_spec),
        "-o",
        path_str(&bad_out),
        "--json",
    ]);
    assert!(!bad.status.success(), "degenerate wipeout must be rejected");
}

#[test]
fn wipeout_rejects_repeated_interior_vertex_but_accepts_explicit_closure() {
    let dir = temp_dir();
    // Two loops meeting at the repeated origin have nonzero signed area and no
    // adjacent duplicate. Signed zero denotes the same CAD coordinate.
    let repeated = [
        [0.0, 0.0], [6.0, 0.0], [6.0, 6.0], [0.0, 6.0],
        [-0.0, 0.0], [-3.0, 1.0], [-1.0, 3.0],
    ];
    let closed = [[0, 0], [6, 0], [6, 6], [3, 2], [0, 6], [0, 0]];
    let spec = dir.path().join("mask.json");
    for ext in ["dxf", "dwg"] {
        let good = dir.path().join(format!("good.{ext}"));
        let bad = dir.path().join(format!("bad.{ext}"));
        let edited = dir.path().join(format!("bad-edit.{ext}"));

        std::fs::write(&spec, json!({
            "units": "mm",
            "entities": [{"type": "wipeout", "points": closed}]
        }).to_string()).unwrap();
        let create = run_json(&[
            "annotate", "--create", path_str(&spec), "-o", path_str(&good), "--json",
        ]);
        assert_eq!(create["readback_verified"], true);
        let doc = read_native(&good);
        let Some(EntityType::Wipeout(mask)) = doc.entities().find(|e| matches!(e, EntityType::Wipeout(_))) else {
            panic!("expected polygonal WIPEOUT");
        };
        let mut verts = mask.world_boundary_vertices();
        if verts.first() == verts.last() {
            verts.pop();
        }
        assert_eq!(verts.len(), closed.len() - 1);
        for (v, [x, y]) in verts.iter().zip(closed) {
            assert!((v.x - f64::from(x)).abs() < 1e-8 && (v.y - f64::from(y)).abs() < 1e-8);
        }

        for (input, mode, target, request) in [
            (None, "--create", &bad, json!({
                "units": "mm",
                "entities": [{"type": "wipeout", "points": repeated}]
            })),
            (Some(&good), "--edit", &edited, json!({
                "snapshot_version": create["snapshot_version"],
                "operations": [{"op": "add", "type": "wipeout", "points": repeated}]
            })),
        ] {
            std::fs::write(&spec, request.to_string()).unwrap();
            let original = std::fs::read(&good).unwrap();
            let mut args = vec!["annotate"];
            args.extend(input.map(|p| path_str(p)));
            args.extend([mode, path_str(&spec), "-o", path_str(target), "--json"]);
            let out = cli(&args);
            let stderr = String::from_utf8_lossy(&out.stderr);
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(!out.status.success(), "repeated WIPEOUT vertex was written: {stdout}");
            assert!(stderr.contains("distinct finite boundary vertices") ||
                    stdout.contains("distinct finite boundary vertices"), "{stdout}
{stderr}");
            assert!(!target.exists());
            assert_eq!(std::fs::read(&good).unwrap(), original);
        }
    }
}

/// Covering an old label with a WIPEOUT and writing the new one on top is a usual way to revise a
/// drawing. The old text is still in the file, but nobody can see it.
fn label_mask() -> EntityType {
    use acadrust::{entities::Wipeout, Vector2};

    let ring = [(-10., -10.), (30., -10.), (30., 10.), (-10., 10.)]
        .map(|(x, y)| Vector2::new(x, y));
    EntityType::Wipeout(Box::new(Wipeout::polygonal(&ring, 0.)))
}

#[test]
fn masked_xref_text_cannot_remove_a_host_row_with_the_same_handle() {
    use acadrust::{
        entities::{Insert, Text},
        tables::BlockRecord,
        DxfWriter, Vector3,
    };

    let dir = temp_dir();
    let mut host = CadDocument::new();
    let mut block = BlockRecord::new("CHILD");
    block.flags.is_xref = true;
    block.xref_path = "child.dxf".into();
    host.block_records.add(block).unwrap();
    let insert = Insert::new("CHILD", Vector3::ZERO);
    host.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
    let text = Text::with_value("HOST", Vector3::ZERO).with_height(1.);
    let handle = host.add_entity(EntityType::Text(Box::new(text))).unwrap();

    let mut child = CadDocument::new();
    let mut label = Text::with_value("CHILD", Vector3::ZERO).with_height(1.);
    label.common.handle = handle;
    child.add_entity(EntityType::Text(Box::new(label))).unwrap();
    child.add_entity(label_mask()).unwrap();
    DxfWriter::new(&child).write_to_file(dir.path().join("child.dxf")).unwrap();
    let path = dir.path().join("host.dxf");
    DxfWriter::new(&host).write_to_file(&path).unwrap();
    let src = path_str(&path);
    let all = run_json(&["inspect", src, "--include-occluded", "--json"]);
    let items = all["inspect"]["texts"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["handle"], items[1]["handle"]);
    let visible = run_json(&["inspect", src, "--json"]);
    let texts = visible["inspect"]["texts"].as_array().unwrap();
    assert_eq!(texts.len(), 1);
    assert_eq!(texts[0]["text"], "HOST");
}

#[test]
fn wipeout_only_hides_the_covered_insert_occurrence() {
    use acadrust::{
        entities::{Insert, Text},
        tables::BlockRecord,
        DxfWriter, Vector3,
    };

    let dir = temp_dir();
    for x in [1., 0., 70.] {
        let mut doc = CadDocument::new();
        let mut block = BlockRecord::new("LABEL");
        block.handle = doc.allocate_handle();
        let mut label = Text::with_value("HOST", Vector3::ZERO).with_height(1.);
        label.common.owner_handle = block.handle;
        doc.block_records.add(block).unwrap();
        doc.add_entity(EntityType::Text(Box::new(label))).unwrap();
        let insert = |x| EntityType::Insert(Box::new(Insert::new("LABEL", Vector3::new(x, 0., 0.))));
        doc.add_entity(insert(0.)).unwrap();
        doc.add_entity(label_mask()).unwrap();
        doc.add_entity(insert(x)).unwrap();

        let path = dir.path().join(format!("overlap-{x}.dxf"));
        DxfWriter::new(&doc).write_to_file(&path).unwrap();
        let src = path_str(&path);
        let all = run_json(&["inspect", src, "--include-occluded", "--json"]);
        let items = all["inspect"]["texts"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["handle"], items[1]["handle"]);
        let query = run_json(&["query", src, "--type", "ANY_TEXT", "--json"]);
        assert_eq!(query["entities"].as_array().unwrap().len(), 1);
        let visible = run_json(&["inspect", src, "--json"]);
        let texts = visible["inspect"]["texts"].as_array().unwrap();
        assert_eq!(texts.len(), 1, "second insertion at {x}");
        assert_eq!(texts[0]["text"], "HOST");
        assert_eq!(texts[0]["x"], x);
    }
}

#[test]
fn loops_and_audit_ignore_text_covered_by_a_wipeout() {
    let dir = temp_dir();
    let spec = dir.path().join("revised.json");
    let path = dir.path().join("revised.dxf");
    let label = |value: &str| {
        json!({"type": "text", "layer": "0", "at": [2000, 1800], "value": value, "height": 300})
    };
    let drawing = json!({
        "units": "mm",
        "entities": [
            {"type": "polyline", "layer": "0", "closed": true,
             "points": [[0, 0], [10000, 0], [10000, 8000], [0, 8000]]},
            label("HALL 50m2"),
            {"type": "wipeout", "layer": "0",
             "points": [[1000, 1000], [9000, 1000], [9000, 3000], [1000, 3000]]},
            label("HALL 80m2"),
        ]
    });
    std::fs::write(&spec, drawing.to_string()).unwrap();
    run_json(&["annotate", "--create", path_str(&spec), "-o", path_str(&path), "--json"]);

    let loops = |extra: &[&str]| {
        let args = ["measure", path_str(&path), "--loops", "--layout", "Model", "--json"];
        run_json(&[&args[..], extra].concat())["loops"][0]["contained_texts"].clone()
    };
    assert_eq!(loops(&[]), json!(["HALL 80m2"]));
    assert_eq!(loops(&["--include-occluded"]), json!(["HALL 50m2", "HALL 80m2"]));

    let out = run_json(&["audit", path_str(&path), "--layout", "Model", "--json"]);
    let audit = out.get("audit").unwrap_or(&out);
    assert_eq!(audit["top_loops"][0]["label"], "HALL 80m2", "{audit}");
    let claims: Vec<&Value> =
        audit["area_checks"].as_array().unwrap().iter().map(|c| &c["text"]).collect();
    assert_eq!(claims, ["HALL 80m2"], "{audit}");
}

#[test]
fn rotated_linear_dimension_and_explicit_text_position_round_trip() {
    let dir = temp_dir();
    let deg30 = 30.0_f64;
    let deg150 = 150.0_f64;
    let rad30 = deg30.to_radians();
    let rad150 = deg150.to_radians();
    for (label, ext, include_oblique) in [("rot_dxf", "dxf", false), ("rot_dwg", "dwg", true)] {
        let path = dir.path().join(format!("{label}.{ext}"));
        let spec = dir.path().join(format!("{label}.json"));
        let mut first_dim = json!({
            "type": "dimension",
            "layer": "DIM",
            "mode": "linear",
            "from": [0.0, 0.0],
            "to": [100.0, 50.0],
            "rotation_deg": deg30,
            "offset": 25.0,
            "text_middle_point": [42.0, 55.0]
        });
        if include_oblique {
            first_dim["ext_line_rotation_deg"] = json!(15.0);
        }
        let drawing = json!({
            "units": "mm",
            "layers": [{"name": "DIM", "color": 2}],
            "entities": [
                {"type": "line", "layer": "DIM", "from": [0.0, 0.0], "to": [100.0, 50.0]},
                first_dim,
                {
                    "type": "dimension",
                    "layer": "DIM",
                    "mode": "linear",
                    "from": [200.0, 0.0],
                    "to": [120.0, 60.0],
                    "rotation_deg": deg150,
                    "dim_line_point": [140.0, 95.0],
                    "text_middle_point": [165.0, 102.0]
                },
                {
                    "type": "dimension",
                    "layer": "DIM",
                    "mode": "aligned",
                    "from": [0.0, 120.0],
                    "to": [80.0, 160.0],
                    "dim_line_point": [65.0, 190.0],
                    "text_middle_point": [30.0, 185.0]
                }
            ]
        });
        std::fs::write(&spec, drawing.to_string()).unwrap();
        let create = run_json(&[
            "annotate",
            "--create",
            path_str(&spec),
            "-o",
            path_str(&path),
            "--json",
        ]);
        assert_eq!(create["readback_verified"], true);
        assert_eq!(create["entities_created"], 4);

        let doc = read_native(&path);
        let mut linear_dims = Vec::new();
        let mut aligned_dims = Vec::new();
        for e in doc.entities() {
            if let EntityType::Dimension(d) = e {
                match d.as_ref() {
                    Dimension::Linear(lin) => linear_dims.push(lin),
                    Dimension::Aligned(al) => aligned_dims.push(al),
                    _ => {}
                }
            }
        }
        assert_eq!(linear_dims.len(), 2);
        assert_eq!(aligned_dims.len(), 1);

        let d30 = linear_dims
            .iter()
            .find(|d| (d.rotation - rad30).abs() < 1e-6)
            .expect("30-deg rotated linear dim");
        let expected_proj30 = (100.0 * rad30.cos() + 50.0 * rad30.sin()).abs();
        assert!(
            (d30.measurement() - expected_proj30).abs() < 1e-5,
            "30-deg measurement mismatch: got {}, expected {}",
            d30.measurement(),
            expected_proj30
        );
        assert!((d30.base.text_middle_point.x - 42.0).abs() < 1e-6);
        assert!((d30.base.text_middle_point.y - 55.0).abs() < 1e-6);
        if include_oblique {
            assert!((d30.ext_line_rotation - 15.0_f64.to_radians()).abs() < 1e-6);
        } else {
            assert!(d30.ext_line_rotation.abs() < 1e-9);
        }

        let d150 = linear_dims
            .iter()
            .find(|d| (d.rotation - rad150).abs() < 1e-6)
            .expect("150-deg rotated linear dim");
        let expected_proj150 = ((-80.0) * rad150.cos() + 60.0 * rad150.sin()).abs();
        assert!(
            (d150.measurement() - expected_proj150).abs() < 1e-5,
            "150-deg measurement mismatch: got {}, expected {}",
            d150.measurement(),
            expected_proj150
        );
        assert!((d150.definition_point.x - 140.0).abs() < 1e-6);
        assert!((d150.definition_point.y - 95.0).abs() < 1e-6);
        assert!((d150.base.text_middle_point.x - 165.0).abs() < 1e-6);
        assert!((d150.base.text_middle_point.y - 102.0).abs() < 1e-6);

        let al = aligned_dims[0];
        assert!((al.definition_point.x - 65.0).abs() < 1e-6);
        assert!((al.definition_point.y - 190.0).abs() < 1e-6);
        assert!((al.base.text_middle_point.x - 30.0).abs() < 1e-6);
        assert!((al.base.text_middle_point.y - 185.0).abs() < 1e-6);
    }

    // Reject conflicting axis + rotation_deg
    let bad_spec = dir.path().join("bad_dim.json");
    let bad_out = dir.path().join("bad_dim.dxf");
    std::fs::write(
        &bad_spec,
        json!({
            "units": "mm",
            "entities": [{
                "type": "dimension",
                "mode": "linear",
                "from": [0.0, 0.0],
                "to": [100.0, 0.0],
                "axis": "x",
                "rotation_deg": 30.0,
                "offset": 10.0
            }]
        })
        .to_string(),
    )
    .unwrap();
    let bad = cli(&[
        "annotate",
        "--create",
        path_str(&bad_spec),
        "-o",
        path_str(&bad_out),
        "--json",
    ]);
    assert!(
        !bad.status.success(),
        "axis + rotation_deg together must be rejected"
    );

    // Modern DXF omits group 52 (oblique angle, AutoCAD 2025 / acadrust #1831);
    // verify readback gate refuses silent loss rather than dropping it quietly.
    let oblique_spec = dir.path().join("oblique_dxf.json");
    let oblique_out = dir.path().join("oblique_dxf.dxf");
    std::fs::write(
        &oblique_spec,
        json!({
            "units": "mm",
            "entities": [{
                "type": "dimension",
                "mode": "linear",
                "from": [0.0, 0.0],
                "to": [100.0, 50.0],
                "rotation_deg": deg30,
                "offset": 25.0,
                "ext_line_rotation_deg": 15.0
            }]
        })
        .to_string(),
    )
    .unwrap();
    let oblique_res = cli(&[
        "annotate",
        "--create",
        path_str(&oblique_spec),
        "-o",
        path_str(&oblique_out),
        "--json",
    ]);
    assert!(
        !oblique_res.status.success(),
        "modern DXF write must refuse silent loss of ext_line_rotation_deg"
    );
}
