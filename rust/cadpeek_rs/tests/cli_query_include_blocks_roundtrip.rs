#![cfg(feature = "cli")]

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

#[test]
fn query_instances_include_blocks_enables_lossless_block_level_rebuild() {
    let dir = temp_dir();
    let src_spec = dir.path().join("src.json");
    let src_dwg = dir.path().join("src.dwg");
    let rebuilt_spec = dir.path().join("rebuilt.json");
    let rebuilt_dwg = dir.path().join("rebuilt.dwg");

    let drawing = json!({
        "units": "mm",
        "layers": [
            {"name": "P-VALVE", "color": 3},
            {"name": "P-ANNO", "color": 7}
        ],
        "blocks": [
            {
                "name": "FLANGE",
                "base_point": [5.0, 0.0],
                "entities": [
                    {"type": "line", "layer": "0", "from": [0.0, -10.0], "to": [0.0, 10.0]},
                    {"type": "circle", "layer": "0", "center": [5.0, 0.0], "radius": 2.0}
                ]
            },
            {
                "name": "VALVE_DN100",
                "base_point": [0.0, 0.0],
                "entities": [
                    {"type": "line", "layer": "0", "from": [-20.0, -10.0], "to": [20.0, 10.0]},
                    {"type": "line", "layer": "0", "from": [-20.0, 10.0], "to": [20.0, -10.0]},
                    {"type": "insert", "layer": "0", "block": "FLANGE", "at": [-20.0, 0.0]},
                    {"type": "attdef", "layer": "P-ANNO", "tag": "TAG", "prompt": "Valve Tag", "default": "V-00", "at": [0.0, 18.0], "height": 4.0},
                    {"type": "attdef", "layer": "P-ANNO", "tag": "DN", "prompt": "Nominal Size", "default": "DN100", "at": [0.0, -22.0], "height": 3.5}
                ]
            }
        ],
        "entities": [
            {
                "type": "insert",
                "layer": "P-VALVE",
                "block": "VALVE_DN100",
                "at": [100.0, 200.0],
                "rotation_deg": 45.0,
                "scale_x": 1.5,
                "scale_y": 1.0,
                "attributes": {"TAG": "V-01", "DN": "DN100"}
            },
            {
                "type": "insert",
                "layer": "P-VALVE",
                "block": "VALVE_DN100",
                "at": [300.0, 200.0],
                "rotation_deg": 0.0,
                "scale_x": 1.0,
                "scale_y": 1.0,
                "attributes": {"TAG": "V-02", "DN": "DN150"}
            }
        ]
    });
    std::fs::write(&src_spec, drawing.to_string()).unwrap();
    let created = run_json(&[
        "annotate",
        "--create",
        path_str(&src_spec),
        "-o",
        path_str(&src_dwg),
        "--json",
    ]);
    assert_eq!(created["readback_verified"], true);

    // Guardrail: --include-blocks without --instances must fail with InvalidArgs
    let bad = cli(&[
        "query",
        path_str(&src_dwg),
        "--include-blocks",
        "--json",
    ]);
    assert!(
        !bad.status.success(),
        "--include-blocks without --instances must fail"
    );

    // Export instances + block definitions in dependency order
    let queried = run_json(&[
        "query",
        path_str(&src_dwg),
        "--layout",
        "Model",
        "--no-rotate",
        "--instances",
        "--include-blocks",
        "--json",
    ]);
    let instances = queried["instances"].as_array().expect("instances array");
    let blocks = queried["blocks"].as_array().expect("blocks array");
    assert_eq!(blocks.len(), 2, "expected FLANGE + VALVE_DN100: {blocks:?}");
    // Child block FLANGE must precede parent block VALVE_DN100
    assert_eq!(blocks[0]["name"], "FLANGE");
    assert_eq!(blocks[0]["base_point"], json!([5.0, 0.0]));
    assert_eq!(blocks[1]["name"], "VALVE_DN100");
    assert_eq!(blocks[1]["attdefs"].as_array().unwrap().len(), 2);
    assert!(blocks[1]["skipped_entity_types"].as_array().unwrap().is_empty());

    // Reconstruct a new DWG directly from `blocks[]` + top-level `instances[]` (no explosion!)
    let mut create_blocks: Vec<Value> = Vec::new();
    for b in blocks {
        let mut ents: Vec<Value> = Vec::new();
        for e in b["entities"].as_array().unwrap() {
            let mut obj = e.as_object().unwrap().clone();
            obj.remove("handle_hex");
            ents.push(Value::Object(obj));
        }
        for a in b["attdefs"].as_array().unwrap() {
            let mut obj = a.as_object().unwrap().clone();
            obj.remove("handle_hex");
            obj.insert("type".into(), json!("attdef"));
            ents.push(Value::Object(obj));
        }
        create_blocks.push(json!({
            "name": b["name"],
            "base_point": b["base_point"],
            "entities": ents,
        }));
    }
    let mut create_inserts: Vec<Value> = Vec::new();
    for inst in instances {
        // Keep only top-level VALVE_DN100 placements (depth 1 in insert_handle_path)
        if inst["block_name"] == "VALVE_DN100" {
            create_inserts.push(json!({
                "type": "insert",
                "layer": inst["layer"],
                "block": inst["block_name"],
                "at": [inst["x"], inst["y"]],
                "rotation_deg": inst["rotation_deg"],
                "scale_x": inst["scale_x"],
                "scale_y": inst["scale_y"],
                "attributes": inst["attribs"],
            }));
        }
    }
    assert_eq!(create_inserts.len(), 2);

    let rebuilt = json!({
        "units": "mm",
        "layers": [
            {"name": "P-VALVE", "color": 3},
            {"name": "P-ANNO", "color": 7}
        ],
        "blocks": create_blocks,
        "entities": create_inserts,
    });
    std::fs::write(&rebuilt_spec, rebuilt.to_string()).unwrap();
    let rebuilt_res = run_json(&[
        "annotate",
        "--create",
        path_str(&rebuilt_spec),
        "-o",
        path_str(&rebuilt_dwg),
        "--json",
    ]);
    assert_eq!(rebuilt_res["readback_verified"], true);
    assert_eq!(rebuilt_res["blocks_created"], 2);
    assert_eq!(rebuilt_res["entities_created"], 2);

    // Verify rebuilt DWG still has real editable blocks & exact transformed instances
    let queried2 = run_json(&[
        "query",
        path_str(&rebuilt_dwg),
        "--layout",
        "Model",
        "--no-rotate",
        "--instances",
        "--include-blocks",
        "--json",
    ]);
    let blocks2 = queried2["blocks"].as_array().unwrap();
    assert_eq!(blocks2.len(), 2);
    assert_eq!(blocks2[0]["name"], "FLANGE");
    assert_eq!(blocks2[0]["base_point"], json!([5.0, 0.0]));
    let insts2 = queried2["instances"].as_array().unwrap();
    let v1 = insts2
        .iter()
        .find(|r| r["attribs"]["TAG"] == "V-01")
        .expect("rebuilt V-01");
    assert!((v1["x"].as_f64().unwrap() - 100.0).abs() < 1e-6);
    assert!((v1["y"].as_f64().unwrap() - 200.0).abs() < 1e-6);
    assert!((v1["rotation_deg"].as_f64().unwrap() - 45.0).abs() < 1e-6);
    assert!((v1["scale_x"].as_f64().unwrap() - 1.5).abs() < 1e-6);
    assert!((v1["scale_y"].as_f64().unwrap() - 1.0).abs() < 1e-6);
    assert_eq!(v1["attribs"]["DN"], "DN100");
}
