#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! Integration tests for native Excel (`.xlsx`) export via both `cad_eval` (`cad.exportXlsx`)
//! and CLI `maiyulao-cad measure <file> --xlsx <out.xlsx>`.

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use calamine::{open_workbook, Data, Reader, Xlsx};
use serde_json::Value;
use std::fs::File;
use std::io::Read as _;
use std::path::Path;
use std::process::Command;
use zip::ZipArchive;

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

fn opts_in(dir: &Path) -> CompilerEvalOpts {
    CompilerEvalOpts {
        workspace: Some(dir.to_path_buf()),
        max_instructions: 5_000_000,
        filename: "qto_xlsx.js".to_owned(),
        ..Default::default()
    }
}

fn temp_ws() -> tempfile::TempDir {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(tmp.path().join(".git")).expect("create .git boundary");
    tmp
}

fn read_zip_text(xlsx_path: &Path, entry_name: &str) -> String {
    let file = File::open(xlsx_path).expect("open xlsx zip");
    let mut archive = ZipArchive::new(file).expect("parse xlsx zip");
    let mut entry = archive.by_name(entry_name).expect("zip entry exists");
    let mut out = String::new();
    entry.read_to_string(&mut out).expect("read xml");
    out
}

#[test]
fn cad_eval_export_xlsx_end_to_end_and_workspace_sandbox() {
    let ws = temp_ws();
    let script = r##"
        const d = new cad.Drawing({ units: "mm" });
        d.layer("A-WALL", { color: 1 });
        d.rect(0, 0, 6000, 3000, { layer: "A-WALL" });
        d.rect(0, 0, 4000, 3000, { layer: "A-WALL" });
        d.save("plan.dxf");

        cad.render("plan.dxf", "plan.jpg", { max_px: 480 });
        const doc = cad.open("plan.dxf");
        const loops = doc.loops({ layer: "A-WALL" });

        const rows = loops.map((lp, idx) => ({
            zone: "Z-" + (idx + 1),
            length_m: +(lp.perimeter / 1000).toFixed(3),
            height_m: 3.0,
            opening_m2: idx === 0 ? 1.8 : 0.0,
            status: idx === 0 ? "ok" : "待核实",
        }));

        const res = cad.exportXlsx("boq.xlsx", {
            sheets: [
                {
                    name: "Summary",
                    title: "Project Takeoffs Summary",
                    headers: [
                        { label: "Discipline", key: "disc" },
                        { label: "Net Area (m2)", key: "area", num_format: "#,##0.00" },
                        { label: "Unit Cost", key: "price", num_format: "#,##0.00" },
                        { label: "Subtotal", key: "sub", row_formula: "{area} * {price}", total: "sum", num_format: "#,##0.00" },
                    ],
                    rows: [
                        { disc: "Partitions", area: { f: "=SUM(Wall_Takeoffs!E2:E3)", v: 46.2 }, price: 120 },
                    ],
                    images: [
                        { path: "plan.jpg", row: 6, col: 0, scale_width: 0.4, scale_height: 0.4 }
                    ],
                },
                {
                    name: "Wall_Takeoffs",
                    headers: [
                        { label: "Zone", key: "zone", total: "合计" },
                        { label: "Perimeter (m)", key: "length_m", num_format: "0.000", total: "sum" },
                        { label: "Height (m)", key: "height_m", num_format: "0.00" },
                        { label: "Opening (m2)", key: "opening_m2", num_format: "0.00", total: "sum" },
                        { label: "Net Area (m2)", key: "net_m2", row_formula: "{length_m} * {height_m} - {opening_m2}", total: "sum", num_format: "0.000" },
                        { label: "Status", key: "status" },
                    ],
                    rows: rows,
                },
            ],
        });

        let escapedBlocked = false;
        try {
            cad.exportXlsx("../escape.xlsx", { sheets: [{ name: "S", headers: ["A"], rows: [[1]] }] });
        } catch (e) {
            escapedBlocked = String(e.message || e).length > 0;
        }

        return {
            res,
            escapedBlocked,
            hasDts: cad.dts().includes("function exportXlsx("),
        };
    "##;

    let out = eval_cad_script(script, &opts_in(ws.path())).expect("exportXlsx e2e script");
    let r = &out["result"];
    assert_eq!(r["hasDts"], true);
    assert_eq!(r["escapedBlocked"], true);
    assert_eq!(r["res"]["ok"], true);
    assert_eq!(r["res"]["sheet_count"], 2);
    assert_eq!(r["res"]["sheets"][0]["images_embedded"], 1);
    assert_eq!(r["res"]["sheets"][1]["highlighted_rows"], 1);

    let xlsx_path = ws.path().join("boq.xlsx");
    assert!(xlsx_path.is_file(), "boq.xlsx should exist");

    let sheet1_xml = read_zip_text(&xlsx_path, "xl/worksheets/sheet1.xml");
    assert!(sheet1_xml.contains("<f>SUM(Wall_Takeoffs!E2:E3)</f>"));
    assert!(sheet1_xml.contains("<f>B3 * C3</f>"));

    let sheet2_xml = read_zip_text(&xlsx_path, "xl/worksheets/sheet2.xml");
    assert!(sheet2_xml.contains("<f>B2 * C2 - D2</f>"));
    assert!(sheet2_xml.contains("<f>SUM(E2:E3)</f>"));

    let styles_xml = read_zip_text(&xlsx_path, "xl/styles.xml");
    assert!(styles_xml.contains("FFF9C4"));

    let archive = ZipArchive::new(File::open(&xlsx_path).unwrap()).unwrap();
    assert!(archive
        .file_names()
        .any(|n| n.is_ok_and(|name| name.starts_with("xl/media/image"))));

    let mut wb: Xlsx<_> = open_workbook(&xlsx_path).expect("calamine opens boq.xlsx");
    assert_eq!(
        wb.sheet_names(),
        vec!["Summary".to_owned(), "Wall_Takeoffs".to_owned()]
    );
    let summary = wb.worksheet_range("Summary").unwrap();
    assert_eq!(summary.get((2, 1)), Some(&Data::Float(46.2)));
}

fn cell_f64(cell: Option<&Data>) -> f64 {
    match cell {
        Some(Data::Float(f)) => *f,
        Some(Data::Int(i)) => *i as f64,
        other => panic!("expected a numeric cell, got {other:?}"),
    }
}

/// Sum of `col` over a measure detail sheet's data rows (title, subtitle and header occupy rows
/// 1-3) plus the cached value of its `Total` footer row.
fn detail_sum_and_footer(sheet: &calamine::Range<Data>, col: usize) -> (f64, f64) {
    let total_row = sheet
        .rows()
        .position(|row| row.first() == Some(&Data::String("Total".to_owned())))
        .expect("detail sheet has a Total footer row");
    let rows_sum = (3..total_row).map(|r| cell_f64(sheet.get((r, col)))).sum();
    (rows_sum, cell_f64(sheet.get((total_row, col))))
}

#[test]
fn cli_measure_xlsx_exports_multisheet_workbook_with_live_formulas() {
    let ws = temp_ws();
    let dxf_script = r##"
        const d = new cad.Drawing({ units: "mm" });
        d.layer("WALL", { color: 1 });
        d.block("DOOR", (b) => b.rect(0, 0, 900, 100));
        d.rect(0, 0, 5000, 4000, { layer: "WALL" });
        d.insert("DOOR", 1000, 0, { layer: "WALL" });
        d.save("sample.dxf");
        return { ok: true };
    "##;
    eval_cad_script(dxf_script, &opts_in(ws.path())).expect("create sample.dxf");

    let dxf_path = ws.path().join("sample.dxf");
    let xlsx_path = ws.path().join("measure_stats.xlsx");

    let output = Command::new(BIN)
        .args([
            "measure",
            dxf_path.to_str().unwrap(),
            "--xlsx",
            xlsx_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run maiyulao-cad measure --xlsx");
    assert!(
        output.status.success(),
        "measure --xlsx failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed: Value = serde_json::from_slice(&output.stdout).expect("valid measure JSON");
    assert_eq!(parsed["ok"], true);

    let mut wb: Xlsx<_> = open_workbook(&xlsx_path).expect("open measure_stats.xlsx");
    assert_eq!(
        wb.sheet_names(),
        vec![
            "Summary".to_owned(),
            "Layers".to_owned(),
            "Blocks".to_owned()
        ]
    );
    let summary_sheet = wb.worksheet_range("Summary").unwrap();
    assert_eq!(
        summary_sheet.get((2, 0)),
        Some(&Data::String("Metric".to_owned()))
    );
    let layers_sheet = wb.worksheet_range("Layers").unwrap();
    assert!(
        layers_sheet
            .rows()
            .any(|row| row.first() == Some(&Data::String("WALL".to_owned()))),
        "expected WALL row in Layers sheet"
    );

    let summary_xml = read_zip_text(&xlsx_path, "xl/worksheets/sheet1.xml");
    assert!(summary_xml.contains("<f>SUM(Layers!B4:B"), "{summary_xml}");
    assert!(summary_xml.contains("<f>SUM(Layers!C4:C"), "{summary_xml}");
    assert!(summary_xml.contains("<f>SUM(Blocks!B4:B"), "{summary_xml}");

    let layers_xml = read_zip_text(&xlsx_path, "xl/worksheets/sheet2.xml");
    assert!(layers_xml.contains("<f>SUM(B4:B"), "{layers_xml}");

    // #876: the live footer totals and the Summary cross-sheet totals must also cache the value
    // their formula evaluates to, so readers that never recalculate (openpyxl `data_only`,
    // calamine, viewers) see the same number as Summary instead of rust_xlsxwriter's default 0.
    let blocks_sheet = wb.worksheet_range("Blocks").unwrap();
    let (layer_rows_sum, layer_total) = detail_sum_and_footer(&layers_sheet, 1);
    let (block_rows_sum, block_total) = detail_sum_and_footer(&blocks_sheet, 1);
    assert!(layer_rows_sum > 0.0, "sample drawing has visible entities");
    assert!(block_rows_sum > 0.0, "sample drawing has a block insert");
    assert_eq!(layer_total, layer_rows_sum, "Layers entity total cache");
    assert_eq!(block_total, block_rows_sum, "Blocks count total cache");
    assert_eq!(cell_f64(summary_sheet.get((3, 1))), layer_rows_sum, "Summary entities cache");
    assert_eq!(cell_f64(summary_sheet.get((4, 1))), block_rows_sum, "Summary inserts cache");

    // `--loops` must reject `--xlsx` with structured INVALID_ARGS exit code 2.
    let bad = Command::new(BIN)
        .args([
            "measure",
            dxf_path.to_str().unwrap(),
            "--loops",
            "--xlsx",
            xlsx_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run invalid measure --loops --xlsx");
    assert_eq!(bad.status.code(), Some(2));
    let bad_json: Value = serde_json::from_slice(&bad.stdout).expect("error JSON");
    assert_eq!(bad_json["error_code"], "INVALID_ARGS");
}
