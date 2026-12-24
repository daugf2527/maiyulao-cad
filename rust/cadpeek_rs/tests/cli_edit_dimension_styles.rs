#![cfg(feature = "cli")]

use acadrust::entities::Dimension;
use acadrust::{CadDocument, DwgReader, DwgWriter, DxfReader, DxfWriter, EntityType, Line, Vector3};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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

fn read(path: &Path) -> CadDocument {
    if path.extension().unwrap() == "dwg" {
        DwgReader::from_file(path).unwrap().read().unwrap()
    } else {
        DxfReader::from_file(path).unwrap().read().unwrap()
    }
}

/// A drawing whose only style has a scale of its own, as real drawings often do.
fn scaled_drawing(dir: &Path, ext: &str) -> PathBuf {
    let mut doc = CadDocument::new();
    doc.dim_styles.get_mut("Standard").unwrap().dimscale = 50.0;
    let line = Line::from_points(Vector3::ZERO, Vector3::new(5000.0, 0.0, 0.0));
    doc.add_entity(EntityType::Line(line)).unwrap();
    let path = dir.join(format!("plan.{ext}"));
    if ext == "dwg" {
        DwgWriter::write_to_file(&path, &doc).unwrap();
    } else {
        DxfWriter::new(&doc).write_to_file(&path).unwrap();
    }
    path
}

fn edit(src: &Path, styles: Value, dimension_style: &str) -> (PathBuf, Output) {
    let src_str = src.to_str().unwrap();
    let query = cli(&["query", src_str, "--limit", "1", "--json"]);
    let query: Value = serde_json::from_slice(&query.stdout).expect("query JSON");
    let request = json!({
        "snapshot_version": query["snapshot_version"],
        "dimension_styles": styles,
        "operations": [{"op": "add", "type": "dimension", "layer": "0", "axis": "x",
            "from": [0, 0], "to": [5000, 0], "offset": 1000, "style": dimension_style}],
    });
    let spec = src.with_extension("json");
    std::fs::write(&spec, request.to_string()).unwrap();
    let out = src.with_file_name("out").with_extension(src.extension().unwrap());
    let args = ["annotate", src_str, "--edit", spec.to_str().unwrap(), "-o"];
    let result = cli(&[&args[..], &[out.to_str().unwrap(), "--json"]].concat());
    (out, result)
}

#[test]
fn edit_adds_a_style_whose_sizes_are_drawing_sizes() {
    for ext in ["dxf", "dwg"] {
        let dir = tempfile::tempdir().unwrap();
        let src = scaled_drawing(dir.path(), ext);
        let styles = json!([{"name": "Plan", "text_height": 2.5, "arrow_size": 2, "decimals": 0}]);
        let (out, result) = edit(&src, styles, "Plan");
        assert!(result.status.success(), "{ext}: {}", String::from_utf8_lossy(&result.stderr));

        let doc = read(&out);
        let style = doc.dim_styles.get("Plan").expect("saved style");
        assert_eq!((style.dimtxt, style.dimasz, style.dimdec), (2.5, 2.0, 0));
        assert_eq!(style.dimscale, 1.0);
        assert_eq!(doc.dim_styles.get("Standard").unwrap().dimscale, 50.0);

        let block = doc
            .entities()
            .find_map(|e| match e {
                EntityType::Dimension(d) if matches!(**d, Dimension::Linear(_)) => {
                    assert_eq!(d.base().style_name, "Plan");
                    Some(d.base().block_name.clone())
                }
                _ => None,
            })
            .expect("saved dimension");
        let heights: Vec<f64> = doc.block_records.get(&block).unwrap().entity_handles.iter()
            .filter_map(|&h| match doc.get_entity(h) {
                Some(EntityType::MText(t)) => Some(t.height),
                _ => None,
            })
            .collect();
        assert_eq!(heights, [2.5], "{ext}: drawn text height");
    }
}

#[test]
fn edit_refuses_existing_invalid_or_too_many_styles() {
    let dir = tempfile::tempdir().unwrap();
    let src = scaled_drawing(dir.path(), "dxf");
    let many: Vec<_> = (0..129).map(|i| json!({"name": format!("S{i}"), "text_height": 1})).collect();
    for (styles, message) in [
        (json!([{"name": "STANDARD", "text_height": 2.5}]), "invalid dimension style name"),
        (json!([{"name": "Plan", "text_height": 2.5, "decimals": 9}]), "or decimals"),
        (json!([{"name": "Plan", "text_height": 0}]), "text_height"),
        (json!(many), "maximum 128 dimension styles"),
    ] {
        let (out, result) = edit(&src, styles, "Standard");
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success() && stderr.contains("INVALID_ARGS"), "{stderr}");
        assert!(stderr.contains(message), "expected {message:?} in {stderr}");
        assert!(!out.exists());
    }
}
