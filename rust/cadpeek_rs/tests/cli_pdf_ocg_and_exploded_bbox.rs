use std::path::{Path, PathBuf};
use std::process::Command;

use acadrust::entities::{LwPolyline, LwVertex, Text};
use acadrust::{CadDocument, DwgWriter, EntityType, Line, Vector2, Vector3};
use serde_json::Value;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_maiyulao-cad")
}

fn fixture(name: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/public_dwgs");
    let direct = root.join(name);
    if direct.is_file() {
        return direct;
    }
    let sub = root.join("ACadSharp").join(name);
    assert!(sub.is_file(), "missing fixture {name}");
    sub
}

fn run_json(args: &[&str]) -> Value {
    let mut cmd = Command::new(bin());
    cmd.args(args);
    for (k, _) in std::env::vars() {
        if k.starts_with("CADPEEK_") || k.starts_with("MAIYULAO_") {
            cmd.env_remove(k);
        }
    }
    let out = cmd.output().expect("run maiyulao-cad");
    assert!(
        out.status.success(),
        "cli {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("parse cli json")
}

#[test]
fn pdf_roundtrip_clips_offpage_rays_and_preserves_exploded_hatch_sheet_bbox() {
    let s15 = fixture("sample_AC1015.dwg");
    let tmp = tempfile::tempdir().expect("tempdir");
    let pdf_p = tmp.path().join("s15.pdf");

    let pdf_res = run_json(&[
        "render",
        s15.to_str().unwrap(),
        "--layout",
        "Model",
        "-o",
        pdf_p.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(pdf_res["ok"], serde_json::json!(true));

    // Verify streaming `lopdf 0.48` OCG layer writer emitted valid `/OCProperties`
    let parsed_pdf = lopdf::Document::load(&pdf_p).expect("load exported PDF");
    assert!(
        parsed_pdf.catalog().unwrap().has(b"OCProperties"),
        "streaming OCG writer must attach OCProperties to PDF catalog"
    );

    let imp_res = run_json(&[
        "eval",
        "--workspace",
        tmp.path().to_str().unwrap(),
        "--code",
        r#"return cad.importPdf("s15.pdf", "s15_back.dwg", { scale: "paper" })"#,
        "--json",
    ]);
    assert_eq!(imp_res["ok"], serde_json::json!(true));
    let back_dwg = tmp.path().join("s15_back.dwg");
    assert!(back_dwg.is_file());

    let ins_raw = run_json(&["inspect", back_dwg.to_str().unwrap(), "--json"]);
    let ins = ins_raw.get("inspect").unwrap_or(&ins_raw);
    let bb = &ins["bbox"];
    let xmin = bb["xmin"].as_f64().unwrap();
    let ymin = bb["ymin"].as_f64().unwrap();
    let xmax = bb["xmax"].as_f64().unwrap();
    let ymax = bb["ymax"].as_f64().unwrap();
    let width = xmax - xmin;

    // Previously, 5,200 1.5-micron segments collapsed sheet width from 404.6 mm to 103.7 mm
    // (ejecting 22 legitimate clusters / 281 entities), and off-page RAY/XLINE reached [-637, 1042].
    assert!(
        width > 380.0,
        "exploded micro-segments must not collapse A3 sheet bbox width (got {width}, bbox={bb})"
    );
    assert!(
        ymin >= -1.0 && ymax <= 300.0,
        "off-page PDF construction rays outside CropBox/MediaBox must be clipped (got ymin={ymin}, ymax={ymax})"
    );
}

#[test]
fn pdf_roundtrip_keeps_default_layer_0_without_a_ghost_0_2_layer_1712() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    let src = dir.join("src.dwg");
    let mut doc = CadDocument::new();
    let mut outline = LwPolyline::new();
    for (x, y) in [(0.0, 0.0), (1000.0, 0.0), (1000.0, 500.0), (0.0, 500.0)] {
        outline.vertices.push(LwVertex::new(Vector2::new(x, y)));
    }
    outline.is_closed = true;
    doc.add_entity(EntityType::LwPolyline(outline)).unwrap();
    doc.add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 1000.0, 500.0, 0.0)))
        .unwrap();
    let label = Text::with_value("ROOM 101", Vector3::new(200.0, 200.0, 0.0)).with_height(50.0);
    doc.add_entity(EntityType::Text(Box::new(label))).unwrap();
    assert!(doc.entities().all(|e| e.common().layer == "0"));
    DwgWriter::write_to_file(&src, &doc).expect("write dwg");

    let pdf = dir.join("out.pdf");
    let back = dir.join("back.dxf");
    let (src_s, pdf_s, back_s) = (src.to_str().unwrap(), pdf.to_str().unwrap(), back.to_str().unwrap());
    run_json(&["render", src_s, "--layout", "Model", "-o", pdf_s, "--json"]);
    run_json(&["import-pdf", pdf_s, "-o", back_s, "--json"]);

    // Layer 0 travels as the OCG `0`; with nothing unlayered on the page it
    // comes back as layer 0, not as a ghost `0_2`.
    for path in [pdf_s, back_s] {
        let on_0 = run_json(&["query", path, "--layer", "0", "--json"]);
        let on_0_2 = run_json(&["query", path, "--layer", "0_2", "--json"]);
        assert!(on_0["total"].as_u64().unwrap() >= 3, "{path}: {on_0}");
        assert_eq!(on_0_2["total"], serde_json::json!(0), "{path}: {on_0_2}");
    }
    let imported =
        acadrust::DxfReader::from_file(&back).expect("open back.dxf").read().expect("read back.dxf");
    assert!(imported.layers.iter().all(|l| l.name != "0_2"));
}

#[test]
fn micro_crumb_cluster_keeps_sparse_sheet_while_still_ejecting_true_far_outlier() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dwg_p = tmp.path().join("micro_plus_far.dwg");
    let mut doc = CadDocument::new();

    // 2,000 tiny 2-micron segments packed inside a 4 mm icon at [10..14, 10..14]
    for i in 0..2_000 {
        let x = 10.0 + ((i % 50) as f64) * 0.08;
        let y = 10.0 + ((i / 50) as f64) * 0.08;
        doc.add_entity(EntityType::Line(Line::from_coords(
            x,
            y,
            0.0,
            x + 0.002,
            y + 0.002,
            0.0,
        )))
        .unwrap();
    }
    // 24 normal drawing strokes spanning [10..400, 10..260] across the sheet
    for i in 0..12 {
        let x = 30.0 + (i as f64) * 30.0;
        doc.add_entity(EntityType::Line(Line::from_coords(
            x, 20.0, 0.0, x + 20.0, 20.0, 0.0,
        )))
        .unwrap();
        doc.add_entity(EntityType::Line(Line::from_coords(
            x, 240.0, 0.0, x + 20.0, 240.0, 0.0,
        )))
        .unwrap();
    }
    // Negative case: 1 genuine tiny stray outlier far away at (50_000, 50_000) MUST still be excluded!
    doc.add_entity(EntityType::Line(Line::from_coords(
        50_000.0, 50_000.0, 0.0, 50_000.1, 50_000.1, 0.0,
    )))
    .unwrap();

    DwgWriter::write_to_file(&dwg_p, &doc).expect("write dwg");

    let ins_raw = run_json(&["inspect", dwg_p.to_str().unwrap(), "--json"]);
    let ins = ins_raw.get("inspect").unwrap_or(&ins_raw);
    let xmax = ins["bbox"]["xmax"].as_f64().unwrap();
    let ymax = ins["bbox"]["ymax"].as_f64().unwrap();
    let outliers = ins["bbox_outliers_excluded"].as_u64().unwrap();

    assert_eq!(outliers, 1, "must eject only the 1 true far outlier, got {ins}");
    assert!(
        xmax >= 375.0 && xmax <= 410.0 && ymax >= 235.0 && ymax <= 265.0,
        "must preserve full [10..380, 10..240] sheet without letting 2000 micro-crumbs crop it: {ins}"
    );
}
