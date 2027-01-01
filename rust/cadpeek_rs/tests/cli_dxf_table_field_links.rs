#![cfg(feature = "cli")]
//! An R2007 DWG saved as DXF keeps the formula cells of its tables: their
//! FIELD is linked by the cell's value handle, which the DXF must write as
//! group 344 (#1323).
use std::path::Path;

#[path = "support/bounded_cli.rs"]
mod bounded_cli;
use bounded_cli::{hermetic_tempdir, path_str, run_json};

#[test]
fn formula_cells_of_a_legacy_dwg_survive_dxf_saves() {
    let dir = hermetic_tempdir();
    let sample = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs/blocks_and_tables_-_metric.dwg");
    std::fs::copy(&sample, dir.path().join("tables.dwg")).expect("copy sample");
    let code = r#"
        const cells = (file) => cad.open(file).entities({ limit: 100000 })
            .filter((e) => e.type === "ACAD_TABLE_CELL").map((e) => e.text).sort();
        const dxf = cad.open("tables.dwg").saveAs("tables.dxf");
        const dwg = cad.open("tables.dxf").saveAs("again.dwg");
        const back = cad.open("again.dwg").saveAs("again.dxf");
        return {
            saved: [dxf.ok, dwg.ok, back.ok],
            source: cells("tables.dwg"),
            dxf: cells("tables.dxf"),
            again: cells("again.dxf"),
        };"#;
    let args = ["eval", "--workspace", path_str(dir.path()), "--code", code, "--json"];
    let result = &run_json(&args, dir.path(), "save")["result"];
    assert_eq!(result["saved"], serde_json::json!([true, true, true]), "{result}");
    let source = result["source"].as_array().expect("cells");
    // The TOTAL column holds formula cells, such as the grand total.
    assert!(source.iter().any(|t| t == "$8028.00"), "{result}");
    assert_eq!(result["dxf"], result["source"], "DWG to DXF lost table cells");
    assert_eq!(result["again"], result["source"], "DXF to DWG to DXF lost table cells");
}
