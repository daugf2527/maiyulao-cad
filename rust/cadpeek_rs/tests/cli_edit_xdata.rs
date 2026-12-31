#![cfg(feature = "cli")]
//! `annotate --edit` keeps the extended data of an object in every new object made from it (#487).

use acadrust::{
    tables::AppId,
    xdata::{ExtendedDataRecord, XDataValue},
    CadDocument, DwgReader, DwgWriter, DxfReader, DxfWriter, EntityType, Handle, Vector3,
};
use serde_json::{json, Value};
use std::path::Path;

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

const APP: &str = "MYAPP";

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

fn entity<'a>(doc: &'a CadDocument, hex: &str) -> &'a EntityType {
    doc.get_entity(handle(hex)).unwrap_or_else(|| panic!("no object {hex}"))
}

fn handle(hex: &str) -> Handle {
    Handle::new(u64::from_str_radix(hex, 16).unwrap())
}

fn hexes(list: &Value) -> Vec<String> {
    let list = list.as_array().unwrap_or_else(|| panic!("no list: {list}"));
    list.iter().map(|h| h.as_str().expect("handle").to_owned()).collect()
}

/// Two lines from the origin, a polyline, a circle, a block and two texts, all with the extended
/// data that `data` returns for the handles of these objects.
fn drawing(out: &Path, data: impl Fn(&[String]) -> Vec<XDataValue>) -> Vec<String> {
    let mark = json!({"name": "MARK", "entities": [
        {"type": "line", "from": [0, 0], "to": [50, 50]}]});
    let spec = json!({"units": "mm", "blocks": [mark], "entities": [
        {"type": "line", "from": [0, 0], "to": [1000, 0]},
        {"type": "line", "from": [0, 0], "to": [0, 1000]},
        {"type": "polyline", "points": [[2000, 0], [3000, 0], [3000, 400]]},
        {"type": "circle", "center": [4000, 0], "radius": 100},
        {"type": "insert", "block": "MARK", "at": [5000, 0]},
        {"type": "text", "at": [6000, 0], "value": "Room 12", "height": 100},
        {"type": "mtext", "at": [7000, 0], "value": "Kitchen", "height": 100, "width": 900}]});
    let file = out.with_extension("create.json");
    std::fs::write(&file, spec.to_string()).unwrap();
    let args = ["annotate", "--create", path_str(&file), "-o", path_str(out), "--json"];
    let (ok, body) = run(&args);
    assert!(ok, "{body}");
    let rows = body["entities"].as_array().expect("entities");
    let ids: Vec<String> =
        rows.iter().map(|e| e["handle_hex"].as_str().expect("handle").to_owned()).collect();

    let mut doc = read(out);
    let mut app = AppId::new(APP);
    app.handle = doc.allocate_handle();
    doc.app_ids.add(app).unwrap();
    for id in &ids {
        let mut record = ExtendedDataRecord::new(APP);
        record.values = data(&ids);
        let common = doc.get_entity_mut(handle(id)).unwrap().common_mut();
        common.raw_record = None;
        common.extended_data.add_record(record);
    }
    if out.extension().is_some_and(|e| e == "dwg") {
        DwgWriter::write_to_file(out, &doc).unwrap();
    } else {
        DxfWriter::new(&doc).write_to_file(out).unwrap();
    }
    ids
}

fn edit(src: &Path, any: &str, operations: &Value, out: &Path) -> (bool, Value) {
    let (_, links) = run(&["query", path_str(src), "--dependencies", any, "--json"]);
    let file = out.with_extension("edit.json");
    let edit = json!({"snapshot_version": links["snapshot_version"], "operations": operations});
    std::fs::write(&file, edit.to_string()).unwrap();
    run(&["annotate", path_str(src), "--edit", path_str(&file), "-o", path_str(out), "--json"])
}

/// The changes of an edit that has to succeed.
fn edited(src: &Path, any: &str, operations: &Value, out: &Path) -> Vec<Value> {
    let (ok, body) = edit(src, any, operations, out);
    assert!(ok, "{operations}: {body}");
    body["changes"].as_array().expect("changes").clone()
}

fn note() -> Vec<XDataValue> {
    vec![
        XDataValue::String("wall 12".into()),
        XDataValue::Integer16(3),
        XDataValue::Real(2.5),
        XDataValue::Distance(100.),
    ]
}

/// The same with a place in the drawing and a direction.
fn placed(x: f64, direction: f64) -> Vec<XDataValue> {
    let mut values = note();
    values.push(XDataValue::Position3D(Vector3::new(x, 200., 0.)));
    values.push(XDataValue::Direction3D(Vector3::new(direction, 0., 0.)));
    values
}

fn assert_data(doc: &CadDocument, hex: &str, expected: &[XDataValue], what: &str) {
    use XDataValue::{Direction3D, Distance, Position3D};
    let object = entity(doc, hex);
    let record = object.common().extended_data.get_record(APP);
    let actual = &record.unwrap_or_else(|| panic!("{what}: no data on {object:?}")).values;
    let same = |(a, b): (&XDataValue, &XDataValue)| match (a, b) {
        (Position3D(a), Position3D(b)) | (Direction3D(a), Direction3D(b)) => {
            (*a - *b).length() < 1e-9
        }
        (Distance(a), Distance(b)) => (a - b).abs() < 1e-9,
        _ => a == b,
    };
    let equal = actual.len() == expected.len() && actual.iter().zip(expected).all(same);
    assert!(equal, "{what}: {actual:?} instead of {expected:?}");
}

fn hatch_data(x: f64, y: f64) -> Vec<XDataValue> {
    vec![
        XDataValue::Position3D(Vector3::new(x, y, 33.)),
        XDataValue::Point3D(Vector3::new(41., 42., 43.)),
        XDataValue::Displacement3D(Vector3::new(4., 5., 6.)),
        XDataValue::Direction3D(Vector3::UNIT_Y),
        XDataValue::Distance(5.),
    ]
}

#[test]
fn translated_hatches_move_world_positions_once_and_keep_local_data() {
    let dir = hermetic_tempdir();
    for ext in ["dxf", "dwg"] {
        let src = dir.path().join(format!("hatches.{ext}"));
        let spec = json!({"units": "mm", "entities": [
            {"type":"rect","id":"outer","from":[0,0],"to":[100,100]},
            {"type":"hatch","pattern":"SOLID","refs":["outer"],"associative":true},
            {"type":"hatch","pattern":"ANSI31","pattern_scale":2,"pattern_angle":17,
             "origin":[210,30],"points":[[200,0],[300,0],[300,100],[200,100]]},
            {"type":"circle","id":"disk","center":[450,50],"radius":50},
            {"type":"hatch","pattern":"SOLID","refs":["disk"],"associative":true}
        ]});
        let created = _rust_core::drawing::create(&spec, path_str(&src)).unwrap();
        let id = |i: usize| created["entities"][i]["handle_hex"].as_str().unwrap();
        let mut source = read(&src);
        let mut app = AppId::new(APP);
        app.handle = source.allocate_handle();
        source.app_ids.add(app).unwrap();
        for i in [1, 2, 4] {
            let common = source.get_entity_mut(handle(id(i))).unwrap().common_mut();
            let mut record = ExtendedDataRecord::new(APP);
            record.values = hatch_data(11., 22.);
            common.raw_record = None;
            common.extended_data.add_record(record);
        }
        if ext == "dwg" {
            DwgWriter::write_to_file(&src, &source).unwrap();
        } else {
            DxfWriter::new(&source).write_to_file(&src).unwrap();
        }
        let version = _rust_core::scene_ir::drawing_snapshot_version(&src).unwrap();
        for op in ["move", "copy"] {
            let out = dir.path().join(format!("{op}.{ext}"));
            let mut ops = vec![
                json!({"op":op, "handle_hex":id(2), "etype":"HATCH", "delta":[20,-5]}),
                json!({"op":"move", "handle_hex":id(0), "etype":"LWPOLYLINE", "delta":[20,-5]}),
                json!({"op":"move", "handle_hex":id(3), "etype":"CIRCLE", "delta":[20,-5]}),
            ];
            // Exercise both implicit propagation and an explicit matching transform.
            if op == "copy" {
                ops.push(json!({"op":"move","handle_hex":id(1),"etype":"HATCH","delta":[20,-5]}));
            }
            let request = json!({"snapshot_version":version, "operations":ops});
            let input = out.with_extension("edit.json");
            std::fs::write(&input, request.to_string()).unwrap();
            let saved = _rust_core::drawing::edit_from_file_with_opts(
                path_str(&src), path_str(&input), path_str(&out), true,
            ).unwrap();
            assert_eq!(saved["readback_verified"], true, "{saved}");
            assert_eq!(saved["associations_updated"], true, "{saved}");

            let doc = read(&out);
            let pattern = if op == "copy" {
                assert_data(&doc, id(2), &hatch_data(11., 22.), "copy source");
                saved["changes"][0]["new_handle_hex"].as_str().unwrap()
            } else {
                id(2)
            };
            let EntityType::Hatch(fill) = entity(&doc, pattern) else { panic!("missing pattern") };
            assert_eq!(fill.pattern_origin(), acadrust::Vector2::new(230., 25.));
            assert_data(&doc, pattern, &hatch_data(31., 17.), op);
            assert_data(&doc, id(1), &hatch_data(31., 17.), "whole associative hatch");
            // Moving just a circular clip leaves the hatch's placement alone.
            assert_data(&doc, id(4), &hatch_data(11., 22.), "clip only");
        }
    }
}

#[test]
fn mirror_and_array_carry_the_data_along_as_copy_does() {
    let dir = hermetic_tempdir();
    for ext in ["dxf", "dwg"] {
        let src = dir.path().join(format!("plan.{ext}"));
        let ids = drawing(&src, |_| placed(100., 1.));
        let types = ["LINE", "LINE", "LWPOLYLINE", "CIRCLE", "INSERT", "TEXT", "MTEXT"];
        let mut ops = vec![json!({"op": "mirror", "handles": ids, "axis": [[0, 0], [0, 1]]})];
        for (id, etype) in ids.iter().zip(types) {
            ops.push(json!({"op": "array", "handle_hex": id, "rows": 1, "cols": 2,
                "spacing": [700, 0]}));
            let mut copy =
                json!({"op": "copy", "handle_hex": id, "etype": etype, "delta": [700, 0]});
            if etype == "INSERT" {
                copy["block"] = json!("MARK");
            }
            ops.push(copy);
        }
        let out = dir.path().join(format!("edited.{ext}"));
        let changes = edited(&src, &ids[0], &json!(ops), &out);
        let doc = read(&out);

        let images = hexes(&changes[0]["result_handles"]);
        assert_eq!(images.len(), ids.len());
        for (id, image) in ids.iter().zip(&images) {
            assert_data(&doc, id, &placed(100., 1.), &format!("{ext} source"));
            assert_data(&doc, image, &placed(-100., -1.), &format!("{ext} mirror"));
        }
        for (pair, etype) in changes[1..].chunks(2).zip(types) {
            let cells = hexes(&pair[0]["result_handles"]);
            let copy = pair[1]["new_handle_hex"].as_str().expect("copy");
            assert_data(&doc, &cells[0], &placed(100., 1.), &format!("{ext} {etype} cell 0"));
            assert_data(&doc, &cells[1], &placed(800., 1.), &format!("{ext} {etype} cell 1"));
            assert_data(&doc, copy, &placed(800., 1.), &format!("{ext} {etype} copy"));
        }
    }
}

#[test]
fn offset_and_break_keep_the_data() {
    let dir = hermetic_tempdir();
    for ext in ["dxf", "dwg"] {
        let src = dir.path().join(format!("plan.{ext}"));
        let ids = drawing(&src, |_| note());
        let ops = json!([
            {"op": "offset", "handle_hex": ids[0], "distance": 10, "side": "left"},
            {"op": "offset", "handle_hex": ids[2], "distance": 10, "side": "left"},
            {"op": "offset", "handle_hex": ids[3], "distance": 10, "side": "inside"},
            {"op": "break", "handle_hex": ids[1], "at": [0, 400]},
            {"op": "break", "handle_hex": ids[2], "at": [2500, 0]}]);
        let out = dir.path().join(format!("edited.{ext}"));
        let changes = edited(&src, &ids[0], &ops, &out);
        let doc = read(&out);
        let mut count = 0;
        for change in &changes {
            for hex in hexes(&change["result_handles"]) {
                assert_data(&doc, &hex, &note(), &format!("{ext} {change}"));
                count += 1;
            }
        }
        assert_eq!(count, 3 + 2 * 2);
    }
}

#[test]
fn a_connector_starts_without_data() {
    let dir = hermetic_tempdir();
    for ext in ["dxf", "dwg"] {
        let src = dir.path().join(format!("plan.{ext}"));
        let ids = drawing(&src, |_| note());
        let lines = [&ids[0], &ids[1]];
        for op in [
            json!({"op": "fillet", "handles": lines, "radius": 100}),
            json!({"op": "chamfer", "handles": lines, "distance": 100}),
        ] {
            let kind = op["op"].as_str().unwrap();
            let out = dir.path().join(format!("{kind}.{ext}"));
            let changes = edited(&src, &ids[0], &json!([op]), &out);
            let doc = read(&out);
            let connector = changes[0]["new_handle_hex"].as_str().expect("connector");
            assert!(entity(&doc, connector).common().extended_data.is_empty(), "{ext} {op}");
            for line in lines {
                assert_data(&doc, line, &note(), &format!("{ext} {op}"));
            }
        }
    }
}

#[test]
fn links_and_positions_that_cannot_follow_are_refused() {
    let dir = hermetic_tempdir();
    let src = dir.path().join("linked.dwg");
    let ids = drawing(&src, |ids| vec![XDataValue::Handle(handle(&ids[3]))]);
    let out = dir.path().join("out.dwg");
    let axis = json!([[0, 0], [0, 1]]);
    for op in [
        json!({"op": "mirror", "handles": [ids[0]], "axis": axis}),
        json!({"op": "array", "handle_hex": ids[0], "rows": 1, "cols": 2, "spacing": [700, 0]}),
        json!({"op": "offset", "handle_hex": ids[0], "distance": 10, "side": "left"}),
        json!({"op": "break", "handle_hex": ids[0], "at": [400, 0]}),
    ] {
        let (ok, body) = edit(&src, &ids[0], &json!([op]), &out);
        assert!(!ok, "{body}");
        let message = body["message"].as_str().unwrap();
        assert!(message.contains(APP) && message.contains("1005"), "{body}");
        assert!(!out.exists());
    }
    // No second link is made when the line itself is mirrored.
    let op = json!([{"op": "mirror", "handles": [ids[0]], "axis": axis, "keep_source": false}]);
    edited(&src, &ids[0], &op, &out);
    let link = [XDataValue::Handle(handle(&ids[3]))];
    assert_data(&read(&out), &ids[0], &link, "mirrored in place");

    let src = dir.path().join("placed.dwg");
    let ids = drawing(&src, |_| placed(100., 1.));
    let out = dir.path().join("offset.dwg");
    let op = json!([{"op": "offset", "handle_hex": ids[0], "distance": 10, "side": "left"}]);
    let (ok, body) = edit(&src, &ids[0], &op, &out);
    assert!(!ok, "{body}");
    assert!(body["message"].as_str().unwrap().contains("1011"), "{body}");
    assert!(!out.exists());
}

/// The line of the issue. Every operation keeps the applications, and an array writes the same
/// values as `copy`.
#[test]
fn a_line_of_a_real_drawing_can_be_mirrored_arrayed_and_offset() {
    let dir = hermetic_tempdir();
    let src = dir.path().join("title-block.dwg");
    let fixture = "../../tests/fixtures/public_dwgs/xref_office/title-block.dwg";
    std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join(fixture), &src).unwrap();
    let id = "31B";
    let data = |doc: &CadDocument, hex: &str| entity(doc, hex).common().extended_data.clone();
    let source = data(&read(&src), id);
    assert!(!source.is_empty());

    let ops = json!([
        {"op": "copy", "handle_hex": id, "etype": "LINE", "delta": [700, 0]},
        {"op": "array", "handle_hex": id, "rows": 1, "cols": 2, "spacing": [700, 0]},
        {"op": "mirror", "handles": [id], "axis": [[0, 0], [0, 1]]},
        {"op": "offset", "handle_hex": id, "distance": 1, "side": "left"}]);
    let out = dir.path().join("edited.dwg");
    let changes = edited(&src, id, &ops, &out);
    let doc = read(&out);
    let copy = data(&doc, changes[0]["new_handle_hex"].as_str().expect("copy"));
    let cell = data(&doc, &hexes(&changes[1]["result_handles"])[1]);
    assert_eq!(cell.records(), copy.records());
    let names = |data: &acadrust::xdata::ExtendedData| -> Vec<String> {
        data.records().iter().map(|r| r.application_name.clone()).collect()
    };
    for change in &changes[1..] {
        for hex in hexes(&change["result_handles"]) {
            assert_eq!(names(&data(&doc, &hex)), names(&source), "{change}");
        }
    }
}
