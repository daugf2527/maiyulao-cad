#![cfg(all(feature = "cli", feature = "agent-compiler"))]

use acadrust::{CadDocument, DwgReader, DwgWriter, DxfReader, EntityType};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_maiyulao-cad")
}

fn cli(args: &[&str]) -> Output {
    let mut cmd = Command::new(bin());
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("CADPEEK_") || name.starts_with("MAIYULAO_") {
            cmd.env_remove(key);
        }
    }
    cmd.args(args).output().expect("run maiyulao-cad CLI")
}

fn eval_js(workspace: &Path, code: &str) -> Value {
    let out = cli(&[
        "eval",
        "--workspace",
        &workspace.to_string_lossy(),
        "--code",
        code,
    ]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "eval failed:\nstdout: {stdout}\nstderr: {stderr}"
    );
    serde_json::from_str(&stdout).expect("parse eval JSON")
}

fn read_cad(path: &Path) -> CadDocument {
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dwg")) {
        DwgReader::from_file(path).unwrap().read().unwrap()
    } else {
        DxfReader::from_file(path).unwrap().read().unwrap()
    }
}

/// Write a valid single-page PDF with an A1-like vector border and label text.
fn write_synthetic_vector_pdf(out_path: &Path, text_line: &str) {
    let stream = format!(
        "0 0 0 RG 1 w 40 40 515 762 re S BT /F1 12 Tf 60 720 Td ({text_line}) Tj ET"
    );
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_string(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        format!("<< /Length {} >>\nstream\n{}\nendstream", stream.len(), stream),
    ];
    let mut pdf = Vec::from(&b"%PDF-1.6\n"[..]);
    let mut offsets = Vec::with_capacity(objs.len());
    for (i, body) in objs.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n{}\nendobj\n", i + 1, body).as_bytes());
    }
    let xref_pos = pdf.len();
    pdf.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes(),
    );
    for off in offsets {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
            objs.len() + 1
        )
        .as_bytes(),
    );
    fs::write(out_path, pdf).expect("write synthetic PDF");
}

#[test]
fn pdf_export_retains_standard_shx_and_bigfont_while_pdf_inspect_stays_clean() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let pdf_path = ws.join("sheet.pdf");
    write_synthetic_vector_pdf(&pdf_path, "PLAN 01");

    let inspect_out = cli(&["inspect", pdf_path.to_str().unwrap(), "--json"]);
    assert!(
        inspect_out.status.success(),
        "inspect failed: {}",
        String::from_utf8_lossy(&inspect_out.stderr)
    );
    let inspected: Value = serde_json::from_slice(&inspect_out.stdout).expect("inspect json");
    let missing = inspected["inspect"]["missing_shx_fonts"]
        .as_array()
        .expect("missing_shx_fonts array");
    assert!(missing.is_empty(), "read-only PDF inspect should not emit missing_shx_fonts: {missing:?}");

    eval_js(
        ws,
        r#"
cad.importPdf("sheet.pdf", "imported.dwg");
cad.importPdf("sheet.pdf", "imported.dxf");
const doc = cad.open("sheet.pdf");
doc.saveAs("saved.dwg");
doc.saveAs("saved.dxf");
doc.close();
return { ok: true };
"#,
    );

    for name in ["imported.dwg", "imported.dxf", "saved.dwg", "saved.dxf"] {
        let doc = read_cad(&ws.join(name));
        let std_style = doc.text_styles.get("Standard").expect("Standard style present");
        assert_eq!(std_style.font_file, "simplex.shx", "{name} font_file");
        assert_eq!(std_style.big_font_file, "gbcbig.shx", "{name} big_font_file");
    }

    // The retired `frames` alias is served by the canonical `render --export-cad-dir` route
    // (`-o` is only written for --split-frames / PDF outputs, never for a CAD-only split).
    let cad_dir = ws.join("frames_cad");
    let frames_out = cli(&[
        "render",
        pdf_path.to_str().unwrap(),
        "-o",
        ws.join("frames_unused_out").to_str().unwrap(),
        "--export-cad-dir",
        cad_dir.to_str().unwrap(),
        "--cad-format",
        "dwg",
        "--json",
    ]);
    assert!(
        frames_out.status.success(),
        "render --export-cad-dir failed: {}",
        String::from_utf8_lossy(&frames_out.stderr)
    );
    let frames_json: Value =
        serde_json::from_slice(&frames_out.stdout).expect("render --export-cad-dir JSON");
    assert_eq!(frames_json["ok"], json!(true), "{frames_json}");
    assert!(
        frames_json["frame_count"].as_u64().unwrap_or(0) >= 1,
        "expected at least one detected frame: {frames_json}"
    );
    assert!(
        !ws.join("frames_unused_out").exists(),
        "a CAD-only split must not create the unused -o target"
    );
    let exported_dwgs: Vec<_> = fs::read_dir(&cad_dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|p| p.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "dwg"))
        .collect();
    assert!(!exported_dwgs.is_empty(), "expected frame DWG output in {cad_dir:?}");
    for p in exported_dwgs {
        let doc = read_cad(&p);
        let std_style = doc.text_styles.get("Standard").expect("frame Standard style");
        assert_eq!(std_style.font_file, "simplex.shx", "{p:?}");
        assert_eq!(std_style.big_font_file, "gbcbig.shx", "{p:?}");
    }
}

#[test]
fn edit_transaction_text_style_preserves_standard_allocates_handles_and_supports_undo_redo() {
    for ext in ["dxf", "dwg"] {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path();

        let res = eval_js(
            ws,
            &format!(
                r#"
const d = new cad.Drawing({{ units: "mm" }});
d.textStyle("Standard", {{ font_file: "custom.shx", bigfont_file: "" }});
d.line(0, 0, 100, 0);
d.save("base.{ext}");

const doc = cad.open("base.{ext}");
const tx = doc.beginEdit();
tx.textStyle("TMP_UNDO", {{ font_file: "romans.shx" }});
tx.undo();
tx.textStyle("CJK_NOTE", {{ font_file: "simplex.shx", bigfont_file: "gbcbig.shx", width_factor: 0.85 }});
tx.text(10, 10, "中文标注", {{ height: 3.5, style: "CJK_NOTE" }});
const r1 = tx.commit("step1.{ext}", {{ strict: true }});
cad.assert(r1.published && r1.readback_verified, "step1 strict commit");

// Redo should replay TMP_UNDO while empty operations + style change is allowed.
const doc2 = cad.open("base.{ext}");
const tx2 = doc2.beginEdit();
tx2.textStyle("TMP_REDO", {{ font_file: "romans.shx", big_font_file: "hztxt.shx" }});
tx2.undo();
tx2.redo();
tx2.textStyle("Standard", {{ bigfont_file: "gbcbig.shx" }});
const r2 = tx2.commit("step2.{ext}", {{ strict: true }});
cad.assert(r2.published && r2.readback_verified, "step2 style-only commit");
doc2.close();
doc.close();
return {{ ok: true }};
"#
            ),
        );
        assert_eq!(res["result"]["ok"], json!(true), "{ext}");

        let step1 = read_cad(&ws.join(format!("step1.{ext}")));
        assert!(step1.text_styles.get("TMP_UNDO").is_none(), "{ext}: undone style must not persist");
        let std1 = step1.text_styles.get("Standard").expect("Standard");
        assert_eq!(std1.font_file, "custom.shx", "{ext}: Standard font must not be clobbered");
        assert_eq!(std1.big_font_file, "", "{ext}: untouched Standard bigfont must stay empty");
        let cjk = step1.text_styles.get("CJK_NOTE").expect("CJK_NOTE");
        assert_eq!(cjk.font_file, "simplex.shx");
        assert_eq!(cjk.big_font_file, "gbcbig.shx");
        assert!((cjk.width_factor - 0.85).abs() < 1e-6);
        assert!(!cjk.handle.is_null(), "{ext}: new text style must allocate handle");

        let step2 = read_cad(&ws.join(format!("step2.{ext}")));
        let tmp_redo = step2.text_styles.get("TMP_REDO").expect("TMP_REDO restored");
        assert_eq!(tmp_redo.font_file, "romans.shx");
        assert_eq!(tmp_redo.big_font_file, "hztxt.shx");
        let std2 = step2.text_styles.get("Standard").expect("Standard updated");
        assert_eq!(std2.font_file, "custom.shx");
        assert_eq!(std2.big_font_file, "gbcbig.shx");

        // Negative case 1: empty font_file is refused.
        let bad_out = cli(&[
            "eval",
            "--workspace",
            &ws.to_string_lossy(),
            "--code",
            &format!(
                r#"
const doc = cad.open("base.{ext}");
const tx = doc.beginEdit();
tx.textStyle("BAD", {{ font_file: "   " }});
return tx.commit("bad.{ext}");
"#
            ),
        ]);
        assert!(!bad_out.status.success(), "{ext}: blank font_file should fail");

        // Negative case 2: XREF-dependent text style cannot be mutated.
        let mut xref_doc = read_cad(&ws.join(format!("step1.{ext}")));
        let mut xref_style = acadrust::tables::TextStyle::new("XREF|NOTE");
        xref_style.handle = xref_doc.allocate_handle();
        xref_style.xref_dependent = true;
        xref_style.font_file = "simplex.shx".into();
        xref_doc.text_styles.add(xref_style).unwrap();
        let xref_src = ws.join("xref_host.dwg");
        DwgWriter::write_to_file(&xref_src, &xref_doc).unwrap();
        let q = cli(&["query", xref_src.to_str().unwrap(), "--limit", "1", "--json"]);
        let qv: Value = serde_json::from_slice(&q.stdout).unwrap();
        let edit_spec = ws.join("xref_edit.json");
        fs::write(
            &edit_spec,
            json!({
                "snapshot_version": qv["snapshot_version"],
                "text_styles": [{ "name": "XREF|NOTE", "font_file": "other.shx" }],
                "operations": []
            })
            .to_string(),
        )
        .unwrap();
        let xref_out = ws.join("xref_out.dwg");
        let xref_res = cli(&[
            "annotate",
            xref_src.to_str().unwrap(),
            "--edit",
            edit_spec.to_str().unwrap(),
            "-o",
            xref_out.to_str().unwrap(),
            "--json",
        ]);
        assert!(!xref_res.status.success(), "mutating xref text style must fail cleanly");
    }
}

#[test]
fn tables_from_drawing_and_edit_populate_style_scaled_heights_and_t_block() {
    for ext in ["dxf", "dwg"] {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path();

        let res = eval_js(
            ws,
            &format!(
                r#"
const d = new cad.Drawing({{ units: "mm" }});
d.textStyle("CJK", {{ font_file: "simplex.shx", bigfont_file: "gbcbig.shx" }});
d.table([0, 2000], [["编号", "名称"], ["1", "示例设备间"]], {{
    row_height: 800,
    column_widths: [2000, 5000]
}});
d.save("created.{ext}");

const doc = cad.open("created.{ext}");
const dec = doc.decompile();
const tx = doc.beginEdit();
tx.table([0, -500], [["COL_A", ""], ["", "V2"]], {{
    row_height: 600,
    column_width: 1800,
    text_height: 220,
    style: "CJK"
}});
const committed = tx.commit("edited.{ext}", {{ strict: true }});
cad.assert(committed.published && committed.readback_verified, "table edit strict commit");
doc.close();
return {{ lossy: dec.loss_report.lossy, code: dec.code }};
"#
            ),
        );
        assert_eq!(res["result"]["lossy"], json!(false), "{ext}: created table decompile lossy");

        let created = read_cad(&ws.join(format!("created.{ext}")));
        assert!(created.layers.contains("Defpoints"), "{ext}: Defpoints layer expected");
        let created_table = created
            .entities()
            .find_map(|e| match e {
                EntityType::Table(t) => Some(t),
                _ => None,
            })
            .expect("created table");
        assert!(created_table.table_style_handle.is_some(), "{ext}: table_style_handle missing");
        assert!(created_table.block_name.starts_with("*T"), "{ext}: expected *T block, got {}", created_table.block_name);
        let blk1 = created.block_records.get(&created_table.block_name).expect("table *T block record");
        assert!(!blk1.entity_handles.is_empty(), "{ext}: *T block must contain geometry");

        let mut line_count = 0usize;
        let mut mtext_heights = Vec::new();
        for &h in &blk1.entity_handles {
            match created.get_entity(h) {
                Some(EntityType::Line(_)) => line_count += 1,
                Some(EntityType::MText(m)) => mtext_heights.push(m.height),
                _ => {}
            }
        }
        assert!(line_count >= 6, "{ext}: expected grid lines + anchor inside *T block");
        assert_eq!(mtext_heights.len(), 4, "{ext}: expected 4 cell MTexts in *T block");
        for h in mtext_heights {
            assert!((h - 288.0).abs() < 1e-6, "{ext}: expected scaled height 288, got {h}");
        }

        let edited = read_cad(&ws.join(format!("edited.{ext}")));
        let mut tables: Vec<_> = edited
            .entities()
            .filter_map(|e| match e {
                EntityType::Table(t) => Some(t),
                _ => None,
            })
            .collect();
        assert_eq!(tables.len(), 2, "{ext}: expected created + edited tables");
        tables.sort_by(|a, b| a.insertion_point.y.total_cmp(&b.insertion_point.y));
        let added = tables[0];
        let blk2 = edited.block_records.get(&added.block_name).expect("edited table *T block");
        let added_texts: Vec<_> = blk2
            .entity_handles
            .iter()
            .filter_map(|&h| match edited.get_entity(h) {
                Some(EntityType::MText(m)) => Some(m),
                _ => None,
            })
            .collect();
        assert_eq!(added_texts.len(), 2, "{ext}: 2 non-empty cells should emit 2 MTexts");
        for m in added_texts {
            assert!((m.height - 220.0).abs() < 1e-6, "{ext}: expected explicit height 220, got {}", m.height);
            assert_eq!(m.style, "CJK", "{ext}: expected cell MText style CJK");
        }
    }
}
