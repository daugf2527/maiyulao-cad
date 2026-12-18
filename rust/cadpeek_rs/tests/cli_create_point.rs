#![cfg(feature = "cli")]

use acadrust::{CadDocument, DwgReader, DxfReader, EntityType, Vector3};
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

fn verify_points(path: &Path, mode: i16, size: f64, expected: &[Vector3]) {
    let doc = read_native(path);
    assert_eq!(doc.header.point_display_mode, mode);
    assert_eq!(doc.header.point_display_size, size);
    let native: Vec<_> = doc
        .entities()
        .filter_map(|e| match e {
            EntityType::Point(p) => {
                assert_eq!(p.common.layer, "MARKERS");
                Some(p.location)
            }
            _ => None,
        })
        .collect();
    assert_eq!(native.len(), expected.len());
    for point in expected {
        assert!(native.contains(point), "missing native POINT at {point:?}");
    }
    let query = run_json(&[
        "query",
        path_str(path),
        "--layout",
        "Model",
        "--no-rotate",
        "--type",
        "POINT",
        "--include-points",
        "--json",
    ]);
    let rows = query["entities"].as_array().expect("query.entities");
    assert_eq!(rows.len(), expected.len());
    for point in expected {
        assert!(rows.iter().any(|row| row["etype"] == "POINT"
            && row["layer"] == "MARKERS"
            && row["points"] == json!([[point.x, point.y]])));
    }
}

#[test]
fn native_point_round_trips_through_create_and_edit_in_both_formats() {
    let dir = temp_dir();
    let at = Vector3::new(12.5, -3.25, 0.);
    let second = Vector3::new(20., 9., 0.);
    for (label, ext, display) in [
        ("default", "dxf", None),
        ("positive", "dxf", Some((34, 2.5))),
        ("negative", "dwg", Some((67, -2.5))),
    ] {
        let path = dir.path().join(format!("{label}.{ext}"));
        let edited = dir.path().join(format!("{label}-edited.{ext}"));
        let spec = dir.path().join("create.json");
        // A single POINT is a valid drawing even though its XY bounds are a point.
        let mut drawing = json!({
            "units": "mm",
            "layers": [{"name": "MARKERS", "color": 4}],
            "entities": [{"type": "point", "layer": "MARKERS", "at": [at.x, at.y]}],
        });
        let (mode, size) = display.unwrap_or((0, 0.));
        if display.is_some() {
            drawing["point_display_mode"] = json!(mode);
            drawing["point_display_size"] = json!(size);
        }
        std::fs::write(&spec, drawing.to_string()).expect("write create spec");
        let create = run_json(&[
            "annotate", "--create", path_str(&spec), "-o", path_str(&path), "--json",
        ]);
        assert_eq!(create["entities_created"], 1);
        assert_eq!(create["entities"][0]["etype"], "POINT");
        assert_eq!(create["readback_verified"], true);
        verify_points(&path, mode, size, &[at]);

        let transaction = json!({
            "snapshot_version": create["snapshot_version"],
            "operations": [{"op": "add", "type": "point", "layer": "MARKERS",
                            "at": [second.x, second.y]}],
        });
        std::fs::write(&spec, transaction.to_string()).expect("write edit spec");
        let edit = run_json(&[
            "annotate",
            path_str(&path),
            "--edit",
            path_str(&spec),
            "-o",
            path_str(&edited),
            "--json",
        ]);
        assert_eq!(edit["published"], true);
        verify_points(&edited, mode, size, &[at, second]);
    }
}

#[test]
fn point_creation_schema_and_invalid_display_mode() {
    let schema = run_json(&["schema", "annotate"]);
    let types = &schema["drawing_schema"]["properties"]["entities"]["items"]["properties"]["type"]["enum"];
    assert!(types.as_array().unwrap().contains(&json!("point")));

    let dir = temp_dir();
    let path = dir.path().join("invalid.dxf");
    let spec = dir.path().join("create.json");
    let invalid = json!({
        "units": "mm", "point_display_mode": 5,
        "entities": [{"type": "point", "at": [0., 0.]}],
    });
    std::fs::write(&spec, invalid.to_string()).expect("write invalid create spec");
    let out = cli(&["annotate", "--create", path_str(&spec), "-o", path_str(&path), "--json"]);
    assert!(!out.status.success());
    let error: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(error["error_code"], "INVALID_ARGS");
    assert!(error["message"].as_str().unwrap().contains("point_display_mode"));
    assert!(!path.exists());
}
