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

    // 4. --split-frames --format png writes lossless PNGs per frame with png_path set in manifest.
    let png_dir = dir.path().join("sheets_png");
    let out_png = run_raw(&[
        "render",
        dxf_str,
        "-o",
        png_dir.to_str().unwrap(),
        "--split-frames",
        "--format",
        "png",
        "--json",
    ]);
    assert!(
        out_png.status.success(),
        "png split-frames failed: {}",
        String::from_utf8_lossy(&out_png.stderr)
    );
    let val_png: Value = serde_json::from_slice(&out_png.stdout).expect("png json");
    assert!(val_png["combined_pdf_path"].is_null());
    let png_items = val_png["items"].as_array().expect("png items array");
    assert!(!png_items.is_empty());
    for item in png_items {
        assert!(item["jpg_path"].is_null(), "jpg_path should be null for --format png");
        let p = Path::new(item["png_path"].as_str().expect("png_path string"));
        assert!(p.extension().is_some_and(|e| e == "png"), "{p:?}");
        let bytes = std::fs::read(p).expect("read split-frame png");
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"), "expected PNG header for {p:?}");
    }
    assert!(png_dir.join("frames.json").is_file());
    assert!(!png_dir.join("frames_all.pdf").exists());

    // 5. Unsupported --format webp with --split-frames returns InvalidFormat.
    let bad_fmt_dir = dir.path().join("sheets_webp");
    let out_bad_fmt = run_raw(&[
        "render",
        dxf_str,
        "-o",
        bad_fmt_dir.to_str().unwrap(),
        "--split-frames",
        "--format",
        "webp",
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

#[test]
fn split_frames_rejects_directory_at_expected_file_before_writing_artifacts() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");
    let dxf = dir.path().join("two-sheets.dxf");
    build_two_sheet_fixture(&dxf);

    let run = |out: &Path, format: &str| {
        run_raw(&[
            "render",
            dxf.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
            "--split-frames",
            "--format",
            format,
            "--max-px",
            "300",
            "--json",
        ])
    };

    for (out_name, target_name, format) in [
        ("blocked_jpg", "frames.json", "jpg"),
        ("blocked_png", "frames.json", "png"),
        ("blocked_pdf_manifest", "frames.json", "pdf"),
        ("blocked_pdf_combined", "frames_all.pdf", "pdf"),
    ] {
        let out = dir.path().join(out_name);
        let target = out.join(target_name);
        std::fs::create_dir_all(&target).expect("blocked output path");
        let keep = target.join("keep.txt");
        std::fs::write(&keep, b"preserve").expect("existing file");
        let res = run(&out, format);
        let written: Vec<_> = std::fs::read_dir(&out)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(written, [std::ffi::OsString::from(target_name)]);
        assert_eq!(std::fs::read(&keep).unwrap(), b"preserve");
        assert!(!res.status.success(), "unexpected success: {res:?}");
        let err: Value = serde_json::from_slice(&res.stdout).expect("error json");
        assert_eq!(err["error_code"], "INVALID_ARGS", "{err}");
        assert!(
            err["message"].as_str().unwrap().contains(target_name),
            "{err}"
        );
    }

    // JPG does not reserve the combined PDF name; an ordinary old manifest can be updated.
    let jpg = dir.path().join("jpg_only");
    std::fs::create_dir_all(jpg.join("frames_all.pdf")).unwrap();
    std::fs::write(jpg.join("frames.json"), b"old manifest").unwrap();
    let jpg_out = run(&jpg, "jpg");
    assert!(jpg_out.status.success(), "{jpg_out:?}");
    let jpg_result: Value = serde_json::from_slice(&jpg_out.stdout).expect("jpg result");
    assert_eq!(jpg_result["ok"], true);
    assert!(jpg_result["combined_pdf_path"].is_null());
    assert!(jpg.join("frames_all.pdf").is_dir());
    let manifest: Value = serde_json::from_slice(&std::fs::read(jpg.join("frames.json")).unwrap())
        .expect("replaced manifest");
    assert!(manifest["frame_count"].as_u64().unwrap() >= 1);
    assert_eq!(manifest["frame_count"], jpg_result["frame_count"]);

    let pdf = dir.path().join("pdf_overwrite");
    std::fs::create_dir(&pdf).unwrap();
    std::fs::write(pdf.join("frames.json"), b"old manifest").unwrap();
    std::fs::write(pdf.join("frames_all.pdf"), b"old pdf").unwrap();
    let pdf_out = run(&pdf, "pdf");
    assert!(pdf_out.status.success(), "{pdf_out:?}");
    let combined = std::fs::read(pdf.join("frames_all.pdf")).unwrap();
    assert!(combined.starts_with(b"%PDF-"));
}
