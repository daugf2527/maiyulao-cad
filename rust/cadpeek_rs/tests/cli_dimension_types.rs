#![cfg(feature = "cli")]
//! Ordinate, arc length, jogged radius, jogged linear and center marks (#818).

use acadrust::entities::{Dimension, DimensionAligned, DimensionLinear, Entity, Line};
use acadrust::objects::DimensionOsnap;
use acadrust::tables::{AppId, BlockRecord};
use acadrust::xdata::{ExtendedDataRecord, XDataValue};
use acadrust::{CadDocument, DwgReader, DwgWriter, DxfReader, EntityType, Handle, Vector3};
use serde_json::{json, Value};
use std::f64::consts::{FRAC_PI_2, PI};
use std::path::Path;
use std::process::{Command, Output};

const JOG: &str = "ACAD_DSTYLE_DIMJAG_POSITION";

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
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "CLI {args:?} failed: {err}");
    serde_json::from_slice(&out.stdout).expect("CLI JSON")
}

fn read_native(path: &Path) -> CadDocument {
    if path.extension().unwrap() == "dwg" {
        DwgReader::from_file(path).unwrap().read().unwrap()
    } else {
        DxfReader::from_file(path).unwrap().read().unwrap()
    }
}

fn create(dir: &Path, name: &str, drawing: &Value) -> (std::path::PathBuf, Output) {
    let spec = dir.join(format!("{name}.json"));
    let out = dir.join(name);
    std::fs::write(&spec, drawing.to_string()).unwrap();
    let result = cli(&[
        "annotate",
        "--create",
        spec.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
        "--json",
    ]);
    (out, result)
}

fn style() -> Value {
    json!([{"name": "D", "text_height": 2.5, "arrow_size": 2.0, "decimals": 3}])
}

fn dim(mut spec: Value) -> Value {
    spec["type"] = json!("dimension");
    if spec.get("style").is_none() {
        spec["style"] = json!("D");
    }
    spec
}

/// One of each: the arc crosses 0 degrees, the second covers three quarters.
fn all_types() -> Vec<Value> {
    vec![
        dim(json!({"mode": "ordinate", "axis": "x", "datum": [10, 5], "from": [40, 20], "to": [40, 45]})),
        dim(json!({"mode": "ordinate", "axis": "y", "datum": [10, 5], "from": [40, 20], "to": [65, 26]})),
        dim(json!({"mode": "arc_length", "vertex": [150, 50], "from": [178.19077862357725, 39.73939570022993], "to": [178.19077862357725, 60.26060429977007], "offset": 8})),
        dim(json!({"mode": "arc_length", "vertex": [240, 50], "from": [260, 50], "to": [240, 30], "offset": 8})),
        dim(json!({"mode": "jogged_radius", "from": [320, -200], "to": [320, 80], "center_override": [350, 20], "jog_angle_deg": 45})),
        dim(json!({"mode": "linear", "axis": "x", "from": [0, 100], "to": [120, 100], "offset": 15, "jog_at": [95, 115], "text_override": "900"})),
        json!({"type": "center_mark", "center": [180, 115], "radius": 15, "size": -2}),
        json!({"type": "center_mark", "center": [230, 115], "size": 2.5}),
    ]
}

/// Length of an arc from -20 to 20 degrees of radius 30, and of three quarters of radius 20.
const ARC_ACROSS_ZERO: f64 = 30.0 * 40.0 * PI / 180.0;
const ARC_MAJOR: f64 = 20.0 * 3.0 * FRAC_PI_2;

fn dimensions(doc: &CadDocument) -> Vec<&Dimension> {
    doc.entities()
        .filter_map(|e| match e {
            EntityType::Dimension(d) => Some(d.as_ref()),
            _ => None,
        })
        .collect()
}

fn block<'a>(doc: &'a CadDocument, d: &Dimension) -> Vec<&'a EntityType> {
    let record = doc.block_records.get(&d.base().block_name).expect("*D block");
    record
        .entity_handles
        .iter()
        .map(|&h| doc.get_entity(h).expect("block entity"))
        .collect()
}

fn text(parts: &[&EntityType]) -> String {
    parts
        .iter()
        .find_map(|e| match e {
            EntityType::MText(t) => Some(t.value.clone()),
            _ => None,
        })
        .expect("dimension text")
}

fn count(parts: &[&EntityType], kind: &str) -> usize {
    parts
        .iter()
        .filter(|e| e.as_entity().entity_type() == kind)
        .count()
}

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-6
}

fn check_saved(path: &Path, other_lines: usize) {
    let doc = read_native(path);
    let dims = dimensions(&doc);
    let kinds: Vec<_> = dims.iter().map(|d| Entity::entity_type(*d)).collect();
    assert_eq!(
        kinds,
        [
            "DIMENSION_ORDINATE",
            "DIMENSION_ORDINATE",
            "ARC_DIMENSION",
            "ARC_DIMENSION",
            "LARGE_RADIAL_DIMENSION",
            "DIMENSION_LINEAR"
        ]
    );
    let expected = [30.0, 15.0, ARC_ACROSS_ZERO, ARC_MAJOR, 280.0, 120.0];
    for (d, value) in dims.iter().zip(expected) {
        assert!(near(d.measurement(), value), "{path:?} measurement {}", d.measurement());
        assert!(near(d.base().actual_measurement, value), "{path:?} stored {}", d.base().actual_measurement);
    }
    for class in ["ARC_DIMENSION", "LARGE_RADIAL_DIMENSION"] {
        assert!(doc.classes.get_by_name(class).is_some(), "{path:?} class {class}");
    }
    let parts: Vec<_> = dims.iter().map(|d| block(&doc, d)).collect();
    for (i, value) in [(0, "30"), (1, "15"), (2, "20.944"), (3, "94.248"), (4, "R280"), (5, "900")] {
        assert!(text(&parts[i]).contains(value), "{path:?} text {i}: {}", text(&parts[i]));
    }
    assert!(text(&parts[2]).contains("2312"), "arc symbol: {}", text(&parts[2]));
    assert_eq!(count(&parts[0], "LINE"), 3, "ordinate leader with dogleg");
    for i in [2, 3] {
        assert_eq!((count(&parts[i], "ARC"), count(&parts[i], "SOLID")), (1, 2));
    }
    assert_eq!((count(&parts[4], "LINE"), count(&parts[4], "SOLID")), (3, 1));
    let record = dims[5].base().common.extended_data.get_record(JOG).expect("jog XDATA");
    assert_eq!(record.values.len(), 4, "{path:?} {:?}", record.values);
    // Two extension lines, the zigzag of five pieces and at least one more piece.
    assert!(count(&parts[5], "LINE") >= 8, "{}", count(&parts[5], "LINE"));
    // DIMCENTER: 2 + 4 lines with center lines, 2 without, all plain Model lines.
    let marks = doc
        .entities()
        .filter(|e| matches!(e, EntityType::Line(l) if l.common.owner_handle == dims[0].base().common.owner_handle))
        .count();
    assert_eq!(marks, 8 + other_lines);
}

#[test]
fn new_types_save_and_reopen_in_dwg_and_dxf_and_r2007() {
    let dir = tempfile::tempdir().unwrap();
    for (name, version) in [
        ("a.dwg", None),
        ("a.dxf", None),
        ("old.dwg", Some("R2007")),
        ("old.dxf", Some("R2007")),
    ] {
        let mut drawing = json!({"units": "mm", "dimension_styles": style(), "entities": all_types()});
        if let Some(v) = version {
            drawing["version"] = json!(v);
        }
        let (out, result) = create(dir.path(), name, &drawing);
        assert!(result.status.success(), "{name}: {}", String::from_utf8_lossy(&result.stderr));
        check_saved(&out, 0);
    }
}

#[test]
fn readers_report_the_right_values_and_no_mismatch() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["r.dxf", "r.dwg"] {
        let mut entities = all_types();
        entities[5].as_object_mut().unwrap().remove("text_override");
        let drawing = json!({"units": "mm", "dimension_styles": style(), "entities": entities});
        let (out, result) = create(dir.path(), name, &drawing);
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        let path = out.to_str().unwrap();
        let query = run_json(&["query", path, "--type", "DIMENSION", "--json"]).to_string();
        for part in ["\"30\"", "\"15\"", "⌒ 94.248", "⌒ 20.944", "R280", "\"120\""] {
            assert!(query.contains(part), "{name}: {part} missing in {query}");
        }
        let audit = run_json(&["audit", path, "--json"]);
        assert_eq!(audit["total_dims"], 6, "{name}: {audit}");
        assert_eq!(audit["dim_anomalies"], json!([]), "{name}");
    }
}

#[test]
fn bad_requests_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let ordinate = json!({"mode": "ordinate", "axis": "x", "from": [1, 1], "to": [1, 9]});
    let arc = json!({"mode": "arc_length", "vertex": [0, 0], "from": [10, 0], "to": [0, 10], "offset": 3});
    let jogged = json!({"mode": "jogged_radius", "from": [0, -90], "to": [0, 10], "center_override": [8, -20]});
    let linear = json!({"mode": "linear", "axis": "x", "from": [0, 0], "to": [100, 0], "offset": 10});
    let with = |base: &Value, key: &str, value: Value| {
        let mut v = base.clone();
        v[key] = value;
        dim(v)
    };
    let cases = [
        (with(&ordinate, "to", json!([1, 1])), "coincident"),
        (with(&ordinate, "to", json!([9, 1])), "ordinate leader"),
        (with(&ordinate, "axis", Value::Null), "requires axis"),
        (with(&ordinate, "offset", json!(4)), "offset is not supported"),
        (with(&ordinate, "datum", json!(["NaN", 0])), "invalid type"),
        (with(&ordinate, "style", json!("Nope")), "missing dimension style"),
        (with(&ordinate, "datum", json!(["inf", 0])), "invalid type"),
        (with(&arc, "from", json!([1e308, 0])), "positive radius"),
        (with(&arc, "from", json!([0, 0])), "positive radius"),
        (with(&arc, "to", json!([20, 0])), "coincident"),
        (with(&arc, "offset", json!(0)), "nonzero offset"),
        (with(&arc, "offset", json!(-12)), "past the arc center"),
        (with(&arc, "vertex", Value::Null), "requires vertex"),
        (with(&arc, "style", json!("Nope")), "missing dimension style"),
        (with(&jogged, "from", json!([0, 10])), "positive radius"),
        (with(&jogged, "center_override", Value::Null), "requires center_override"),
        (with(&jogged, "center_override", json!([0, -20])), "off the radius line"),
        (with(&jogged, "jog_angle_deg", json!(4.9)), "between 5 and 90"),
        (with(&jogged, "jog_angle_deg", json!(90.1)), "between 5 and 90"),
        (with(&jogged, "jog_angle_deg", json!(5)), "does not fit"),
        (with(&jogged, "jog_at", json!([0, 50])), "does not fit"),
        (with(&linear, "jog_at", json!([300, 10])), "on the dimension line"),
        (with(&linear, "jog_at", json!([50, 10])), "on the dimension line"),
        (with(&linear, "datum", json!([0, 0])), "not supported"),
        (with(&linear, "jog_angle_deg", json!(45)), "not supported"),
        (json!({"type": "center_mark", "center": [0, 0], "radius": 0, "size": 1}), "radius must be positive"),
        (json!({"type": "center_mark", "center": [0, 0], "radius": -5, "size": -1}), "radius must be positive"),
        (json!({"type": "center_mark", "center": [0, 0], "size": -1}), "need the radius"),
        (json!({"type": "center_mark", "center": [0, 0], "size": 0}), "size is 0"),
        (json!({"type": "center_mark", "center": [0, 0], "style": "Nope"}), "missing dimension style"),
    ];
    for (i, (entity, message)) in cases.into_iter().enumerate() {
        let drawing = json!({"units": "mm", "dimension_styles": style(), "entities": [entity]});
        let (out, result) = create(dir.path(), &format!("bad{i}.dxf"), &drawing);
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success(), "case {i} must fail");
        assert!(stderr.contains(message), "case {i}: expected {message:?} in {stderr}");
        assert!(!out.exists());
    }
}

#[test]
fn a_center_mark_takes_circle_or_arc_and_works_in_blocks() {
    let dir = tempfile::tempdir().unwrap();
    let drawing = json!({"units": "mm", "entities": [
        {"type": "circle", "id": "C", "center": [5, 5], "radius": 10},
        {"type": "center_mark", "of": "C", "size": -1},
        {"type": "arc", "id": "A", "center": [50, 5], "radius": 10, "start_deg": 0, "end_deg": 90},
        {"type": "center_mark", "of": "A", "size": 1}
    ], "blocks": [{"name": "B", "entities": [{"type": "center_mark", "center": [0, 0], "size": 1}]}]});
    let (out, result) = create(dir.path(), "c.dwg", &drawing);
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    let doc = read_native(&out);
    let ends: Vec<_> = doc.entities().filter_map(|e| match e {
        EntityType::Line(l) => Some((l.end.x, l.end.y)),
        _ => None,
    }).collect();
    // 6 lines for C, 2 for A, 2 in the block; C's right center line ends 1 past the circle.
    assert_eq!(ends.len(), 10, "{ends:?}");
    assert!(ends.contains(&(16.0, 5.0)), "{ends:?}");
}

fn line_ends(doc: &CadDocument) -> Vec<[f64; 4]> {
    doc.entities()
        .filter_map(|e| match e {
            EntityType::Line(l) => Some([l.start.x, l.start.y, l.end.x, l.end.y]),
            _ => None,
        })
        .collect()
}

#[test]
fn a_center_mark_id_names_every_line_for_edits() {
    let dir = tempfile::tempdir().unwrap();
    let marks = json!([
        {"type": "center_mark", "id": "M", "center": [0, 0], "radius": 10, "size": -1},
        {"type": "center_mark", "id": "K", "center": [50, 0], "size": 1}
    ]);
    // M.0 is one line of M; K stands for both lines of K.
    let drawing = json!({"units": "mm", "entities": marks, "operations": [
        {"op": "delete", "ref": "M.0", "etype": "LINE"},
        {"op": "move", "ref": "K", "etype": "LINE", "delta": [0, 5]}
    ]});
    let (out, result) = create(dir.path(), "m.dxf", &drawing);
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    let got = line_ends(&read_native(&out));
    assert_eq!(got.len(), 7, "{got:?}");
    assert!(!got.contains(&[-1.0, 0.0, 1.0, 0.0]), "{got:?}");
    assert!(got.contains(&[49.0, 5.0, 51.0, 5.0]) && got.contains(&[50.0, 4.0, 50.0, 6.0]), "{got:?}");

    // One target cannot be a whole center mark, and there is no line past the last.
    for (i, (extra, message)) in [
        (json!({"type": "center_mark", "of": "M", "size": 1}), "M names 6 objects; use M.0 to M.5"),
        (json!({"type": "line", "from": {"snap": "endpoint", "of": "K"}, "to": [9, 9]}), "K names 2 objects"),
        (json!({"type": "line", "from": {"snap": "endpoint", "of": "K.2"}, "to": [9, 9]}), "unknown or forward reference K.2"),
        (json!({"type": "line", "id": "M.1", "from": [0, 0], "to": [9, 9]}), "duplicate id M.1"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut entities = marks.as_array().unwrap().clone();
        entities.push(extra);
        let (out, result) = create(dir.path(), &format!("bad{i}.dxf"), &json!({"units": "mm", "entities": entities}));
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success(), "case {i} must fail");
        assert!(stderr.contains(message), "case {i}: expected {message:?} in {stderr}");
        assert!(!out.exists());
    }

    // By edit: the receipt gives every line and its name, and the group deletes them all.
    for ext in ["dxf", "dwg"] {
        let base = json!({"units": "mm", "entities": [{"type": "line", "from": [0, 0], "to": [1, 1]}]});
        let (src, result) = create(dir.path(), &format!("base.{ext}"), &base);
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        let add = json!({"op": "add", "id": "M", "type": "center_mark", "center": [0, 0], "radius": 10, "size": -1});
        let (added, result) = edit(&src, json!([add]), &format!("added.{ext}"));
        assert!(result.status.success(), "{ext}: {}", String::from_utf8_lossy(&result.stderr));
        let v: Value = serde_json::from_slice(&result.stdout).expect("edit JSON");
        let receipt = &v["changes"][0];
        let handles: Vec<&str> = receipt["handles"].as_array().expect("handles").iter().filter_map(Value::as_str).collect();
        assert_eq!(handles.len(), 6, "{ext}: {receipt}");
        assert_eq!(receipt["handle_hex"], handles[0], "{ext}: {receipt}");
        assert_eq!(receipt["ids"], json!(["M.0", "M.1", "M.2", "M.3", "M.4", "M.5"]), "{ext}: {receipt}");
        let doc = read_native(&added);
        for h in &handles {
            let h = acadrust::Handle::new(u64::from_str_radix(h, 16).unwrap());
            assert!(matches!(doc.get_entity(h), Some(EntityType::Line(_))), "{ext}: {h:?}");
        }
        let delete = json!({"op": "delete", "ref": "M", "etype": "LINE"});
        let (gone, result) = edit(&src, json!([add, delete]), &format!("gone.{ext}"));
        assert!(result.status.success(), "{ext}: {}", String::from_utf8_lossy(&result.stderr));
        assert_eq!(line_ends(&read_native(&gone)), [[0.0, 0.0, 1.0, 1.0]], "{ext}");
    }
}

#[test]
fn continue_and_baseline_from_use_input_index_after_center_mark() {
    let dir = tempfile::tempdir().unwrap();
    let linear_dims = |path: &Path| -> Vec<(f64, f64, f64)> {
        let doc = read_native(path);
        doc.entities()
            .filter_map(|e| match e {
                EntityType::Dimension(dim) => match dim.as_ref() {
                    acadrust::entities::Dimension::Linear(d) => {
                        Some((d.first_point.x, d.second_point.x, d.definition_point.y))
                    }
                    _ => None,
                },
                _ => None,
            })
            .collect()
    };
    let receipt_indices = |out: &Output| -> Vec<u64> {
        let v: Value = serde_json::from_slice(&out.stdout).expect("create JSON");
        v["entities"]
            .as_array()
            .expect("entities array")
            .iter()
            .map(|row| row["index"].as_u64().expect("entity index"))
            .collect()
    };
    for (name, size, mark_lines, third_op, expected_third) in [
        (
            "cont_pos",
            1.0,
            2,
            json!({"op": "add", "type": "dimension", "continue_from": 2, "to": [500, 0]}),
            (400.0, 500.0, 30.0),
        ),
        (
            "cont_neg",
            -1.0,
            6,
            json!({"op": "add", "type": "dimension", "continue_from": 2, "to": [500, 0]}),
            (400.0, 500.0, 30.0),
        ),
        (
            "base_pos",
            1.0,
            2,
            json!({"op": "add", "type": "dimension", "baseline_from": 2, "to": [500, 0], "offset": 60}),
            (300.0, 500.0, 60.0),
        ),
    ] {
        let spec = json!({
            "units": "mm",
            "entities": [{"type": "center_mark", "center": [0, 0], "radius": 10, "size": size}],
            "operations": [
                {"op": "add", "type": "dimension", "axis": "x", "from": [0, 0], "to": [100, 0], "offset": 20},
                {"op": "add", "type": "dimension", "axis": "x", "from": [300, 0], "to": [400, 0], "offset": 30},
                third_op,
            ],
        });
        let (out, result) = create(dir.path(), &format!("{name}.dxf"), &spec);
        assert!(
            result.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let mut expected_indices = vec![0; mark_lines];
        expected_indices.extend([1, 2, 3]);
        assert_eq!(receipt_indices(&result), expected_indices, "{name}");
        assert_eq!(
            linear_dims(&out),
            vec![(0.0, 100.0, 20.0), (300.0, 400.0, 30.0), expected_third],
            "{name}"
        );
    }
    let bad = json!({
        "units": "mm",
        "entities": [{"type": "center_mark", "center": [0, 0], "radius": 10, "size": 1}],
        "operations": [
            {"op": "add", "type": "dimension", "axis": "x", "from": [0, 0], "to": [100, 0], "offset": 20},
            {"op": "add", "type": "dimension", "continue_from": 0, "to": [500, 0]},
        ],
    });
    let (bad_out, bad_res) = create(dir.path(), "bad_ref.dxf", &bad);
    let stderr = String::from_utf8_lossy(&bad_res.stderr);
    assert!(!bad_res.status.success(), "referencing center_mark index 0 must fail");
    assert!(stderr.contains("no preceding dimension to continue"), "{stderr}");
    assert!(!bad_out.exists());
}

fn edit(src: &Path, operations: Value, out: &str) -> (std::path::PathBuf, Output) {
    let src_str = src.to_str().unwrap();
    let query = run_json(&["query", src_str, "--limit", "1", "--json"]);
    let request = json!({"snapshot_version": query["snapshot_version"], "operations": operations});
    let spec = src.with_extension("edit.json");
    std::fs::write(&spec, request.to_string()).unwrap();
    let out = src.with_file_name(out);
    let result = cli(&["annotate", src_str, "--edit", spec.to_str().unwrap(), "-o", out.to_str().unwrap(), "--json"]);
    (out, result)
}

#[test]
fn edit_adds_the_types_and_a_jogged_line_follows_its_offset() {
    for ext in ["dxf", "dwg"] {
        let dir = tempfile::tempdir().unwrap();
        let drawing = json!({"units": "mm", "dimension_styles": style(), "entities": [{"type": "line", "from": [0, 0], "to": [1, 1]}]});
        let (src, result) = create(dir.path(), &format!("base.{ext}"), &drawing);
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        let adds: Vec<Value> = all_types().into_iter().map(|mut v| { v["op"] = json!("add"); v }).collect();
        let (added, result) = edit(&src, json!(adds), &format!("added.{ext}"));
        assert!(result.status.success(), "{ext}: {}", String::from_utf8_lossy(&result.stderr));

        check_saved(&added, 1);

        let doc = read_native(&added);
        let handles: Vec<String> = dimensions(&doc).iter().map(|d| format!("{:X}", d.base().common.handle.value())).collect();
        // As with radius and diameter, only the linear dimension regenerates.
        let (_, result) = edit(&added, json!([{"op": "set", "handle_hex": handles[0], "text_override": "A"}]), &format!("no.{ext}"));
        assert!(!result.status.success(), "{ext}: ordinate label edit");
        let changes = json!([{"op": "set", "handle_hex": handles[5], "offset": 30}]);
        let (moved, result) = edit(&added, changes, &format!("moved.{ext}"));
        assert!(result.status.success(), "{ext}: {}", String::from_utf8_lossy(&result.stderr));
        let after = read_native(&moved);
        assert!(near(dimensions(&after)[5].measurement(), 120.0));
        assert_eq!(dimensions(&after)[5].definition_point().y, 130.0);
        let record = dimensions(&after)[5].base().common.extended_data.get_record(JOG).expect("jog kept");
        let at = record.values.iter().find_map(|v| match v {
            acadrust::xdata::XDataValue::Point3D(p) => Some(*p),
            _ => None,
        });
        assert_eq!(at.map(|p| p.y), Some(130.0), "the jog follows the dimension line");
        let jog = dimensions(&after)[5].base().common.extended_data.get_record(JOG).expect("jog kept").values.clone();
        assert!(format!("{jog:?}").contains("130"), "jog follows the dimension line: {jog:?}");
    }
}

fn jog_of(doc: &CadDocument, id: Handle) -> (Vector3, Vec<XDataValue>) {
    let Some(EntityType::Dimension(d)) = doc.get_entity(id) else {
        panic!("missing dimension {id}")
    };
    let values = d.base().common.extended_data.get_record(JOG).expect("jog XDATA").values.clone();
    let at = values
        .iter()
        .find_map(|v| match v {
            XDataValue::Point3D(p) => Some(*p),
            _ => None,
        })
        .expect("jog point");
    (at, values)
}

/// Put a jog on a dimension as AutoCAD stores it: a plain 1010 point.
fn put_jog(doc: &mut CadDocument, id: Handle, at: Vector3) {
    if !doc.app_ids.contains(JOG) {
        let mut app = AppId::new(JOG);
        app.handle = doc.allocate_handle();
        doc.app_ids.add(app).unwrap();
    }
    let mut record = ExtendedDataRecord::new(JOG);
    for value in [
        XDataValue::Integer16(387),
        XDataValue::Integer16(3),
        XDataValue::Integer16(389),
        XDataValue::Point3D(at),
    ] {
        record.add_value(value);
    }
    doc.get_entity_mut(id).unwrap().common_mut().extended_data.add_record(record);
}

fn move_line(line: Handle, delta: [f64; 2]) -> Value {
    json!({"op": "move", "handle_hex": format!("{:X}", line.value()), "etype": "LINE", "delta": delta})
}

#[test]
fn a_jogged_dimension_is_never_moved_copied_rotated_or_scaled_without_its_jog() {
    // Only a DIMASSOC component moves a dimension directly; a free one refuses
    // every transform instead of saving a stale jog.
    for ext in ["dxf", "dwg"] {
        let dir = tempfile::tempdir().unwrap();
        let drawing = json!({"units": "mm", "dimension_styles": style(), "entities": [all_types()[5].clone()]});
        let (src, result) = create(dir.path(), &format!("jog.{ext}"), &drawing);
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        let doc = read_native(&src);
        let id = dimensions(&doc)[0].base().common.handle;
        let hex = format!("{:X}", id.value());
        let before = jog_of(&doc, id);
        for (i, op) in [
            json!({"op": "move", "delta": [10, 20]}),
            json!({"op": "copy", "delta": [0, 50]}),
            json!({"op": "rotate", "center": [0, 0], "angle_deg": 90}),
            json!({"op": "scale", "center": [0, 0], "factor": 2}),
            json!({"op": "move", "delta": [1e300, 0]}),
        ]
        .into_iter()
        .enumerate()
        {
            let mut op = op;
            op["handle_hex"] = json!(hex);
            op["etype"] = json!("DIMENSION_LINEAR");
            let (out, result) = edit(&src, json!([op]), &format!("t{i}.{ext}"));
            let stderr = String::from_utf8_lossy(&result.stderr);
            assert!(!result.status.success(), "{ext} case {i} must be refused");
            assert!(stderr.contains("unsupported XY entity"), "{ext} case {i}: {stderr}");
            assert!(!out.exists(), "{ext} case {i}");
        }
        assert_eq!(jog_of(&read_native(&src), id), before);
    }
}

/// An aligned or a horizontal linear dimension tied to both ends of one line,
/// with a jog on its bar.
fn associated_jog(linear: bool) -> (CadDocument, Handle, Handle, Vector3) {
    let mut doc = CadDocument::new();
    let (a, b) = (Vector3::ZERO, Vector3::new(100., 0., 0.));
    let line = doc.add_entity(EntityType::Line(Line::from_points(a, b))).unwrap();
    let (dim, bar) = if linear {
        let mut dim = DimensionLinear::horizontal(a, b);
        dim.set_offset(10.);
        dim.base.definition_point = dim.definition_point;
        let bar = dim.definition_point;
        (Dimension::Linear(dim), bar)
    } else {
        let mut dim = DimensionAligned::new(a, b);
        dim.set_offset(10.);
        dim.base.definition_point = dim.definition_point;
        let bar = dim.definition_point;
        (Dimension::Aligned(dim), bar)
    };
    let id = doc.add_entity(EntityType::Dimension(Box::new(dim))).unwrap();
    doc.build_dimension_block(id).unwrap();
    doc.associate_dimension_point(id, 0, line, DimensionOsnap::Start).unwrap();
    doc.associate_dimension_point(id, 1, line, DimensionOsnap::End).unwrap();
    let at = Vector3::new(30., bar.y, 0.);
    put_jog(&mut doc, id, at);
    (doc, line, id, at)
}

#[test]
fn an_associative_jog_follows_every_rigid_move_of_its_line() {
    // Aligned and linear dimensions find their bar differently; both carry the jog.
    for linear in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (doc, line, id, start) = associated_jog(linear);
        let mut src = dir.path().join(format!("source{linear}.dwg"));
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let (first, record) = jog_of(&read_native(&src), id);
        assert_eq!(first, start);
        // Twice: the second edit starts from the jog the first one saved.
        for (i, delta) in [[3., 4.], [-1e3, 2.5e3]].into_iter().enumerate() {
            let (out, result) = edit(&src, json!([move_line(line, delta)]), &format!("{linear}{i}.dwg"));
            assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
            let receipt: Value = serde_json::from_slice(&result.stdout).unwrap();
            assert_eq!(receipt["associations_updated"], true);
            let before = read_native(&src);
            let after = read_native(&out);
            let (was, _) = jog_of(&before, id);
            let (at, values) = jog_of(&after, id);
            assert!(near(at.x, was.x + delta[0]) && near(at.y, was.y + delta[1]) && at.z == 0., "{i}: {was:?} -> {at:?}");
            // The record keeps AutoCAD's form: the same labels, the place still a 1010 point.
            assert_eq!(values.len(), record.len());
            assert_eq!(values[..3], record[..3]);
            let Some(EntityType::Dimension(d)) = after.get_entity(id) else { panic!() };
            assert!(near(at.y, d.definition_point().y), "{i}: the jog stays on the bar");
            src = out;
        }
        let (end, _) = jog_of(&read_native(&src), id);
        assert!(near(end.x, start.x + 3. - 1e3) && near(end.y, start.y + 4. + 2.5e3), "{linear}");
    }
}

/// A horizontal dimension whose second witness is tied to a line, so moving
/// the line stretches it.
fn stretched_dimension(jog: bool) -> (CadDocument, Handle, Handle) {
    let mut doc = CadDocument::new();
    let mut arrow = BlockRecord::new("_ArchTick");
    arrow.handle = doc.allocate_handle();
    arrow.block_entity_handle = doc.allocate_handle();
    arrow.block_end_handle = doc.allocate_handle();
    let style = doc.dim_styles.get_mut("Standard").unwrap();
    style.dimblk = arrow.handle;
    style.dimblk_name = arrow.name.clone();
    style.dimtad = 1;
    style.dimscale = 1.;
    style.dimtxt = 2.5;
    style.dimgap = 0.5;
    style.dimdec = 0;
    style.dimlunit = 2;
    style.dimtxsty = "Standard".into();
    doc.block_records.add(arrow).unwrap();
    let line = doc
        .add_entity(EntityType::Line(Line::from_coords(100., 0., 0., 100., 20., 0.)))
        .unwrap();
    let mut dim = DimensionLinear::horizontal(Vector3::ZERO, Vector3::new(100., 0., 0.));
    dim.set_offset(10.);
    dim.base.definition_point = dim.definition_point;
    dim.base.actual_measurement = 100.;
    let bar = dim.definition_point;
    let h = doc.add_entity(EntityType::Dimension(Box::new(Dimension::Linear(dim)))).unwrap();
    doc.build_dimension_block(h).unwrap();
    doc.associate_dimension_point(h, 1, line, DimensionOsnap::Start).unwrap();
    if jog {
        put_jog(&mut doc, h, Vector3::new(30., bar.y, 0.));
    }
    (doc, line, h)
}

#[test]
fn a_jogged_dimension_refuses_a_stretch_it_cannot_redraw() {
    let dir = tempfile::tempdir().unwrap();
    for jog in [false, true] {
        let (doc, line, id) = stretched_dimension(jog);
        let src = dir.path().join(format!("stretch{jog}.dwg"));
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let mut strict = move_line(line, [-56., 0.]);
        strict["on_association"] = json!("reject");
        let (out, result) = edit(&src, json!([strict]), &format!("strict{jog}.dwg"));
        let stderr = String::from_utf8_lossy(&result.stderr);
        if jog {
            assert!(!result.status.success(), "a stretch would drop the zigzag");
            assert!(stderr.contains("a jogged dimension follows only a rigid move"), "{stderr}");
            assert!(!out.exists());
        } else {
            // The same stretch without a jog still follows: the refusal is the jog's alone.
            assert!(result.status.success(), "{stderr}");
        }
        // Without `reject`, a dimension that cannot follow is detached, and says so. It keeps
        // its place and its jog.
        let (out, result) = edit(&src, json!([move_line(line, [-56., 0.])]), &format!("out{jog}.dwg"));
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        let receipt: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(receipt["associations_updated"], !jog, "{receipt}");
        assert_eq!(receipt["degraded"] == true, jog, "{receipt}");
        if jog {
            assert_eq!(receipt["degraded_reasons"], json!(["association_detached_fallback(1)"]));
            let (before, after) = (read_native(&src), read_native(&out));
            assert_eq!(jog_of(&after, id), jog_of(&before, id));
            let place = |doc: &CadDocument| match doc.get_entity(id) {
                Some(EntityType::Dimension(d)) => (d.definition_point(), d.measurement()),
                _ => panic!("missing dimension"),
            };
            assert_eq!(place(&after), place(&before));
        }
    }
}

#[cfg(feature = "agent-compiler")]
#[test]
fn the_js_engine_draws_and_edits_every_type() {
    use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
    let ws = tempfile::tempdir().unwrap();
    std::fs::create_dir(ws.path().join(".git")).unwrap();
    let script = r#"
const d = new cad.Drawing({ units: "mm" });
d.dimStyle("D", { text_height: 2.5, decimals: 3 });
const arc = d.addArc(0, 0, 10, 0, 270);
d.ordinateDim([40, 20], [40, 45], { axis: "x", datum: [10, 5], style: "D" });
d.arcLengthDim(arc, { offset: 4, style: "D" });
d.arcLengthDim([100, 0], [110, 0], [100, 10], { offset: 4, style: "D" });
d.joggedRadiusDim([200, -90], [200, 10], { center_override: [208, -20], style: "D" });
d.linearDim([0, 100], [120, 100], { offset: 15, jog_at: [95, 115], style: "D" });
d.alignedDim([0, 140], [120, 140], { offset: 15, jog_at: [95, 155], style: "D" });
d.centerMark(arc, { size: 1 });
// The ref of a center mark names its lines; part(n) is line n, here the lower center line.
const cm = d.add({ type: "center_mark", center: [400, 0], radius: 10, size: -1 });
d.line(cm.part(5).end(), [400, -30]);
d.save("js.dwg");
const tx = cad.open("js.dwg").beginEdit();
tx.ordinateDim([60, 20], [80, 20], { axis: "y", style: "D" });
tx.centerMark([300, 0], { size: 2 });
tx.commit("js2.dwg");
for (const bad of [
  () => new cad.Drawing().arcLengthDim([0, 0], [10, 0], [0, 10], { offset: NaN }).save("n1.dxf"),
  () => new cad.Drawing().joggedRadiusDim([0, 0], [10, 0], { center_override: [5, 3], jog_angle_deg: Infinity }).save("n2.dxf"),
  () => new cad.Drawing().ordinateDim([0, 0], [0, 9], { axis: "x", datum: [NaN, 0] }).save("n3.dxf"),
  () => new cad.Drawing().centerMark([0, 0], { size: NaN, radius: -1 }).save("n4.dxf"),
  // Two lines cannot be one snap target, and a part index is a whole number.
  () => { const x = new cad.Drawing(); const m = x.add({ type: "center_mark", center: [0, 0], size: 1 }); x.line(m.end(), [5, 5]); x.save("n5.dxf"); },
  () => new cad.Drawing().add({ type: "center_mark", center: [0, 0], size: 1 }).part(-1),
  () => new cad.Drawing().add({ type: "center_mark", center: [0, 0], size: 1 }).part(1.5),
]) {
  let failed = false;
  try { bad(); } catch (e) { failed = true; }
  if (!failed) throw new Error("accepted " + bad);
}
return cad.open("js2.dwg").dimensions().map((x) => [x.is_overridden, Math.round(x.numeric_text * 1000) / 1000]);
"#;
    let opts = CompilerEvalOpts {
        workspace: Some(ws.path().to_path_buf()),
        filename: "types.js".to_owned(),
        ..CompilerEvalOpts::default()
    };
    let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("script failed: {e}"));
    let rows = out["result"].as_array().expect("rows");
    assert_eq!(rows.len(), 7, "{rows:?}");
    assert!(rows.iter().all(|r| r[0] == false), "{rows:?}");
    let mut values: Vec<f64> = rows.iter().filter_map(|r| r[1].as_f64()).collect();
    values.sort_by(f64::total_cmp);
    assert_eq!(values, [15.708, 20.0, 30.0, 47.124, 100.0, 120.0, 120.0]);
}

/// A drawing of `version` that holds one line, written without this crate.
fn old_drawing(dir: &Path, ext: &str, version: acadrust::DxfVersion) -> std::path::PathBuf {
    let mut doc = CadDocument::new();
    doc.version = version;
    let line = Line::from_points(Vector3::ZERO, Vector3::new(1.0, 1.0, 0.0));
    doc.add_entity(EntityType::Line(line)).unwrap();
    let src = dir.join(format!("old.{ext}"));
    if ext == "dwg" {
        DwgWriter::write_to_file(&src, &doc).unwrap();
    } else {
        acadrust::DxfWriter::new(&doc).write_to_file(&src).unwrap();
    }
    src
}

fn additions() -> Vec<Value> {
    all_types()
        .into_iter()
        .map(|mut v| {
            v["op"] = json!("add");
            v.as_object_mut().unwrap().remove("style");
            v
        })
        .collect()
}

/// ARC_DIMENSION and LARGE_RADIAL_DIMENSION are new in AutoCAD 2004 (AC1018).
#[test]
fn an_r2000_drawing_refuses_arc_length_and_jogged_radius() {
    for ext in ["dxf", "dwg"] {
        let dir = tempfile::tempdir().unwrap();
        let src = old_drawing(dir.path(), ext, acadrust::DxfVersion::AC1015);
        for (n, at) in [(0, 2), (1, 4)] {
            let (out, result) = edit(&src, json!([additions()[at]]), &format!("no{n}.{ext}"));
            let said = String::from_utf8_lossy(&result.stderr);
            assert!(!result.status.success(), "{ext} {at}: accepted");
            assert!(said.contains("requires AC1018"), "{ext} {at}: {said}");
            assert!(!out.exists(), "{ext} {at}");
        }
        let rest: Vec<Value> = [0, 1, 5, 6, 7].map(|at| additions()[at].clone()).into();
        let (out, result) = edit(&src, json!(rest), &format!("out.{ext}"));
        assert!(result.status.success(), "{ext}: {}", String::from_utf8_lossy(&result.stderr));
        let saved = read_native(&out);
        assert_eq!(saved.version, acadrust::DxfVersion::AC1015, "{ext}");
        assert_eq!(dimensions(&saved).len(), 3, "{ext}");
    }
}

#[test]
fn an_r2004_drawing_takes_the_types_by_edit_with_their_classes() {
    for ext in ["dxf", "dwg"] {
        let dir = tempfile::tempdir().unwrap();
        let src = old_drawing(dir.path(), ext, acadrust::DxfVersion::AC1018);
        let (out, result) = edit(&src, json!(additions()), &format!("out.{ext}"));
        assert!(result.status.success(), "{ext}: {}", String::from_utf8_lossy(&result.stderr));
        let saved = read_native(&out);
        assert_eq!(saved.version, acadrust::DxfVersion::AC1018, "{ext}");
        let values: Vec<f64> = dimensions(&saved).iter().map(|d| d.measurement()).collect();
        let expected = [30.0, 15.0, ARC_ACROSS_ZERO, ARC_MAJOR, 280.0, 120.0];
        assert!(values.iter().zip(expected).all(|(a, b)| near(*a, b)), "{ext}: {values:?}");
        assert_eq!(values.len(), 6);
        assert!(saved.classes.get_by_name("ARC_DIMENSION").is_some(), "{ext}");
        assert!(saved.classes.get_by_name("LARGE_RADIAL_DIMENSION").is_some(), "{ext}");
    }
}

#[test]
fn arc_sources_tick_arrows_scale_and_blank_text() {
    let dir = tempfile::tempdir().unwrap();
    let drawing = json!({"units": "mm",
        "dimension_styles": [{"name": "T", "text_height": 2.5, "arrow_size": 2,
            "arrow_type": "architectural_tick", "scale": 2, "decimals": 1}],
        "entities": [
            // A clockwise bulge: the arc of the quarter from (10, 0) to (0, 10) about the origin.
            {"type": "polyline", "id": "P", "points": [[0, 10], [10, 0]], "bulges": [-0.41421356237309503, 0]},
            {"type": "dimension", "mode": "arc_length", "of": "P", "offset": 4, "style": "T"},
            {"type": "circle", "id": "C", "center": [100, 0], "radius": 50},
            {"type": "dimension", "mode": "jogged_radius", "of": "C", "parameter": 0.25,
                "center_override": [110, 20], "style": "T"},
            {"type": "dimension", "mode": "ordinate", "axis": "y", "from": [5, 40], "to": [25, 40],
                "text_override": " ", "style": "T"}
        ]});
    let (out, result) = create(dir.path(), "s.dwg", &drawing);
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    let doc = read_native(&out);
    let dims = dimensions(&doc);
    assert!(near(dims[0].measurement(), 5.0 * PI), "{}", dims[0].measurement());
    assert!(near(dims[1].measurement(), 50.0));
    let (arc, jogged, blank) = (block(&doc, dims[0]), block(&doc, dims[1]), block(&doc, dims[2]));
    assert!(text(&arc).contains("15.7"), "{}", text(&arc));
    assert_eq!(count(&arc, "SOLID"), 0, "ticks, not arrowheads");
    assert_eq!(count(&arc, "LINE"), 4);
    assert_eq!(count(&jogged, "SOLID"), 0);
    let heights: Vec<f64> = jogged.iter().filter_map(|e| match e {
        EntityType::MText(t) => Some(t.height),
        _ => None,
    }).collect();
    assert_eq!(heights, [5.0], "DIMTXT times DIMSCALE");
    assert_eq!(blank.len(), count(&blank, "LINE"), "a blank override draws no text");
}

/// The angle of the `ACAD` `DSTYLE` override of code 50, as AutoCAD stores DIMJOGANG.
fn jog_override(d: &Dimension) -> Option<f64> {
    let values = &d.base().common.extended_data.get_record("ACAD")?.values;
    values.windows(2).find_map(|w| match (&w[0], &w[1]) {
        (XDataValue::Integer16(50), XDataValue::Real(a)) => Some(*a),
        _ => None,
    })
}

fn lines(parts: &[&EntityType]) -> Vec<[(f64, f64); 2]> {
    parts
        .iter()
        .filter_map(|e| match e {
            EntityType::Line(l) => Some([(l.start.x, l.start.y), (l.end.x, l.end.y)]),
            _ => None,
        })
        .collect()
}

#[test]
fn the_jog_angle_is_a_dimension_style_override() {
    let dir = tempfile::tempdir().unwrap();
    let base = json!({"mode": "jogged_radius", "from": [0, -90], "to": [0, 10], "center_override": [8, -20]});
    let mut steep = base.clone();
    steep["jog_angle_deg"] = json!(30);
    for name in ["j.dxf", "j.dwg"] {
        let drawing = json!({"units": "mm", "dimension_styles": style(),
            "entities": [dim(steep.clone()), dim(base.clone())]});
        let (out, result) = create(dir.path(), name, &drawing);
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        let doc = read_native(&out);
        let dims = dimensions(&doc);
        assert!(near(jog_override(dims[0]).expect("override"), PI / 6.0), "{name}");
        assert_eq!(jog_override(dims[1]), None, "{name}: the style already has 45 degrees");
        for (d, degrees) in dims.iter().zip([30.0_f64, 45.0]) {
            let Dimension::LargeRadial(large) = d else { panic!("jogged radius") };
            assert_eq!(large.jog_angle, 0.0, "{name}: AutoCAD leaves code 40 at 0");
            // The radius is upright, so the jog leans by the angle from it.
            let [a, b] = lines(&block(&doc, d))[1];
            let lean = (b.0 - a.0).abs().atan2((b.1 - a.1).abs()).to_degrees();
            assert!(near(lean, degrees), "{name}: {lean}");
        }
    }
}

#[test]
fn short_arcs_keep_the_dimension_arc_concentric() {
    let dir = tempfile::tempdir().unwrap();
    let cases = [(60.0_f64, 5.0), (60.0, 0.01), (60.0, -2.0), (89.9, 5.0), (89.9, -2.5)];
    let entities: Vec<Value> = cases
        .iter()
        .map(|(sweep, offset)| {
            let end = sweep.to_radians();
            dim(json!({"mode": "arc_length", "vertex": [100, 0], "from": [110, 0],
                "to": [100.0 + 10.0 * end.cos(), 10.0 * end.sin()], "offset": offset}))
        })
        .collect();
    let drawing = json!({"units": "mm", "dimension_styles": style(), "entities": entities});
    let (out, result) = create(dir.path(), "arc.dxf", &drawing);
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    let doc = read_native(&out);
    for (d, (sweep, offset)) in dimensions(&doc).iter().zip(cases) {
        let radius = 10.0 + offset;
        let parts = block(&doc, d);
        let arc = parts.iter().find_map(|e| match e {
            EntityType::Arc(a) => Some(a),
            _ => None,
        });
        let arc = arc.expect("dimension arc");
        assert!(near(arc.center.x, 100.0) && near(arc.center.y, 0.0), "{sweep} {offset}: {:?}", arc.center);
        assert!(near(arc.radius, radius), "{sweep} {offset}: {}", arc.radius);
        let half = (sweep * 0.5).to_radians();
        let extension = lines(&parts);
        assert_eq!(extension.len(), 2, "{sweep} {offset}");
        for ([a, b], angle) in extension.into_iter().zip([arc.start_angle, arc.end_angle]) {
            let run = (b.0 - a.0, b.1 - a.1);
            let cross = run.0 * half.sin() - run.1 * half.cos();
            assert!(cross.abs() < 1e-9, "{sweep} {offset}: not parallel to the bisector");
            // The line reaches the end of the dimension arc: it lies between its ends or on them.
            let p = (100.0 + radius * angle.cos(), radius * angle.sin());
            let t = ((p.0 - a.0) * run.0 + (p.1 - a.1) * run.1) / (run.0 * run.0 + run.1 * run.1);
            let off = (p.0 - a.0) * run.1 - (p.1 - a.1) * run.0;
            assert!(off.abs() < 1e-9 && (-1e-9..=1.0 + 1e-9).contains(&t), "{sweep} {offset}: {t} {off}");
        }
    }
    // 10 sin(44.5 degrees) is 7.009: a smaller circle never meets the extension lines.
    let end = 89.0_f64.to_radians();
    let short = dim(json!({"mode": "arc_length", "vertex": [0, 0], "from": [10, 0],
        "to": [10.0 * end.cos(), 10.0 * end.sin()], "offset": -3.5}));
    let drawing = json!({"units": "mm", "dimension_styles": style(), "entities": [short]});
    let (_, result) = create(dir.path(), "no.dxf", &drawing);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(!result.status.success() && stderr.contains("never reaches"), "{stderr}");
}

#[test]
fn a_default_center_mark_follows_the_text_height() {
    let dir = tempfile::tempdir().unwrap();
    let mark = json!({"type": "center_mark", "center": [0, 0]});
    let mut styled = mark.clone();
    styled["style"] = json!("D");
    let drawing = json!({"units": "mm", "dimension_height": 250, "dimension_styles": style(),
        "entities": [mark.clone(), styled]});
    let (out, result) = create(dir.path(), "m.dxf", &drawing);
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    let widths = |path: &Path| -> Vec<f64> {
        read_native(path).entities().filter_map(|e| match e {
            EntityType::Line(l) if l.start.y == l.end.y => Some(l.end.x - l.start.x),
            _ => None,
        }).collect()
    };
    // DIMCEN is half of DIMTXT, as in Standard (0.09 to 0.18).
    assert_eq!(widths(&out), [250.0, 2.5]);
    // A drawing that already has its own DIMCEN keeps it.
    let mut doc = read_native(&out);
    doc.dim_styles.get_mut("Standard").unwrap().dimcen = 7.0;
    let src = dir.path().join("kept.dxf");
    acadrust::DxfWriter::new(&doc).write_to_file(&src).unwrap();
    let mut add = mark;
    add["op"] = json!("add");
    add["center"] = json!([1000, 0]);
    let (edited, result) = edit(&src, json!([add]), "kept-out.dxf");
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    assert_eq!(widths(&edited), [250.0, 2.5, 14.0]);
}

#[test]
fn the_new_classes_carry_the_proxy_flags_autocad_writes() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["c.dxf", "c.dwg"] {
        let drawing = json!({"units": "mm", "dimension_styles": style(), "entities": all_types()});
        let (out, result) = create(dir.path(), name, &drawing);
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        for class in ["ARC_DIMENSION", "LARGE_RADIAL_DIMENSION"] {
            assert_eq!(saved_flags(&out, class), 1025, "{name} {class}");
        }
    }
}

/// The DXF reader of the pinned library starts from its own class records and
/// keeps their flags, so a DXF is checked as text.
fn saved_flags(path: &Path, class: &str) -> u16 {
    if path.extension().unwrap() == "dwg" {
        return read_native(path).classes.get_by_name(class).expect(class).proxy_flags.0;
    }
    let text = std::fs::read_to_string(path).unwrap();
    let mut rows = text.lines().map(str::trim).skip_while(|l| *l != class);
    rows.find(|l| *l == "90").expect("class flags");
    rows.next().expect("value").parse().expect("number")
}

#[test]
fn a_jog_beyond_the_arc_is_drawn_between_the_arc_and_the_shown_center() {
    // The points of an AutoCAD-saved jogged radius: the shown center lies past the arc.
    let dir = tempfile::tempdir().unwrap();
    let spec = json!({"mode": "jogged_radius", "from": [36.2, 72.4], "to": [44.1666, 85.4623],
        "center_override": [63.4, 95.1], "jog_at": [53.5512, 89.9006], "jog_angle_deg": 90});
    let drawing = json!({"units": "mm", "dimension_styles": style(), "entities": [dim(spec.clone())]});
    let (out, result) = create(dir.path(), "far.dxf", &drawing);
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    let doc = read_native(&out);
    let parts = block(&doc, dimensions(&doc)[0]);
    let path = lines(&parts);
    let close = |p: (f64, f64), x: f64, y: f64| (p.0 - x).hypot(p.1 - y) < 0.01;
    assert_eq!(path.len(), 3);
    assert!(close(path[0][1], 58.418, 86.932) && close(path[1][1], 48.684, 92.869), "{path:?}");
    // A jog on the arc point leaves no segment for the arrow.
    let mut flat = spec;
    flat["jog_at"] = json!([44.1666, 85.4623]);
    let drawing = json!({"units": "mm", "dimension_styles": style(), "entities": [dim(flat)]});
    let (_, result) = create(dir.path(), "flat.dxf", &drawing);
    assert!(String::from_utf8_lossy(&result.stderr).contains("does not fit"));
}
