#![cfg(feature = "cli")]
//! `annotate --edit` mirrors and arrays TEXT and MTEXT with the rest of the plan (#453).

use acadrust::{CadDocument, DwgReader, DwgWriter, DxfReader, DxfWriter, EntityType, Handle};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

type Box4 = [f64; 4];

/// The JSON the command prints, and whether it succeeded.
fn run(args: &[&str]) -> (bool, Value) {
    let out = hermetic_cmd().args(args).output().expect("run CLI");
    let body = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!("{args:?}: {e}: {}", String::from_utf8_lossy(&out.stderr));
    });
    (out.status.success(), body)
}

fn read(path: &Path) -> CadDocument {
    if path.extension().is_some_and(|e| e == "dwg") {
        DwgReader::from_file(path).unwrap().read().unwrap()
    } else {
        DxfReader::from_file(path).unwrap().read().unwrap()
    }
}

/// The handles of the created entities, in the order of the spec.
fn create(spec: &Value, out: &Path) -> Vec<String> {
    let file = out.with_extension("create.json");
    std::fs::write(&file, spec.to_string()).unwrap();
    let args = ["annotate", "--create", path_str(&file), "-o", path_str(out), "--json"];
    let (ok, body) = run(&args);
    assert!(ok, "{body}");
    handles(&body["entities"], |e| &e["handle_hex"])
}

fn handles(list: &Value, handle: impl Fn(&Value) -> &Value) -> Vec<String> {
    let list = list.as_array().unwrap_or_else(|| panic!("no list: {list}"));
    list.iter().map(|e| handle(e).as_str().expect("handle").to_owned()).collect()
}

fn edit(src: &Path, any: &str, operations: &Value, out: &Path) -> (bool, Value) {
    let (_, links) = run(&["query", path_str(src), "--dependencies", any, "--json"]);
    let file = out.with_extension("edit.json");
    let edit = json!({"snapshot_version": links["snapshot_version"], "operations": operations});
    std::fs::write(&file, edit.to_string()).unwrap();
    run(&["annotate", path_str(src), "--edit", path_str(&file), "-o", path_str(out), "--json"])
}

/// The result handles of the first operation.
fn edited(src: &Path, any: &str, operations: &Value, out: &Path) -> Vec<String> {
    let (ok, body) = edit(src, any, operations, out);
    assert!(ok, "{operations}: {body}");
    handles(&body["changes"][0]["result_handles"], |h| h)
}

/// The box `query` reports for every entity of model space. A drawing may open in a layout, which
/// lists only what its viewports show.
fn boxes(path: &Path) -> HashMap<String, Box4> {
    let args =
        ["query", path_str(path), "--layout", "Model", "--no-rotate", "--limit", "0", "--json"];
    let (ok, body) = run(&args);
    assert!(ok, "{body}");
    let entities = body["entities"].as_array().expect("entities");
    let one = |e: &Value| {
        let corner = |i: usize| e["bbox"][i].as_f64().expect("bbox");
        let handle = e["handle_hex"].as_str().expect("handle").to_owned();
        (handle, [corner(0), corner(1), corner(2), corner(3)])
    };
    entities.iter().map(one).collect()
}

fn assert_box(actual: Box4, expected: Box4, what: &str) {
    let same = actual.iter().zip(&expected).all(|(a, b)| (a - b).abs() < 0.05);
    assert!(same, "{what}: {actual:?} instead of {expected:?}");
}

fn text(doc: &CadDocument, handle: &str) -> acadrust::Text {
    let handle = Handle::new(u64::from_str_radix(handle, 16).unwrap());
    match doc.get_entity(handle) {
        Some(EntityType::Text(t)) => (**t).clone(),
        other => panic!("{handle:?} is not a TEXT: {other:?}"),
    }
}

/// A single-line text of every justification and one paragraph, each at four angles.
fn labels() -> Vec<Value> {
    let justify = ["L", "C", "R", "ML", "MC", "MR", "TL", "TC", "TR", "BL", "BC", "BR"];
    let mut out = Vec::new();
    for (column, angle) in [0, 35, 90, 200].into_iter().enumerate() {
        let x = 3000 + 2000 * column;
        for (row, justify) in justify.iter().enumerate() {
            out.push(json!({"type": "text", "at": [x, 500 + 900 * row], "value": "Room 12",
                "height": 100, "rotation_deg": angle, "justify": justify}));
        }
        out.push(json!({"type": "mtext", "at": [x, 12000], "value": "Kitchen\nNorth",
            "height": 100, "width": 900, "rotation_deg": angle}));
    }
    out
}

#[test]
fn mirrored_text_stays_readable_and_covers_the_mirrored_box() {
    let dir = hermetic_tempdir();
    let flip_x = |[a, b, c, d]: Box4| [-c, b, -a, d];
    let flip_y = |[a, b, c, d]: Box4| [a, -d, c, -b];
    let swap = |[a, b, c, d]: Box4| [b, a, d, c];
    let axes: [(Value, &dyn Fn(Box4) -> Box4); 3] = [
        (json!([[0, 0], [0, 1]]), &flip_x),
        (json!([[0, 0], [1, 0]]), &flip_y),
        (json!([[0, 0], [1, 1]]), &swap),
    ];
    let labels = labels();
    for ext in ["dxf", "dwg"] {
        let src = dir.path().join(format!("labels.{ext}"));
        let ids = create(&json!({"units": "mm", "entities": labels}), &src);
        let before = boxes(&src);
        for (i, (axis, reflect)) in axes.iter().enumerate() {
            let out = dir.path().join(format!("mirror-{i}.{ext}"));
            let op = json!([{"op": "mirror", "handles": ids, "axis": axis}]);
            let copies = edited(&src, &ids[0], &op, &out);
            assert_eq!(copies.len(), ids.len());
            let after = boxes(&out);
            let doc = read(&out);
            for ((id, copy), label) in ids.iter().zip(&copies).zip(&labels) {
                let what = format!("{ext} {axis} {label}");
                assert_box(after[id], before[id], &what);
                assert_box(after[copy], reflect(before[id]), &what);
                if label["type"] == "text" {
                    assert_eq!(text(&doc, copy).generation_flags, 0, "{what}");
                }
            }
        }
    }
}

#[test]
fn text_of_a_real_drawing_is_mirrored_in_place_and_arrayed() {
    let dir = hermetic_tempdir();
    let src = dir.path().join("lineweights.dwg");
    let fixture = "../../tests/fixtures/public_dwgs/lineweights.dwg";
    std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join(fixture), &src).unwrap();
    let doc = read(&src);
    let model = doc.block_records.get("*Model_Space").unwrap().handle;
    let mut ids: Vec<Handle> = doc
        .entities()
        .filter(|e| matches!(e, EntityType::Text(_)) && e.common().owner_handle == model)
        .map(|e| e.common().handle)
        .collect();
    ids.sort_unstable();
    let id = format!("{:X}", ids[0].value());
    let before = boxes(&src);
    let [a, b, c, d] = before[&id];

    let out = dir.path().join("mirror.dwg");
    let op = json!([{"op": "mirror", "handles": [id], "axis": [[0, 0], [0, 1]],
        "keep_source": false}]);
    assert_eq!(edited(&src, &id, &op, &out), [id.clone()]);
    let after = boxes(&out);
    assert_eq!(after.len(), before.len());
    assert_box(after[&id], [-c, b, -a, d], "mirror");
    assert_eq!(text(&read(&out), &id).value, text(&doc, &id).value);

    let out = dir.path().join("array.dwg");
    let op = json!([{"op": "array", "handle_hex": id, "rows": 2, "cols": 2, "spacing": [50, -30]}]);
    let cells = edited(&src, &id, &op, &out);
    let after = boxes(&out);
    assert_eq!(after.len(), before.len() + 3);
    for (cell, [x, y]) in cells.iter().zip([[0., 0.], [50., 0.], [0., -30.], [50., -30.]]) {
        assert_box(after[cell], [a + x, b + y, c + x, d + y], "array");
    }
}

#[test]
fn array_copies_every_kind_of_text() {
    let dir = hermetic_tempdir();
    let labels = labels();
    for ext in ["dxf", "dwg"] {
        let src = dir.path().join(format!("labels.{ext}"));
        let ids = create(&json!({"units": "mm", "entities": labels}), &src);
        let before = boxes(&src);
        // The centered text and the paragraph of the second column.
        for id in [&ids[14], &ids[25]] {
            let out = dir.path().join(format!("array-{id}.{ext}"));
            let op = json!([{"op": "array", "handle_hex": id, "rows": 1, "cols": 3,
                "spacing": [700, 0]}]);
            let cells = edited(&src, id, &op, &out);
            assert_eq!(cells.len(), 3);
            let after = boxes(&out);
            let [a, b, c, d] = before[id];
            for (cell, x) in cells.iter().zip([0., 700., 1400.]) {
                assert_box(after[cell], [a + x, b, c + x, d], &format!("{ext} {id}"));
            }
        }
    }
}

#[test]
fn mirrtext_reflects_the_letters() {
    let dir = hermetic_tempdir();
    let door = json!({"name": "DOOR", "entities": [
        {"type": "line", "from": [0, 0], "to": [900, 0]},
        {"type": "attdef", "tag": "NUMBER", "at": [100, 50], "height": 100, "default": "D-01"}]});
    let spec = json!({"units": "mm", "blocks": [door], "entities": [
        {"type": "text", "at": [1000, 200], "value": "Room 12", "height": 100},
        {"type": "mtext", "at": [1000, 900], "value": "Kitchen", "height": 100, "width": 900},
        {"type": "insert", "block": "DOOR", "at": [1000, 1500]}]});
    for ext in ["dxf", "dwg"] {
        let src = dir.path().join(format!("plan.{ext}"));
        let ids = create(&spec, &src);
        let mut doc = read(&src);
        assert!(!doc.header.mirror_text);
        doc.header.mirror_text = true;
        if ext == "dwg" {
            DwgWriter::write_to_file(&src, &doc).unwrap();
        } else {
            DxfWriter::new(&doc).write_to_file(&src).unwrap();
        }
        let out = dir.path().join(format!("mirror.{ext}"));
        let op = json!([{"op": "mirror", "handles": ids, "axis": [[0, 0], [0, 1]]}]);
        let copies = edited(&src, &ids[0], &op, &out);

        let doc = read(&out);
        assert_eq!(text(&doc, &ids[0]).generation_flags, 0, "{ext}");
        let label = text(&doc, &copies[0]);
        assert_eq!(label.generation_flags, 2, "{ext}");
        assert!((label.insertion_point.x + 1000.).abs() < 1e-6, "{ext} {label:?}");

        let entity = |hex: &str| {
            let handle = Handle::new(u64::from_str_radix(hex, 16).unwrap());
            doc.get_entity(handle).expect("copy").clone()
        };
        let EntityType::MText(paragraph) = entity(&copies[1]) else {
            panic!("{ext}: no MTEXT");
        };
        assert!((paragraph.normal.z + 1.).abs() < 1e-9, "{ext} {paragraph:?}");
        assert!((paragraph.insertion_point.x + 1000.).abs() < 1e-6, "{ext} {paragraph:?}");
        for (hex, flags) in [(&ids[2], 0), (&copies[2], 2)] {
            let EntityType::Insert(door) = entity(hex) else {
                panic!("{ext}: no INSERT");
            };
            assert_eq!(door.attributes[0].text_generation_flags, flags, "{ext}");
        }
    }
}

#[test]
fn other_types_are_still_refused() {
    let dir = hermetic_tempdir();
    let src = dir.path().join("ellipse.dxf");
    let ellipse = json!({"type": "ellipse", "center": [500, 0], "major_axis": [100, 0],
        "ratio": 0.5});
    let ids = create(&json!({"units": "mm", "entities": [ellipse]}), &src);
    let out = dir.path().join("out.dxf");
    for op in [
        json!({"op": "mirror", "handles": ids, "axis": [[0, 0], [0, 1]]}),
        json!({"op": "array", "handle_hex": ids[0], "rows": 1, "cols": 2, "spacing": [300, 0]}),
    ] {
        let (ok, body) = edit(&src, &ids[0], &json!([op]), &out);
        assert!(!ok, "{body}");
        assert!(body["message"].as_str().unwrap().contains("TEXT, MTEXT or"), "{body}");
        assert!(!out.exists());
    }
}
