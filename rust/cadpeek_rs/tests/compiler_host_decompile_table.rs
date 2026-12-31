#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! The code from `decompile()` draws each ACAD_TABLE again at its own size: every row at its own
//! height and every column at its own width, however narrow. A table `d.table` cannot draw again
//! (turned, tilted, or with a size that is not positive) is reported as lossy (#1183).

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use serde_json::{json, Value};
use std::path::Path;

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

fn try_eval(ws: &Path, script: &str) -> Result<Value, String> {
    let opts = CompilerEvalOpts {
        workspace: Some(ws.to_path_buf()),
        filename: "decompile_table.js".to_owned(),
        ..CompilerEvalOpts::default()
    };
    eval_cad_script(script, &opts).map(|out| out["result"].clone()).map_err(|e| e.to_string())
}

fn eval(ws: &Path, script: &str) -> Value {
    try_eval(ws, script).unwrap_or_else(|e| panic!("{e}\n{script}"))
}

fn draw_table(ws: &Path, file: &str, opts: &str) {
    let script = format!(
        r#"const d = new cad.Drawing({{ units: "mm" }});
d.table([0, 0], [["H1", "H2"], ["a", "b"], ["c", "d"]], {opts});
d.save("{file}");
d.close();
return true;"#
    );
    assert_eq!(eval(ws, &script), true);
}

fn decompile(ws: &Path, file: &str) -> Value {
    let script = format!(
        r#"const doc = cad.open("{file}"); const r = doc.decompile(); doc.close(); return r;"#
    );
    eval(ws, &script)
}

fn tables(dec: &Value) -> Vec<Value> {
    let entities = dec["entities"].as_array().expect("entities");
    entities.iter().filter(|e| e["type"] == "table").cloned().collect()
}

fn bbox(file: &Path) -> Value {
    let out = hermetic_cmd().args(["inspect", path_str(file), "--json"]).output().expect("inspect");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let found: Value = serde_json::from_slice(&out.stdout).expect("JSON");
    found["inspect"]["bbox"].clone()
}

fn nums(v: &Value) -> Vec<f64> {
    let items = v.as_array().unwrap_or_else(|| panic!("not an array: {v}"));
    items.iter().map(|n| n.as_f64().expect("number")).collect()
}

fn assert_close(got: &Value, want: f64, what: &str) {
    let got = got.as_f64().unwrap_or_else(|| panic!("{what} is not a number: {got}"));
    assert!((got - want).abs() < 1e-9, "{what}: got {got}, want {want}");
}

/// Sets the first value of each DXF group code in `mods` inside the ACAD_TABLE entity.
fn edit_table_dxf(src: &Path, dst: &Path, mods: &[(&str, &str)]) {
    let text = std::fs::read_to_string(src).expect("read dxf");
    let mut lines: Vec<String> = text.split('\n').map(str::to_owned).collect();
    let start = (0..lines.len() - 1)
        .find(|&i| lines[i].trim() == "0" && lines[i + 1].trim() == "ACAD_TABLE")
        .expect("ACAD_TABLE entity");
    let mut done = vec![false; mods.len()];
    let mut i = start + 2;
    while lines[i].trim() != "0" {
        let code = lines[i].trim().to_owned();
        if let Some(k) = mods.iter().position(|(c, _)| *c == code) {
            if !done[k] {
                lines[i + 1] = mods[k].1.to_owned();
                done[k] = true;
            }
        }
        i += 2;
    }
    assert!(done.iter().all(|d| *d), "group codes {mods:?} not all found");
    std::fs::write(dst, lines.join("\n")).expect("write dxf");
}

#[test]
fn rows_of_different_heights_and_narrow_columns_are_drawn_again() {
    let ws = hermetic_tempdir();
    draw_table(ws.path(), "source.dxf", "{ row_heights: [20, 10, 10], column_widths: [30, 0.5] }");
    let source = bbox(&ws.path().join("source.dxf"));
    assert_close(&source["height"], 40.0, "source height");
    assert_close(&source["width"], 30.5, "source width");

    let dec = decompile(ws.path(), "source.dxf");
    assert_eq!(dec["loss_report"]["lossy"], false, "{}", dec["loss_report"]);
    assert_eq!(dec["loss_report"]["skipped_count"], 0, "{}", dec["loss_report"]);
    let table = &tables(&dec)[0];
    assert_eq!(nums(&table["row_heights"]), [20.0, 10.0, 10.0], "{table}");
    assert!(table["row_height"].is_null(), "{table}");
    assert_eq!(nums(&table["column_widths"]), [30.0, 0.5], "{table}");

    let code = dec["code"].as_str().expect("code");
    assert!(code.contains("\"row_heights\":[20.0,10.0,10.0]"), "{code}");
    let saved = eval(ws.path(), &format!("{code}\nreturn d.save(\"again.dxf\").ok;"));
    assert_eq!(saved, true);
    assert_eq!(bbox(&ws.path().join("again.dxf")), source);
    let again = decompile(ws.path(), "again.dxf");
    assert_eq!(tables(&again)[0]["row_heights"], table["row_heights"]);
    assert_eq!(tables(&again)[0]["column_widths"], table["column_widths"]);
}

#[test]
fn rows_of_one_height_keep_row_height() {
    let ws = hermetic_tempdir();
    draw_table(ws.path(), "even.dxf", "{ row_height: 8, column_widths: [20, 15] }");
    let dec = decompile(ws.path(), "even.dxf");
    assert_eq!(dec["loss_report"]["skipped_count"], 0, "{}", dec["loss_report"]);
    let table = &tables(&dec)[0];
    assert_close(&table["row_height"], 8.0, "row_height");
    assert!(table["row_heights"].is_null(), "{table}");
    let code = dec["code"].as_str().expect("code");
    assert!(code.contains("\"row_height\":8.0") && !code.contains("row_heights"), "{code}");
}

#[test]
fn a_table_d_table_cannot_draw_again_is_reported() {
    let ws = hermetic_tempdir();
    draw_table(ws.path(), "plain.dxf", "{ row_height: 10, column_widths: [30, 20] }");
    let plain = ws.path().join("plain.dxf");
    let cases: [(&str, &[(&str, &str)], &str); 4] = [
        // Rows along +Y (DXF 11/21): the table is turned a quarter.
        ("turned.dxf", &[("11", "0.0"), ("21", "1.0")], "Table(direction)"),
        // A table facing -Z is mirrored.
        ("mirrored.dxf", &[("230", "-1.0")], "Table(direction)"),
        // A column without width (DXF 142) used to be widened to 1.
        ("no_width.dxf", &[("142", "0.0")], "Table(invalid)"),
        // A row without height (DXF 141) used to take the first row's height or 1.
        ("no_height.dxf", &[("141", "0.0")], "Table(invalid)"),
    ];
    for (file, mods, reason) in cases {
        edit_table_dxf(&plain, &ws.path().join(file), mods);
        let dec = decompile(ws.path(), file);
        let report = &dec["loss_report"];
        assert_eq!(report["lossy"], true, "{file}: {report}");
        assert_eq!(report["skipped_by_type"], json!({ reason: 1 }), "{file}: {report}");
        assert!(tables(&dec).is_empty(), "{file}");
    }
}

/// A LINE and a plain-text ACAD_TABLE of `rows` by 64 cells, written by acadrust itself:
/// `d.table` cannot draw more than 4096 cells. The first cell reads `first`, the last `last`.
fn line_and_table_of_64_columns(file: &Path, rows: usize) {
    use acadrust::entities::{Line, TableBuilder};
    use acadrust::types::Vector3;
    use acadrust::{CadDocument, DxfWriter, EntityType};
    const COLS: usize = 64;
    let mut table = TableBuilder::new(rows, COLS).at(Vector3::ZERO).column_width(30.0).row_height(10.0);
    for r in 0..rows {
        for c in 0..COLS {
            let text = match (r, c) {
                (0, 0) => "first",
                _ if r + 1 == rows && c + 1 == COLS => "last",
                _ => "X",
            };
            table = table.cell_text(r, c, text);
        }
    }
    let mut doc = CadDocument::new();
    let line = Line::from_points(Vector3::new(0.0, 10.0, 0.0), Vector3::new(14.0, 15.0, 0.0));
    doc.add_entity(EntityType::Line(line)).expect("add line");
    doc.add_entity(EntityType::Table(Box::new(table.build()))).expect("add table");
    DxfWriter::new(&doc).write_to_file(file).expect("write dxf");
}

fn of_type(dec: &Value, kind: &str) -> usize {
    dec["entities"].as_array().expect("entities").iter().filter(|e| e["type"] == kind).count()
}

#[test]
fn a_table_at_the_cell_limit_is_drawn_again_whole() {
    let ws = hermetic_tempdir();
    line_and_table_of_64_columns(&ws.path().join("full.dxf"), 64);
    let dec = decompile(ws.path(), "full.dxf");
    let report = &dec["loss_report"];
    assert_eq!(report["lossy"], false, "{report}");
    assert_eq!(report["replayable"], true, "{report}");
    assert_eq!(report["emitted_entity_count"], 2, "{report}");
    let table = &tables(&dec)[0];
    let cells = table["cells"].as_array().expect("cells");
    assert_eq!(cells.len(), 64);
    assert!(cells.iter().all(|row| row.as_array().is_some_and(|r| r.len() == 64)), "{table}");
    assert_eq!(table["cells"][0][0], "first");
    assert_eq!(table["cells"][63][63], "last");

    let code = dec["code"].as_str().expect("code");
    assert_eq!(eval(ws.path(), &format!("{code}\nreturn d.save(\"again.dxf\").ok;")), true);
    let again = decompile(ws.path(), "again.dxf");
    assert_eq!(tables(&again)[0]["cells"], table["cells"]);
    assert_eq!(of_type(&again, "line"), 1);
}

#[test]
fn a_table_past_the_cell_limit_is_reported_once_and_the_rest_is_saved() {
    let ws = hermetic_tempdir();
    // 65 x 64 = 4160 cells, one row more than `d.table` writes (#1448).
    line_and_table_of_64_columns(&ws.path().join("over.dxf"), 65);
    let dec = decompile(ws.path(), "over.dxf");
    let report = &dec["loss_report"];
    assert_eq!(report["lossy"], true, "{report}");
    assert_eq!(report["skipped_by_type"], json!({ "Table(too_many_cells)": 1 }), "{report}");
    assert_eq!(report["emitted_entity_count"], 1, "{report}");
    assert_eq!(report["replayable"], true, "{report}");
    assert!(tables(&dec).is_empty());
    let code = dec["code"].as_str().expect("code");
    assert!(!code.contains(".table("), "{code}");

    let saved = eval(ws.path(), &format!("{code}\nreturn d.save(\"again.dxf\").ok;"));
    assert_eq!(saved, true);
    let again = decompile(ws.path(), "again.dxf");
    assert_eq!(of_type(&again, "line"), 1);
    assert!(tables(&again).is_empty());

    // The same report without the code or the entity list.
    let quiet = eval(
        ws.path(),
        r#"const doc = cad.open("over.dxf"); const r = doc.decompile({ include_code: false, include_entities: false }); doc.close(); return r.loss_report;"#,
    );
    assert_eq!(&quiet, report);
}

#[test]
fn row_heights_are_checked_when_the_table_is_drawn() {
    let ws = hermetic_tempdir();
    let attempts = [
        ("{ row_heights: [10, 10], column_width: 10 }", "row_heights length must match"),
        ("{ row_heights: [10, 0, 10], column_width: 10 }", "row_heights must be positive"),
        (
            "{ row_heights: [10, 10, 10], row_height: 10, column_width: 10 }",
            "row_height or row_heights",
        ),
        ("{ column_width: 10 }", "row_height"),
    ];
    for (opts, expected) in attempts {
        let script = format!(
            r#"const d = new cad.Drawing({{ units: "mm" }});
d.table([0, 0], [["H1", "H2"], ["a", "b"], ["c", "d"]], {opts});
return d.save("bad.dxf");"#
        );
        let err = match try_eval(ws.path(), &script) {
            Err(e) => e,
            Ok(v) => format!("{v}"),
        };
        assert!(err.contains(expected), "{opts}: {err}");
    }
}
