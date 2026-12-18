#![cfg(feature = "cli")]

use acadrust::{
    entities::{LwPolyline, LwVertex, Text},
    types::{Vector2, Vector3},
    CadDocument, DxfWriter, EntityType,
};
use serde_json::Value;
use std::path::Path;
use std::process::Command;

fn run_raw(args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"));
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("CADPEEK_") || name.starts_with("MAIYULAO_") {
            cmd.env_remove(key);
        }
    }
    cmd.args(args).output().expect("run maiyulao-cad")
}

fn build_two_sheet_fixture(path: &Path) {
    let mut doc = CadDocument::new();
    for (idx, x0) in [(1, 0.0_f64), (2, 1000.0_f64)] {
        let mut frame = LwPolyline::new();
        frame.is_closed = true;
        frame.add_vertex(LwVertex::new(Vector2::new(x0, 0.0)));
        frame.add_vertex(LwVertex::new(Vector2::new(x0 + 841.0, 0.0)));
        frame.add_vertex(LwVertex::new(Vector2::new(x0 + 841.0, 594.0)));
        frame.add_vertex(LwVertex::new(Vector2::new(x0, 594.0)));
        doc.add_entity(EntityType::LwPolyline(frame))
            .expect("add frame");

        let mut label = Text::new();
        label.value = format!("SHEET-{idx:02}");
        label.insertion_point = Vector3::new(x0 + 100.0, 300.0, 0.0);
        label.height = 12.0;
        label.common.layer = "0".to_string();
        doc.add_entity(EntityType::Text(label)).expect("add label");
    }
    DxfWriter::new(&doc).write_to_file(path).expect("write dxf");
}

#[test]
fn split_frames_uses_dir_and_format_pdf_and_rejects_pdf_file_as_out() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");
    let dxf = dir.path().join("two-sheets.dxf");
    build_two_sheet_fixture(&dxf);
    let dxf_str = dxf.to_str().expect("utf8 path");

    // 1. Default (--split-frames without --format) writes JPEGs only, no combined PDF.
    let jpg_dir = dir.path().join("sheets_jpg");
    let out_jpg = run_raw(&[
        "render",
        dxf_str,
        "-o",
        jpg_dir.to_str().unwrap(),
        "--split-frames",
        "--json",
    ]);
    assert!(
        out_jpg.status.success(),
        "jpg split-frames failed: {}",
        String::from_utf8_lossy(&out_jpg.stderr)
    );
    let val_jpg: Value = serde_json::from_slice(&out_jpg.stdout).expect("json");
    assert!(val_jpg["frame_count"].as_u64().unwrap() >= 1);
    assert!(val_jpg["combined_pdf_path"].is_null());
    assert!(jpg_dir.join("frames.json").is_file());
    assert!(!jpg_dir.join("frames_all.pdf").exists());

    // 2. --split-frames --format pdf writes per-frame PDFs and <out_dir>/frames_all.pdf.
    let pdf_dir = dir.path().join("sheets_pdf");
    let out_pdf = run_raw(&[
        "render",
        dxf_str,
        "-o",
        pdf_dir.to_str().unwrap(),
        "--split-frames",
        "--format",
        "pdf",
        "--json",
    ]);
    assert!(
        out_pdf.status.success(),
        "pdf split-frames failed: {}",
        String::from_utf8_lossy(&out_pdf.stderr)
    );
    let val_pdf: Value = serde_json::from_slice(&out_pdf.stdout).expect("json");
    let combined = val_pdf["combined_pdf_path"]
        .as_str()
        .expect("combined_pdf_path string");
    let combined_path = Path::new(combined);
    assert_eq!(combined_path, pdf_dir.join("frames_all.pdf"));
    let pdf_bytes = std::fs::read(combined_path).expect("read frames_all.pdf");
    assert!(pdf_bytes.starts_with(b"%PDF-"), "expected valid PDF header");
    let items = val_pdf["items"].as_array().expect("items array");
    assert!(!items.is_empty());
    assert!(
        items.iter().all(|it| it["pdf_path"].as_str().is_some()),
        "every frame should have pdf_path: {items:?}"
    );

    // 3. Passing -o out.pdf with --split-frames must error instead of creating a directory named out.pdf.
    let bad_pdf_path = dir.path().join("out.pdf");
    let out_bad = run_raw(&[
        "render",
        dxf_str,
        "-o",
        bad_pdf_path.to_str().unwrap(),
        "--split-frames",
        "--json",
    ]);
    assert!(
        !out_bad.status.success(),
        "expected error when passing .pdf file path to --split-frames"
    );
    assert!(
        !bad_pdf_path.exists(),
        "must not create a directory named out.pdf"
    );
    let err_text = format!(
        "{}{}",
        String::from_utf8_lossy(&out_bad.stdout),
        String::from_utf8_lossy(&out_bad.stderr)
    );
    assert!(
        err_text.contains("InvalidArgs") && err_text.contains("--format pdf"),
        "expected clear hint in error: {err_text}"
    );

    // 4. Unsupported --format png with --split-frames returns InvalidFormat.
    let bad_fmt_dir = dir.path().join("sheets_png");
    let out_bad_fmt = run_raw(&[
        "render",
        dxf_str,
        "-o",
        bad_fmt_dir.to_str().unwrap(),
        "--split-frames",
        "--format",
        "png",
        "--json",
    ]);
    assert!(!out_bad_fmt.status.success());
    let fmt_err = format!(
        "{}{}",
        String::from_utf8_lossy(&out_bad_fmt.stdout),
        String::from_utf8_lossy(&out_bad_fmt.stderr)
    );
    assert!(
        fmt_err.contains("InvalidFormat"),
        "expected InvalidFormat error: {fmt_err}"
    );
}
