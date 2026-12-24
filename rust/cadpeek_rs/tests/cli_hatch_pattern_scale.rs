#![cfg(feature = "cli")]

use acadrust::entities::Hatch;
use acadrust::{CadDocument, DwgReader, DxfReader, EntityType};
use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;

/// Distance between the lines of ANSI31 at scale 1, in millimetres.
const ANSI31_MM: f64 = 3.175;

fn cli(args: &[&str]) -> Value {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"));
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("CADPEEK_") || name.starts_with("MAIYULAO_") {
            cmd.env_remove(key);
        }
    }
    let output = cmd.args(args).output().expect("run CLI");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).expect("JSON output")
}

fn hatches(path: &Path) -> Vec<Hatch> {
    let doc: CadDocument = if path.extension().unwrap() == "dwg" {
        DwgReader::from_file(path).unwrap().read().unwrap()
    } else {
        DxfReader::from_file(path).unwrap().read().unwrap()
    };
    let hatch = |e: &EntityType| match e {
        EntityType::Hatch(h) => Some(h.as_ref().clone()),
        _ => None,
    };
    doc.entities().filter_map(hatch).collect()
}

fn create(dir: &Path, ext: &str, units: &str, entities: &[Value]) -> (std::path::PathBuf, Value) {
    let spec = dir.join("create.json");
    std::fs::write(&spec, json!({"units": units, "entities": entities}).to_string()).unwrap();
    let out = dir.join(format!("{units}.{ext}"));
    let args = ["annotate", "--create", spec.to_str().unwrap(), "-o", out.to_str().unwrap()];
    let created = cli(&[&args[..], &["--json"]].concat());
    (out, created)
}

fn hatch(fields: Value) -> Value {
    let mut item = json!({"type": "hatch", "layer": "0",
        "points": [[0, 0], [1000, 0], [1000, 1000], [0, 1000]]});
    item.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    item
}

#[track_caller]
fn assert_near(actual: f64, expected: f64, case: &str) {
    assert!((actual - expected).abs() < 1e-3 * expected.abs().max(1e-3), "{case}: {actual}, expected {expected}");
}

/// Distance between the lines, whatever their direction.
fn spacing(h: &Hatch) -> f64 {
    h.pattern.lines[0].offset.length()
}

#[test]
fn built_in_pattern_has_its_scale_and_angle_once() {
    for (ext, units, unit) in [("dxf", "mm", 1.0), ("dwg", "mm", 1.0), ("dxf", "in", 25.4)] {
        let dir = tempfile::tempdir().unwrap();
        let cases = [(1.0, 0.0), (2.0, 0.0), (10.0, 0.0), (0.5, 0.0), (2.0, 30.0)];
        let specs = cases.map(|(scale, angle)| {
            hatch(json!({"pattern": "ANSI31", "pattern_scale": scale, "pattern_angle": angle}))
        });
        let (out, _) = create(dir.path(), ext, units, &specs);
        let found = hatches(&out);
        assert_eq!(found.len(), cases.len(), "{ext} {units}");
        for (h, (scale, angle)) in found.iter().zip(cases) {
            let case = format!("{ext} {units} scale {scale} angle {angle}");
            assert_near(spacing(h), ANSI31_MM * scale / unit, &case);
            assert_near(h.pattern_scale, scale, &case);
            assert_near(h.pattern.lines[0].angle.to_degrees(), 45.0 + angle, &case);
            assert_near(h.pattern_angle.to_degrees(), angle, &case);
        }
    }
}

#[test]
fn dashes_and_second_line_are_scaled_and_the_origin_is_not() {
    for ext in ["dxf", "dwg"] {
        let dir = tempfile::tempdir().unwrap();
        let at = |scale: f64| {
            hatch(json!({"pattern": "ANSI33", "pattern_scale": scale, "origin": [3, 5]}))
        };
        let (out, _) = create(dir.path(), ext, "mm", &[at(1.0), at(4.0)]);
        let found = hatches(&out);
        assert_eq!(found.len(), 2, "{ext}");
        let [one, four] = [0, 1].map(|i| &found[i].pattern.lines);
        assert!(one.len() == 2 && four.len() == 2, "{ext}: ANSI33 has two lines");
        for lines in [one, four] {
            assert_near(lines[0].base_point.x, 3.0, ext);
            assert_near(lines[0].base_point.y, 5.0, ext);
        }
        let step = |lines: &[acadrust::entities::hatch::HatchPatternLine]| {
            (lines[1].base_point - lines[0].base_point).length()
        };
        assert_near(step(four), 4.0 * step(one), ext);
        assert!(!one[1].dash_lengths.is_empty(), "{ext}: the second line is dashed");
        for (a, b) in one[1].dash_lengths.iter().zip(&four[1].dash_lengths) {
            assert_near(*b, 4.0 * a, ext);
        }
    }
}

#[test]
fn custom_pattern_has_its_scale_and_angle_once() {
    for ext in ["dxf", "dwg"] {
        let dir = tempfile::tempdir().unwrap();
        let line = json!({"angle_deg": 10, "base": [4, 0], "offset": [0, 5], "dashes": [3, -1]});
        let spec = hatch(json!({"pattern": "MINE", "pattern_lines": [line],
            "pattern_scale": 2, "pattern_angle": 90}));
        let (out, _) = create(dir.path(), ext, "mm", &[spec]);
        let h = &hatches(&out)[0];
        let l = &h.pattern.lines[0];
        assert_near(l.angle.to_degrees(), 100.0, ext);
        assert_near(l.offset.x, -10.0, ext);
        assert_near(l.offset.y, 0.0, ext);
        assert_near(l.base_point.x, 0.0, ext);
        assert_near(l.base_point.y, 8.0, ext);
        assert_near(l.dash_lengths[0], 6.0, ext);
        assert_near(l.dash_lengths[1], -2.0, ext);
        assert_near(h.pattern_scale, 2.0, ext);
        assert_near(h.pattern_angle.to_degrees(), 90.0, ext);
    }
}

#[test]
fn later_edits_keep_or_scale_the_distance_once() {
    for ext in ["dxf", "dwg"] {
        let dir = tempfile::tempdir().unwrap();
        let spec = hatch(json!({"pattern": "ANSI31", "pattern_scale": 2}));
        let (src, created) = create(dir.path(), ext, "mm", &[spec.clone()]);
        let handle = &created["entities"][0]["handle_hex"];
        let on = |op: &str, more: Value| {
            let mut op = json!({"op": op, "handle_hex": handle, "etype": "HATCH"});
            op.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            op
        };
        let mut added = spec;
        added["op"] = json!("add");
        for (name, op, expected) in [
            ("add", added, vec![2.0, 2.0]),
            ("copy", on("copy", json!({"delta": [2000, 0]})), vec![2.0, 2.0]),
            ("move", on("move", json!({"delta": [2000, 0]})), vec![2.0]),
            ("scale", on("scale", json!({"center": [0, 0], "factor": 3})), vec![6.0]),
        ] {
            let request = dir.path().join("edit.json");
            let body =
                json!({"snapshot_version": created["snapshot_version"], "operations": [op]});
            std::fs::write(&request, body.to_string()).unwrap();
            let out = dir.path().join(format!("{name}.{ext}"));
            let (src, request) = (src.to_str().unwrap(), request.to_str().unwrap());
            cli(&["annotate", src, "--edit", request, "-o", out.to_str().unwrap(), "--json"]);
            let found = hatches(&out);
            assert_eq!(found.len(), expected.len(), "{ext} {name}");
            for (h, scale) in found.iter().zip(expected) {
                let case = format!("{ext} {name}");
                assert_near(spacing(h), ANSI31_MM * scale, &case);
                assert_near(h.pattern_scale, scale, &case);
            }
        }
    }
}
