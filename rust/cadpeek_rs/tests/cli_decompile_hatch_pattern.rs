#![cfg(feature = "cli")]

use acadrust::entities::Hatch;
use acadrust::{CadDocument, DwgReader, DxfReader, EntityType};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;

fn eval(workspace: &Path, code: &str) -> Value {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"));
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("CADPEEK_") || name.starts_with("MAIYULAO_") {
            cmd.env_remove(key);
        }
    }
    cmd.args(["eval", "--workspace"]).arg(workspace).args(["--code", code]);
    let output = cmd.output().expect("run CLI");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
    let mut out: Value = serde_json::from_slice(&output.stdout).expect("JSON output");
    out["result"].take()
}

fn read(path: &Path) -> CadDocument {
    if path.extension().unwrap() == "dwg" {
        DwgReader::from_file(path).unwrap().read().unwrap()
    } else {
        DxfReader::from_file(path).unwrap().read().unwrap()
    }
}

fn hatches(path: &Path) -> Vec<Hatch> {
    let hatch = |e: &EntityType| match e {
        EntityType::Hatch(h) => Some(h.as_ref().clone()),
        _ => None,
    };
    read(path).entities().filter_map(hatch).collect()
}

/// Handles of the hatches that decompile with `pattern_lines`, and a new
/// drawing made by running only their code. A new pattern can have 64 lines.
fn replay(workspace: &Path, source: &str, out: &str) -> (Vec<String>, PathBuf) {
    let rows = eval(
        workspace,
        &format!(
            r#"const c = cad.open({source:?}).decompile();
               const handles = c.entities.filter(e => e.type === "hatch").map(e => e.handle);
               const code = c.code.split("\n").filter(l => l.startsWith("d.hatch("));
               cad.assert(handles.length === code.length, "one line of code for each hatch");
               return code.map((line, i) => [handles[i], line]).filter(r => r[1].includes("pattern_lines"))
                 .filter(r => r[1].split("angle_deg").length <= 65);"#
        ),
    );
    let rows: Vec<(String, String)> = serde_json::from_value(rows).unwrap();
    let code: Vec<&str> = rows.iter().map(|(_, line)| line.as_str()).collect();
    eval(
        workspace,
        &format!("const d = new cad.Drawing({{ units: \"mm\" }});\n{}\nreturn d.save({out:?});", code.join("\n")),
    );
    (rows.into_iter().map(|(handle, _)| handle).collect(), workspace.join(out))
}

#[track_caller]
fn assert_near(actual: f64, expected: f64, size: f64, case: &str) {
    assert!((actual - expected).abs() <= 1e-9 * size.max(1.0), "{case}: {actual}, expected {expected}");
}

#[track_caller]
fn assert_same_pattern(copy: &Hatch, original: &Hatch, case: &str) {
    assert_eq!(copy.pattern.name, original.pattern.name, "{case}");
    assert_near(copy.pattern_scale, original.pattern_scale, original.pattern_scale, case);
    assert_near(copy.pattern_angle, original.pattern_angle, 1.0, case);
    assert_eq!(copy.pattern.lines.len(), original.pattern.lines.len(), "{case}");
    for (a, b) in copy.pattern.lines.iter().zip(&original.pattern.lines) {
        let turn = (a.angle - b.angle).rem_euclid(std::f64::consts::TAU);
        assert_near(turn.min(std::f64::consts::TAU - turn), 0.0, 1.0, case);
        let base = b.base_point.x.hypot(b.base_point.y);
        assert_near(a.base_point.x, b.base_point.x, base, case);
        assert_near(a.base_point.y, b.base_point.y, base, case);
        let step = b.offset.x.hypot(b.offset.y);
        assert_near(a.offset.x, b.offset.x, step, case);
        assert_near(a.offset.y, b.offset.y, step, case);
        assert_eq!(a.dash_lengths.len(), b.dash_lengths.len(), "{case}");
        for (x, y) in a.dash_lengths.iter().zip(&b.dash_lengths) {
            assert_near(*x, *y, y.abs(), case);
        }
    }
}

#[test]
fn a_decompiled_custom_pattern_is_created_again_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    // The second line has its own angle, base point and dashes.
    let lines = json!([
        {"angle_deg": 0, "offset": [0, 5], "dashes": [3, -1]},
        {"angle_deg": 45, "base": [2, 1], "offset": [1, 7], "dashes": []},
    ]);
    let styles = [
        json!({"scale": 2, "angleDeg": 30}),
        json!({"scale": 0.25, "angleDeg": 200}),
        json!({"scale": 100, "angleDeg": 0}),
        json!({"scale": 1, "angleDeg": 90}),
        json!({"scale": 2, "angleDeg": 30, "origin": [12, -7]}),
    ];
    for ext in ["dxf", "dwg"] {
        let source = format!("source.{ext}");
        eval(
            dir.path(),
            &format!(
                r#"const d = new cad.Drawing({{ units: "mm" }});
                   for (const style of {})
                     d.hatch([[0, 0], [100, 0], [100, 100], [0, 100]],
                             {{ pattern: "MINE", pattern_lines: {lines}, ...style }});
                   return d.save({source:?});"#,
                json!(styles)
            ),
        );
        let original = hatches(&dir.path().join(&source));
        let (_, copy) = replay(dir.path(), &source, &format!("copy.{ext}"));
        let copy = hatches(&copy);
        assert_eq!((original.len(), copy.len()), (styles.len(), styles.len()));
        for ((a, b), style) in copy.iter().zip(&original).zip(&styles) {
            assert_same_pattern(a, b, &format!("{ext} {style}"));
        }
    }
}

#[test]
fn decompiled_pattern_lines_are_the_lines_before_scale_and_angle() {
    let dir = tempfile::tempdir().unwrap();
    let code = eval(
        dir.path(),
        r#"const d = new cad.Drawing({ units: "mm" });
           d.hatch([[0, 0], [100, 0], [100, 100], [0, 100]],
                   { pattern: "MINE", scale: 2, angleDeg: 30,
                     pattern_lines: [{ angle_deg: 10, base: [2, 1], offset: [0, 5], dashes: [3, -1] }] });
           d.save("a.dxf");
           return cad.open("a.dxf").decompile().code.split("\n").find(l => l.startsWith("d.hatch("));"#,
    );
    // The two arguments are JSON.
    let arguments = code.as_str().unwrap().strip_prefix("d.hatch(").unwrap().strip_suffix(");").unwrap();
    let arguments: Value = serde_json::from_str(&format!("[{arguments}]")).unwrap();
    let options = &arguments[1];
    let near = |v: &Value, expected: f64| assert_near(v.as_f64().unwrap(), expected, 1.0, &options.to_string());
    near(&options["scale"], 2.0);
    near(&options["angleDeg"], 30.0);
    let line = &options["pattern_lines"][0];
    near(&line["angle_deg"], 10.0);
    near(&line["base"][0], 2.0);
    near(&line["base"][1], 1.0);
    near(&line["offset"][0], 0.0);
    near(&line["offset"][1], 5.0);
    near(&line["dashes"][0], 3.0);
    near(&line["dashes"][1], -1.0);
}

#[test]
fn custom_patterns_of_a_public_drawing_are_created_again_unchanged() {
    let public = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/public_dwgs");
    let dir = tempfile::tempdir().unwrap();
    // Two custom patterns, at scale 1 and 0.1. The other three have
    // more than 64 lines.
    let name = "sample_AC1018.dwg";
    std::fs::copy(public.join(name), dir.path().join(name)).unwrap();
    let (handles, copy) = replay(dir.path(), name, "copy.dwg");
    let original = read(&public.join(name));
    let copy = hatches(&copy);
    assert_eq!((handles.len(), copy.len()), (2, 2));
    for (a, handle) in copy.iter().zip(&handles) {
        let source = original.entities().find_map(|e| match e {
            EntityType::Hatch(h) if format!("{:X}", h.common.handle.value()) == handle.to_uppercase() => Some(h),
            _ => None,
        });
        assert_same_pattern(a, source.expect("hatch by handle"), handle);
    }
}
