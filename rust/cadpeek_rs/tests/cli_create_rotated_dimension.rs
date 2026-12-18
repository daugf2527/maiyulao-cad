#![cfg(feature = "cli")]

use acadrust::{entities::Dimension, CadDocument, DwgReader, DxfReader, EntityType, Handle, Vector3};
use serde_json::{json, Value};
use std::path::Path;
use std::process::{Command, Output};

const FIXTURE: &str = include_str!("rotated_dimension_fixture.json");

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

fn xy(p: Vector3) -> Value {
    json!([p.x, p.y])
}

fn near(a: f64, b: f64) {
    assert!((a - b).abs() < 1e-8, "{a} ≠ {b}");
}

#[test]
fn explicit_rotated_dimension_round_trips_in_dxf_and_dwg() {
    let dir = temp_dir();
    let spec = dir.path().join("dimensions.json");
    std::fs::write(&spec, FIXTURE).expect("write fixture");
    for ext in ["dxf", "dwg"] {
        let path = dir.path().join(format!("rotated.{ext}"));
        let out = run_json(&["annotate", "--create", path_str(&spec), "-o", path_str(&path), "--json"]);
        assert_eq!(out["entities_created"], 3);
        assert_eq!(out["readback_verified"], true);
        let doc = read_native(&path);
        let query = run_json(&[
            "query", path_str(&path), "--layout", "Model", "--type", "DIMENSION",
            "--no-rotate", "--include-points", "--json",
        ]);
        let rows = query["entities"].as_array().expect("query entities");
        assert_eq!(rows.len(), 3);
        let rotated_length = 25. * 3f64.sqrt();
        for (index, (degrees, expected_first, expected_line, explicit_text, length)) in [
            (30., [10., 20.], [30., 55.], true, rotated_length),
            (150., [10., 100.], [42., 140.], false, rotated_length),
            (0., [10., 180.], [60., 200.], true, 50.),
        ]
        .into_iter()
        .enumerate()
        {
            let hex = out["entities"][index]["handle_hex"].as_str().expect("created handle");
            let handle = Handle::new(u64::from_str_radix(hex, 16).unwrap());
            let Some(EntityType::Dimension(dim)) = doc.get_entity(handle) else {
                panic!("missing DIMENSION {hex}");
            };
            let Dimension::Linear(linear) = dim.as_ref() else {
                panic!("rotated and legacy X dimensions must both be native Linear");
            };
            let first = Vector3::new(expected_first[0], expected_first[1], 0.);
            let second = first + Vector3::new(50., 0., 0.);
            let on_line = Vector3::new(expected_line[0], expected_line[1], 0.);
            assert_eq!(linear.first_point, first);
            assert_eq!(linear.second_point, second);
            assert_eq!(linear.definition_point, on_line);
            near(linear.rotation.to_degrees(), degrees);
            near(linear.measurement(), length);
            near(linear.base.actual_measurement, length);
            assert_eq!(linear.base.text_user_positioned, explicit_text);
            let text = linear.base.text_middle_point;
            let (s, c) = linear.rotation.sin_cos();
            let axis = Vector3::new(c, s, 0.);
            let normal = Vector3::new(-s, c, 0.);
            match index {
                0 => assert_eq!(text, Vector3::ZERO),
                1 => {
                    // Without a manual position, center the text in the projected span.
                    near((text - on_line).dot(&normal), 0.);
                    near((text - (first + second) * 0.5).dot(&axis), 0.);
                }
                _ => assert_eq!(text, Vector3::new(35., 203., 0.)),
            }
            let block = doc.block_records.get(&linear.base.block_name).expect("native *D block");
            assert!(block.is_anonymous());
            let parts: Vec<_> = block.entity_handles.iter().filter_map(|&id| doc.get_entity(id)).collect();
            assert!(parts.iter().any(|e| matches!(e, EntityType::MText(m)
                if (m.insertion_point - text).length() < 1e-8)));
            let at_dim_line = |p: Vector3| (p - on_line).dot(&normal).abs() < 1e-8;
            assert!(parts.iter().any(|e| matches!(e, EntityType::Line(l)
                if at_dim_line(l.start) && at_dim_line(l.end) && l.start != l.end)));

            let row = rows.iter().find(|row| row["handle_hex"] == hex).expect("same query handle");
            let dim = &row["dimension"];
            assert_eq!(dim["dimension_type"], "linear");
            assert_eq!(dim["defpoint1"], xy(first));
            assert_eq!(dim["defpoint2"], xy(second));
            assert_eq!(dim["dim_line_point"], xy(on_line));
            let center = dim["text_middle_point"].as_array().expect("query text center");
            near(center[0].as_f64().unwrap(), text.x);
            near(center[1].as_f64().unwrap(), text.y);
            near(dim["angle_deg"].as_f64().unwrap(), degrees);
            assert!((dim["measured_cad"].as_f64().unwrap() - length).abs() < 0.001);
            assert!(dim["graphics"]["lines"].as_array().is_some_and(|lines| !lines.is_empty()));
        }
    }
}

#[test]
fn rotated_creation_rejects_missing_or_competing_placement() {
    let schema = run_json(&["schema", "annotate"]);
    let props = &schema["drawing_schema"]["properties"]["entities"]["items"]["properties"];
    assert!(props["mode"]["enum"].as_array().unwrap().contains(&json!("rotated")));
    assert_eq!(props["rotation_deg"]["type"], "number");
    for key in ["dim_line_point", "text_middle_point"] {
        assert_eq!(props[key]["minItems"], 2);
        assert_eq!(props[key]["maxItems"], 2);
    }

    let dir = temp_dir();
    let spec = dir.path().join("invalid.json");
    let path = dir.path().join("invalid.dxf");
    let good: Value = serde_json::from_str(FIXTURE).expect("fixture JSON");
    for (key, replacement, expected) in [
        ("rotation_deg", None, "rotation_deg"),
        ("dim_line_point", None, "dim_line_point"),
        ("axis", Some(json!("x")), "axis or offset"),
        ("offset", Some(json!(20.)), "axis or offset"),
        ("chain", Some(json!(true)), "chain"),
        ("rotation_deg", Some(json!(90.)), "nonzero witness projection"),
    ] {
        let mut item = good["entities"][0].clone();
        let fields = item.as_object_mut().unwrap();
        if let Some(value) = replacement {
            fields.insert(key.into(), value);
        } else {
            fields.remove(key);
        }
        let payload = json!({"units":"mm","entities":[item]});
        std::fs::write(&spec, payload.to_string()).expect("write invalid fixture");
        let out = cli(&["annotate", "--create", path_str(&spec), "-o", path_str(&path), "--json"]);
        assert!(!out.status.success(), "accepted {payload}");
        let err: Value = serde_json::from_slice(&out.stdout).expect("error JSON");
        assert_eq!(err["error_code"], "INVALID_ARGS", "{err}");
        assert!(err["message"].as_str().unwrap().contains(expected), "{err}");
        assert!(!path.exists());
    }
}
