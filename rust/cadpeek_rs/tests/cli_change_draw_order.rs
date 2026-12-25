#![cfg(feature = "cli")]

use acadrust::{CadDocument, DwgReader, DwgWriter, DxfReader, DxfWriter, EntityType, Handle, Line, Vector3};
use cad_kernel::sort_order::SortOrderIndex;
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

/// Model handles from the first drawn to the last.
fn order(path: &Path) -> Vec<Handle> {
    let doc = read(path);
    let block = doc.block_records.get("*Model_Space").unwrap();
    SortOrderIndex::build(&doc).ordered_handles(block.handle, &block.entity_handles)
}

fn hex(h: Handle) -> String {
    format!("{:X}", h.value())
}

/// Three lines, the last on a locked layer. Such a drawing has no draw order table.
fn drawing(dir: &Path, ext: &str) -> PathBuf {
    let mut doc = CadDocument::new();
    let mut fixed = doc.layers.get("0").unwrap().clone();
    fixed.name = "FIXED".into();
    fixed.handle = doc.allocate_handle();
    fixed.lock();
    doc.layers.add(fixed).unwrap();
    for (y, layer) in [(0.0, "0"), (10.0, "0"), (20.0, "FIXED")] {
        let mut line = Line::from_points(Vector3::new(0.0, y, 0.0), Vector3::new(50.0, y, 0.0));
        line.common.layer = layer.into();
        doc.add_entity(EntityType::Line(line)).unwrap();
    }
    let path = dir.join(format!("plan.{ext}"));
    if ext == "dwg" {
        DwgWriter::write_to_file(&path, &doc).unwrap();
    } else {
        DxfWriter::new(&doc).write_to_file(&path).unwrap();
    }
    path
}

fn edit(src: &Path, name: &str, operations: Value, extra: Option<Value>) -> (PathBuf, Output) {
    let src_str = src.to_str().unwrap();
    let query = cli(&["query", src_str, "--limit", "1", "--json"]);
    let query: Value = serde_json::from_slice(&query.stdout).expect("query JSON");
    let mut request =
        json!({"snapshot_version": query["snapshot_version"], "operations": operations});
    if let Some(expected) = extra {
        request["expected_changes"] = expected;
    }
    let dir = tempfile::tempdir().unwrap();
    let spec = dir.path().join("edit.json");
    std::fs::write(&spec, request.to_string()).unwrap();
    let out = src.with_file_name(name).with_extension(src.extension().unwrap());
    let args = ["annotate", src_str, "--edit", spec.to_str().unwrap(), "-o"];
    let result = cli(&[&args[..], &[out.to_str().unwrap(), "--json"]].concat());
    (out, result)
}

fn saved(edited: (PathBuf, Output)) -> PathBuf {
    let (out, result) = edited;
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    out
}

#[test]
fn a_new_hatch_goes_behind_its_outline_and_later_objects_stay_on_top() {
    for ext in ["dxf", "dwg"] {
        let dir = tempfile::tempdir().unwrap();
        let src = drawing(dir.path(), ext);
        let [floor, outline, top] = order(&src)[..] else { panic!("three lines") };
        let hatch = json!({"op": "add", "id": "fill", "type": "hatch", "layer": "0",
            "pattern": "SOLID", "points": [[0, 0], [50, 0], [50, 10], [0, 10]]});
        let below = json!({"op": "draw_order", "refs": ["fill"], "below": [hex(outline)]});
        let first = saved(edit(&src, "first", json!([hatch, below]), None));
        let after = order(&first);
        let fill = after[1];
        assert_eq!(after, [floor, fill, outline, top], "{ext}");

        let line = json!({"op": "add", "type": "line", "layer": "0", "from": [0, 5], "to": [9, 5]});
        let second = saved(edit(&first, "second", json!([line]), None));
        let after = order(&second);
        assert_eq!(after[..4], [floor, fill, outline, top], "{ext}");
        assert_eq!(after.len(), 5, "{ext}");

        let front = json!({"op": "draw_order", "handles": [hex(floor)], "to": "front"});
        let third = saved(edit(&second, "third", json!([front]), None));
        assert_eq!(order(&third), [fill, outline, top, after[4], floor], "{ext}");
    }
}

#[test]
fn objects_added_after_the_operation_leave_room_for_the_next_edit() {
    for ext in ["dxf", "dwg"] {
        let dir = tempfile::tempdir().unwrap();
        let src = drawing(dir.path(), ext);
        let bottom = order(&src)[1];
        let line = json!({"op": "add", "type": "line", "layer": "0", "from": [0, 5], "to": [9, 5]});
        let mut operations =
            vec![json!({"op": "draw_order", "handles": [hex(bottom)], "to": "back"})];
        operations.extend(vec![line.clone(); 6]);
        let mut path = saved(edit(&src, "0", json!(operations), None));
        for name in ["1", "2"] {
            let before = order(&path);
            assert_eq!(before[0], bottom, "{ext}");
            path = saved(edit(&path, name, json!([line, line, line, line]), None));
            assert_eq!(order(&path)[..before.len()], before, "{ext}, edit {name}");
        }
    }
}

#[test]
fn a_real_drawing_keeps_the_order_of_its_other_objects() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/public_dwgs");
    // One file has a draw order table with entries, the other has none.
    for name in ["mechanical_example-imperial.dwg", "lineweights.dwg"] {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join(name);
        std::fs::copy(fixtures.join(name), &src).unwrap();
        let mut expected = order(&src);
        let doc = read(&src);
        let free = |h: &Handle| {
            let layer = &doc.get_entity(*h).unwrap().common().layer;
            !doc.layers.get(layer).unwrap().is_locked()
        };
        let at = expected.iter().rposition(free).unwrap();
        let moved = expected.remove(at);
        expected.insert(0, moved);
        let back = json!([{"op": "draw_order", "handles": [hex(moved)], "to": "back"}]);
        assert_eq!(order(&saved(edit(&src, "out", back, None))), expected, "{name}");
    }
}

#[test]
fn unclear_or_protected_requests_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let src = drawing(dir.path(), "dxf");
    let [a, b, locked] = [0, 1, 2].map(|i| hex(order(&src)[i]));
    let doc = read(&src);
    let record = hex(doc.block_records.get("*Model_Space").unwrap().block_entity_handle);
    for (fields, message) in [
        (json!({"handles": [locked], "to": "back"}), "locked or missing layer FIXED"),
        (json!({"handles": [a]}), "either to or below"),
        (json!({"handles": [a], "to": "back", "below": [b]}), "either to or below"),
        (json!({"handles": [a], "below": [a]}), "below itself"),
        (json!({"handles": [a, a], "to": "back"}), "duplicate object"),
        (json!({"handles": [], "to": "back"}), "at least one object"),
        (json!({"handles": ["FFFF"], "to": "back"}), "missing or removed source"),
        (json!({"handles": [a], "to": "top"}), "unknown variant"),
        (json!({"handles": [a, record], "to": "back"}), "objects that are drawn in Model"),
    ] {
        let mut op = fields.clone();
        op["op"] = json!("draw_order");
        let (out, result) = edit(&src, "refused", json!([op]), None);
        let text = [result.stdout, result.stderr].concat();
        let text = String::from_utf8_lossy(&text);
        assert!(!result.status.success() && !out.exists(), "{fields}");
        assert!(text.contains(message), "{fields}: {text}");
    }
    let back = json!([{"op": "draw_order", "handles": [b], "to": "back"}]);
    let (out, result) = edit(&src, "refused", back, Some(json!({})));
    let text = [result.stdout, result.stderr].concat();
    assert!(!out.exists() && String::from_utf8_lossy(&text).contains("CLOSED_WORLD_UNVERIFIED"));
}
