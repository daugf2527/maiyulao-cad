#![cfg(feature = "cli")]
//! `annotate --edit` returns color and lineweight to the layer or block (#450).

use acadrust::{
    objects::{BookColor, ObjectType},
    types::LineWeight,
    CadDocument, Color, DwgReader, DwgWriter, DxfReader, EntityType, Handle,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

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

fn create(spec: &Value, out: &Path) -> (bool, Value) {
    let file = out.with_extension("create.json");
    std::fs::write(&file, spec.to_string()).unwrap();
    run(&["annotate", "--create", path_str(&file), "-o", path_str(out), "--json"])
}

fn set(src: &Path, handle: Handle, values: &Value, out: &Path) -> (bool, Value) {
    let hex = format!("{:X}", handle.value());
    let (_, links) = run(&["query", path_str(src), "--dependencies", &hex, "--json"]);
    let mut op = values.clone();
    op["op"] = json!("set");
    op["handle_hex"] = json!(hex);
    let file = out.with_extension("edit.json");
    let edit = json!({"snapshot_version": links["snapshot_version"], "operations": [op]});
    std::fs::write(&file, edit.to_string()).unwrap();
    run(&["annotate", path_str(src), "--edit", path_str(&file), "-o", path_str(out), "--json"])
}

fn style(doc: &CadDocument, handle: Handle) -> (Color, LineWeight) {
    let common = doc.get_entity(handle).expect("entity").common();
    (common.color, common.line_weight)
}

fn lines(doc: &CadDocument) -> Vec<Handle> {
    let is_line = |e: &&EntityType| matches!(e, EntityType::Line(_));
    let mut handles: Vec<_> = doc.entities().filter(is_line).map(|e| e.common().handle).collect();
    handles.sort_unstable();
    handles
}

/// A red line, 0.50 mm.
fn red_line(dir: &Path, ext: &str) -> (PathBuf, Handle) {
    let path = dir.join(format!("plan.{ext}"));
    let line = json!({"type": "line", "from": [0, 0], "to": [100, 0], "color": 1, "lineweight": 50});
    let (ok, body) = create(&json!({"units": "mm", "entities": [line]}), &path);
    assert!(ok, "{body}");
    let doc = read(&path);
    let handle = lines(&doc)[0];
    assert_eq!(style(&doc, handle), (Color::Index(1), LineWeight::Value(50)));
    (path, handle)
}

#[test]
fn set_accepts_bylayer_byblock_and_the_numbers_as_before() {
    let dir = hermetic_tempdir();
    let red = Color::Index(1);
    let cases = [
        (json!({"color": "ByLayer", "lineweight": "ByLayer"}), Color::ByLayer, LineWeight::ByLayer),
        (json!({"color": "BYBLOCK", "lineweight": "byblock"}), Color::ByBlock, LineWeight::ByBlock),
        (json!({"lineweight": "Default"}), red, LineWeight::Default),
        (json!({"color": 3, "lineweight": 25}), Color::Index(3), LineWeight::Value(25)),
        (json!({"lineweight": "0.30mm"}), red, LineWeight::Value(30)),
    ];
    for ext in ["dxf", "dwg"] {
        let (src, line) = red_line(dir.path(), ext);
        for (i, (values, color, weight)) in cases.iter().enumerate() {
            let out = dir.path().join(format!("out-{i}.{ext}"));
            let (ok, body) = set(&src, line, values, &out);
            assert!(ok, "{ext} {values}: {body}");
            assert_eq!(style(&read(&out), line), (*color, *weight), "{ext} {values}");
        }
    }
}

#[test]
fn a_line_of_a_real_drawing_gets_bylayer_back() {
    let dir = hermetic_tempdir();
    let src = dir.path().join("lineweights.dwg");
    let fixture = "../../tests/fixtures/public_dwgs/lineweights.dwg";
    std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join(fixture), &src).unwrap();
    let line = Handle::new(0xC8);
    assert!(lines(&read(&src)).contains(&line));

    let own = dir.path().join("own.dwg");
    let (ok, body) = set(&src, line, &json!({"color": 6, "lineweight": 211}), &own);
    assert!(ok, "{body}");
    assert_eq!(style(&read(&own), line), (Color::Index(6), LineWeight::Value(211)));

    let back = dir.path().join("back.dwg");
    let values = json!({"color": "ByLayer", "lineweight": "ByLayer", "linetype": "ByLayer"});
    let (ok, body) = set(&own, line, &values, &back);
    assert!(ok, "{body}");
    assert_eq!(style(&read(&back), line), (Color::ByLayer, LineWeight::ByLayer));
}

/// In a DWG such a color is a link to an object of the drawing.
#[test]
fn a_color_book_color_can_be_replaced() {
    let dir = hermetic_tempdir();
    let src = dir.path().join("book.dwg");
    let line = |y: i32| json!({"type": "line", "from": [0, y], "to": [100, y]});
    let (ok, body) = create(&json!({"units": "mm", "entities": [line(0), line(10)]}), &src);
    assert!(ok, "{body}");
    let mut doc = read(&src);
    let book = doc.allocate_handle();
    let mut color = BookColor::new();
    color.handle = book;
    color.owner = doc.header.acad_color_dict_handle;
    color.color = Color::from_rgb(175, 43, 30);
    color.book_name = "RAL CLASSIC".into();
    color.color_name = "RAL 3000".into();
    let Some(ObjectType::Dictionary(colors)) = doc.objects.get_mut(&color.owner) else {
        panic!("no color dictionary");
    };
    colors.add_entry("RAL CLASSIC$RAL 3000", book);
    let rgb = color.color;
    doc.objects.insert(book, ObjectType::BookColor(color));
    let handles = lines(&doc);
    for h in &handles {
        let common = doc.get_entity_mut(*h).unwrap().common_mut();
        common.color = rgb;
        common.color_name = Some("RAL CLASSIC$RAL 3000".into());
        common.color_book_handle = Some(book);
    }
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let doc = read(&src);
    let common = doc.get_entity(handles[0]).unwrap().common();
    assert_eq!(common.color_name.as_deref(), Some("RAL CLASSIC$RAL 3000"));

    for (i, (value, expected)) in
        [(json!(3), Color::Index(3)), (json!("ByLayer"), Color::ByLayer)].into_iter().enumerate()
    {
        let out = dir.path().join(format!("out-{i}.dwg"));
        let (ok, body) = set(&src, handles[0], &json!({ "color": value }), &out);
        assert!(ok, "{value}: {body}");
        let saved = read(&out);
        let common = saved.get_entity(handles[0]).unwrap().common();
        assert_eq!((common.color, &common.color_name), (expected, &None));
        // The other line keeps its color.
        let common = saved.get_entity(handles[1]).unwrap().common();
        assert_eq!(common.color, rgb);
        assert_eq!(common.color_name.as_deref(), Some("RAL CLASSIC$RAL 3000"));
    }
}

#[test]
fn new_entities_can_follow_their_block() {
    let dir = hermetic_tempdir();
    for ext in ["dxf", "dwg"] {
        let path = dir.path().join(format!("block.{ext}"));
        let part = json!({"type": "line", "from": [0, 0], "to": [10, 0],
            "color": "ByBlock", "lineweight": "ByBlock"});
        let spec = json!({"units": "mm", "blocks": [{"name": "PART", "entities": [part]}],
            "entities": [{"type": "insert", "block": "PART", "at": [0, 0]}]});
        let (ok, body) = create(&spec, &path);
        assert!(ok, "{ext}: {body}");
        let doc = read(&path);
        assert_eq!(style(&doc, lines(&doc)[0]), (Color::ByBlock, LineWeight::ByBlock), "{ext}");
    }
}

#[test]
fn other_values_are_still_refused() {
    let dir = hermetic_tempdir();
    let (src, line) = red_line(dir.path(), "dxf");
    let out = dir.path().join("out.dxf");
    let color = "color must be 1..255, \"ByLayer\", \"ByBlock\", or { rgb: [r, g, b] }";
    for (values, reason) in [
        (json!({"color": 0}), color),
        (json!({"color": 256}), color),
        (json!({"color": 1.5}), color),
        (json!({"color": "red"}), color),
        (json!({"lineweight": -1}), "standard CAD lineweight"),
        (json!({"lineweight": "thick"}), "invalid lineweight"),
    ] {
        let (ok, body) = set(&src, line, &values, &out);
        assert!(!ok, "{values}: {body}");
        assert!(body["message"].as_str().unwrap().contains(reason), "{values}: {body}");
        assert!(!out.exists());
    }

    // A layer has no layer or block to follow.
    let layer = json!({"name": "WALL", "color": 7, "lineweight": "ByLayer"});
    let entity = json!({"type": "line", "from": [0, 0], "to": [1, 0]});
    let (ok, body) = create(&json!({"units": "mm", "layers": [layer], "entities": [entity]}), &out);
    assert!(!ok, "{body}");
    assert!(body["message"].as_str().unwrap().contains("invalid lineweight"), "{body}");
}
