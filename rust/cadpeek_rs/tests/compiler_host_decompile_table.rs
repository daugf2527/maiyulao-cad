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

/// Removes the last cell record (its group 171 up to the end of the entity) from the ACAD_TABLE
/// in `src`, so its last row holds one cell fewer than the table has columns.
fn drop_last_table_cell(src: &Path, dst: &Path) {
    let text = std::fs::read_to_string(src).expect("read dxf");
    let lines: Vec<&str> = text.split('\n').collect();
    let start = (0..lines.len() - 1)
        .find(|&i| lines[i].trim() == "0" && lines[i + 1].trim() == "ACAD_TABLE")
        .expect("ACAD_TABLE entity");
    let mut end = start + 2;
    let mut last_cell = None;
    while lines[end].trim() != "0" {
        if lines[end].trim() == "171" {
            last_cell = Some(end);
        }
        end += 2;
    }
    let last_cell = last_cell.expect("a cell record");
    let kept: Vec<&str> = lines[..last_cell].iter().chain(&lines[end..]).copied().collect();
    std::fs::write(dst, kept.join("\n")).expect("write dxf");
}

#[test]
fn the_cell_limit_counts_the_grid_decompile_emits_not_the_cells_stored() {
    // A row may store fewer cells than the table has columns. decompile() still emits a full
    // rows × columns grid (missing cells become ""), so the 4096-cell rule it applies is the one
    // `d.table` applies to that same grid on replay, whatever the file stores.
    let ws = hermetic_tempdir();
    let script = r#"const d = new cad.Drawing({ units: "mm" });
d.line([0, 0], [14, 15]);
d.table([0, 0], Array.from({ length: 64 }, (_, r) => Array.from({ length: 64 }, (_, c) => `${r}:${c}`)), { row_height: 10, column_width: 30 });
return d.save("full.dxf").ok;"#;
    assert_eq!(eval(ws.path(), script), true);
    let full = ws.path().join("full.dxf");

    // 64 × 64 missing its last cell: 4095 cells stored, the 4096-cell grid emitted and replayed.
    drop_last_table_cell(&full, &ws.path().join("short.dxf"));
    let dec = decompile(ws.path(), "short.dxf");
    assert_eq!(dec["loss_report"]["lossy"], false);
    assert_eq!(dec["loss_report"]["skipped_count"], 0);
    let cells = tables(&dec)[0]["cells"].as_array().expect("cells").clone();
    assert_eq!(cells.len(), 64);
    assert!(cells.iter().all(|r| r.as_array().is_some_and(|r| r.len() == 64)));
    assert_eq!(cells[0][0], "0:0");
    assert_eq!(cells[63][62], "63:62");
    assert_eq!(cells[63][63], "");
    let code = dec["code"].as_str().expect("code");
    assert_eq!(eval(ws.path(), &format!("{code}\nreturn d.save(\"again.dxf\").ok;")), true);
    let again = decompile(ws.path(), "again.dxf");
    assert_eq!(again["loss_report"]["lossy"], false);
    assert_eq!(tables(&again)[0]["cells"], json!(cells));

    // 65 rows declared over the same 4096 stored cells: the grid is 65 × 64, which `d.table`
    // refuses, so the table is reported and the line beside it is still replayed.
    edit_table_dxf(&full, &ws.path().join("tall.dxf"), &[("91", "65")]);
    let dec = decompile(ws.path(), "tall.dxf");
    assert_eq!(dec["loss_report"]["replayable"], true);
    assert_eq!(dec["loss_report"]["lossy"], true);
    assert_eq!(dec["loss_report"]["skipped_by_type"], json!({"Table(too_many_cells)": 1}));
    assert!(tables(&dec).is_empty());
    let code = dec["code"].as_str().expect("code");
    assert!(!code.contains("d.table("));
    assert_eq!(eval(ws.path(), &format!("{code}\nreturn d.save(\"tall_again.dxf\").ok;")), true);
    let again = decompile(ws.path(), "tall_again.dxf");
    let before = dec["entities"].as_array().expect("entities");
    let after = again["entities"].as_array().expect("entities");
    assert_eq!((before.len(), after.len()), (1, 1));
    for key in ["type", "layer", "from", "to"] {
        assert_eq!(after[0][key], before[0][key], "{key}");
    }
    assert_eq!(after[0]["type"], "line");
}

#[test]
fn replay_obeys_the_drawing_cell_limit_without_losing_other_entities() {
    use acadrust::{
        entities::{Line, TableBuilder},
        CadDocument, DxfWriter, EntityType, Vector3,
    };

    // Square and one-sided grids on both sides of 4096 cells: the decompiler must skip exactly
    // the shapes `d.table` refuses, counting rows × columns the way the writer does.
    for (rows, cols) in [(64, 64), (65, 64), (1, 4096), (1, 4097), (4096, 1), (4097, 1)] {
        let fits = rows * cols <= 4096;
        let ws = hermetic_tempdir();
        let grid = format!("Array.from({{ length: {rows} }}, () => Array({cols}).fill(\"v\"))");
        let write = format!(
            "const d = new cad.Drawing({{ units: \"mm\" }});\n\
             try {{ d.table([0, 0], {grid}, {{ row_height: 10, column_width: 30 }});\n\
             return d.save(\"direct.dxf\").ok; }} catch (e) {{ return String(e); }}"
        );
        let direct = eval(ws.path(), &write);
        if fits {
            assert_eq!(direct, true, "{rows}x{cols}");
        } else {
            let err = direct.as_str().unwrap_or_else(|| panic!("{rows}x{cols} accepted: {direct}"));
            assert!(err.contains("up to 4096 cells"), "{rows}x{cols}: {err}");
        }

        let mut doc = CadDocument::new();
        let line = Line::from_points(Vector3::ZERO, Vector3::new(14.0, 15.0, 0.0));
        doc.add_entity(EntityType::Line(line)).unwrap();
        let table = TableBuilder::new(rows, cols)
            .column_width(30.0)
            .row_height(10.0)
            .cell_text(0, 0, "first")
            .cell_text(rows - 1, cols - 1, "last")
            .build();
        doc.add_entity(EntityType::Table(Box::new(table))).unwrap();
        DxfWriter::new(&doc).write_to_file(ws.path().join("input.dxf")).unwrap();

        let dec = decompile(ws.path(), "input.dxf");
        let report = &dec["loss_report"];
        let code = dec["code"].as_str().expect("code");
        assert_eq!(report["replayable"], true);
        assert_eq!(report["lossy"], !fits, "{rows}x{cols}");
        assert_eq!(code.contains("d.table("), fits, "{rows}x{cols}");
        if fits {
            assert_eq!(report["skipped_count"], 0);
            let cells = tables(&dec)[0]["cells"].as_array().expect("cells").clone();
            assert_eq!(cells.len(), rows);
            assert!(cells.iter().all(|r| r.as_array().is_some_and(|r| r.len() == cols)));
            assert_eq!(cells[0][0], "first");
            assert_eq!(cells[rows - 1][cols - 1], "last");
        } else {
            assert_eq!(report["skipped_count"], 1);
            assert_eq!(report["skipped_by_type"], json!({"Table(too_many_cells)": 1}));
            assert!(tables(&dec).is_empty());
        }
        assert_eq!(eval(ws.path(), &format!("{code}\nreturn d.save(\"again.dxf\").ok;")), true);
        let again = decompile(ws.path(), "again.dxf");
        assert_eq!(again["entities"], dec["entities"]);
        assert_eq!(again["entities"][0]["type"], "line");
    }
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

#[test]
fn field_totals_are_replayed_as_display_text_and_reported_as_lossy() {
    let ws = hermetic_tempdir();
    let src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs/blocks_and_tables_-_metric.dwg");
    std::fs::copy(src, ws.path().join("tables.dwg")).unwrap();
    let dec = decompile(ws.path(), "tables.dwg");
    let original = tables(&dec);
    assert_eq!(original.len(), 2);
    let nonempty = original.iter()
        .flat_map(|t| t["cells"].as_array().unwrap())
        .flat_map(|row| row.as_array().unwrap())
        .filter(|value| !value.as_str().unwrap().is_empty())
        .count();
    assert_eq!(nonempty, 141);
    let doors = original.iter().find(|t| t["handle"] == "2856E").unwrap();
    assert_eq!(doors["cells"][2][8], "$378.00");
    assert_eq!(doors["cells"][3][8], "$1323.00");
    assert_eq!(doors["cells"][4][8], "$329.00");
    let values = |tables: &[Value]| {
        let mut rows: Vec<_> = tables.iter().map(|t| t["cells"].to_string()).collect();
        rows.sort();
        rows
    };
    let code = dec["code"].as_str().unwrap();
    assert!(code.contains("$3024.00"));
    assert_eq!(dec["loss_report"]["lossy"], true);
    assert_eq!(dec["loss_report"]["skipped_by_type"]["Table(formula_as_value)"], 15);
    assert_eq!(eval(ws.path(), &format!("{code}\nreturn d.save(\"again.dxf\").ok;")), true);
    let again = decompile(ws.path(), "again.dxf");
    assert_eq!(values(&tables(&again)), values(&original));
    assert!(again["loss_report"]["skipped_by_type"]["Table(formula_as_value)"].is_null());
}

#[test]
fn table_replay_preserves_literal_braces_and_paragraph_markers() {
    use acadrust::{entities::TableBuilder, CadDocument, DxfWriter, EntityType};

    let ws = hermetic_tempdir();
    let table = TableBuilder::new(1, 4)
        .column_width(50.0)
        .row_height(10.0)
        .cell_text(0, 0, r"A\{B\}C")
        .cell_text(0, 1, r"A\\PB")
        .cell_text(0, 2, r"A\PB")
        .build();
    let mut doc = CadDocument::new();
    doc.add_entity(EntityType::Table(Box::new(table))).unwrap();
    DxfWriter::new(&doc).write_to_file(ws.path().join("source.dxf")).unwrap();

    let dec = decompile(ws.path(), "source.dxf");
    let expected = json!([["A{B}C", r"A\PB", "A B", ""]]);
    assert_eq!(tables(&dec)[0]["cells"], expected);
    let code = dec["code"].as_str().unwrap();
    assert_eq!(eval(ws.path(), &format!("{code}\nreturn d.save(\"again.dxf\").ok;")), true);
    let again = decompile(ws.path(), "again.dxf");
    assert_eq!(tables(&again)[0]["cells"], expected);
    assert_eq!(again["loss_report"]["lossy"], false);
}
