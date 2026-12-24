#![cfg(feature = "cli")]

use acadrust::{CadDocument, DwgReader, DxfReader};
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

fn pattern(doc: &CadDocument, name: &str) -> Vec<f64> {
    let linetype = doc.line_types.get(name).expect("saved linetype");
    linetype.elements.iter().map(|e| e.length).collect()
}

fn drawing(dir: &Path, ext: &str) -> PathBuf {
    let path = dir.join(format!("plan.{ext}"));
    let spec = json!({"units": "mm", "entities": [
        {"type": "line", "layer": "0", "from": [0, 0], "to": [100, 0]}]});
    _rust_core::drawing::create(&spec, path.to_str().unwrap()).unwrap();
    path
}

/// Give the first line of `src` a linetype and save the result as `name`.
fn edit(src: &Path, name: &str, linetypes: Value, linetype: &str) -> (PathBuf, Output) {
    let src_str = src.to_str().unwrap();
    let query = cli(&["query", src_str, "--type", "LINE", "--limit", "1", "--json"]);
    let query: Value = serde_json::from_slice(&query.stdout).expect("query JSON");
    let request = json!({
        "snapshot_version": query["snapshot_version"],
        "linetypes": linetypes,
        "operations": [{"op": "set", "handle_hex": query["entities"][0]["handle_hex"],
            "linetype": linetype}],
    });
    let spec = src.with_file_name(name).with_extension("json");
    std::fs::write(&spec, request.to_string()).unwrap();
    let out = src.with_file_name(name).with_extension(src.extension().unwrap());
    let args = ["annotate", src_str, "--edit", spec.to_str().unwrap(), "-o"];
    let result = cli(&[&args[..], &[out.to_str().unwrap(), "--json"]].concat());
    (out, result)
}

#[test]
fn edit_adds_linetypes_and_keeps_existing_ones() {
    for ext in ["dxf", "dwg"] {
        let dir = tempfile::tempdir().unwrap();
        let src = drawing(dir.path(), ext);
        let both = json!([{"name": "HIDDEN", "pattern": [6, -3], "description": "Hidden __ __"},
            {"name": "UNUSED", "pattern": [12, -3, 0, -3]}]);
        let (first, result) = edit(&src, "first", both, "HIDDEN");
        assert!(result.status.success(), "{ext}: {}", String::from_utf8_lossy(&result.stderr));
        let doc = read(&first);
        assert_eq!(pattern(&doc, "HIDDEN"), [6.0, -3.0]);
        assert_eq!(pattern(&doc, "UNUSED"), [12.0, -3.0, 0.0, -3.0]);
        assert_eq!(doc.entities().next().unwrap().common().linetype, "HIDDEN");

        // The name is taken now, in any case: the drawing's own pattern stays.
        let again = json!([{"name": "hidden", "pattern": [1, -1]}, {"name": "NEW", "pattern": [2, -2]}]);
        let (second, result) = edit(&first, "second", again, "NEW");
        assert!(result.status.success(), "{ext}: {}", String::from_utf8_lossy(&result.stderr));
        let doc = read(&second);
        assert_eq!(pattern(&doc, "HIDDEN"), [6.0, -3.0]);
        assert_eq!(pattern(&doc, "NEW"), [2.0, -2.0]);
    }
}

#[test]
fn edit_refuses_invalid_linetypes() {
    let dir = tempfile::tempdir().unwrap();
    let src = drawing(dir.path(), "dxf");
    for linetypes in [
        json!([{"name": "A", "pattern": []}]),
        json!([{"name": "A", "pattern": [0, 0]}]),
        json!([{"name": "A", "pattern": vec![1; 13]}]),
        json!([{"name": "A", "pattern": [1, -1]}, {"name": "a", "pattern": [2, -2]}]),
    ] {
        let (out, result) = edit(&src, "refused", linetypes, "Continuous");
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success(), "accepted");
        assert!(stderr.contains("INVALID_ARGS") && stderr.contains("duplicate linetype"), "{stderr}");
        assert!(!out.exists());
    }
}
