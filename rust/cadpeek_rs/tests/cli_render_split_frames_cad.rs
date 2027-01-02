#![cfg(feature = "cli")]

use acadrust::{
    entities::{LwPolyline, LwVertex, Text},
    types::{Vector2, Vector3},
    CadDocument, DxfWriter, EntityType,
};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn run_raw(args: &[&str]) -> Output {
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
    for (idx, x0) in [(1, 0.0_f64), (2, 1200.0_f64)] {
        let mut frame = LwPolyline::new();
        frame.is_closed = true;
        frame.add_vertex(LwVertex::new(Vector2::new(x0, 0.0)));
        frame.add_vertex(LwVertex::new(Vector2::new(x0 + 841.0, 0.0)));
        frame.add_vertex(LwVertex::new(Vector2::new(x0 + 841.0, 594.0)));
        frame.add_vertex(LwVertex::new(Vector2::new(x0, 594.0)));
        doc.add_entity(EntityType::LwPolyline(frame))
            .expect("add frame");

        for (value, dx, y) in [
            (format!("SHEET-{idx:02}"), 200.0, 300.0),
            ("FLOOR PLAN".to_string(), 200.0, 260.0),
            ("SCALE 1:100".to_string(), 400.0, 60.0),
        ] {
            let mut label = Text::new();
            label.value = value;
            label.insertion_point = Vector3::new(x0 + dx, y, 0.0);
            label.height = 15.0;
            label.common.layer = "0".to_string();
            doc.add_entity(EntityType::Text(Box::new(label))).expect("add label");
        }
    }
    DxfWriter::new(&doc).write_to_file(path).expect("write dxf");
}

fn files_with_ext(dir: &Path, ext: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read dir {}: {e}", dir.display()))
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case(ext))
        })
        .collect();
    out.sort();
    out
}

fn read_header(path: &Path) -> (Vec<u8>, Vec<u8>) {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let head = bytes.iter().take(8).copied().collect();
    (head, bytes)
}

fn assert_png(path: &Path) {
    let (head, _) = read_header(path);
    assert!(
        head.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]),
        "{} must be a real PNG: {head:?}",
        path.display()
    );
}

fn assert_dwg(path: &Path) {
    let (head, _) = read_header(path);
    assert!(
        head.starts_with(b"AC10"),
        "{} must be a native DWG (AC10xx header): {head:?}",
        path.display()
    );
}

fn assert_pdf(path: &Path) {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    assert!(
        bytes.starts_with(b"%PDF-"),
        "{} must be a PDF",
        path.display()
    );
}

fn json_items(val: &Value) -> &[Value] {
    val["items"].as_array().expect("items array")
}

fn manifest_items(out_dir: &Path) -> Value {
    serde_json::from_slice(
        &std::fs::read(out_dir.join("frames.json")).expect("read out_dir/frames.json"),
    )
    .expect("parse frames.json")
}

/// #918: `--split-frames` + `--export-cad-dir` must follow the same output plan as plain
/// `--split-frames` (PNG stays PNG, PDF is per-frame + frames_all.pdf regardless of whether
/// the output directory pre-exists) with physical CAD files as extra artifacts.
#[test]
fn split_frames_with_export_cad_dir_uses_unified_output_plan() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");
    let dxf = dir.path().join("two-sheets.dxf");
    build_two_sheet_fixture(&dxf);
    let dxf_s = dxf.to_str().expect("utf8 path");

    // 1. --format png + --export-cad-dir into fresh directories: real PNGs (never JPEG) + DWGs.
    let png_out = dir.path().join("png-out");
    let cad_a = dir.path().join("cad-a");
    let out_png = run_raw(&[
        "render",
        dxf_s,
        "-o",
        png_out.to_str().unwrap(),
        "--split-frames",
        "--format",
        "png",
        "--export-cad-dir",
        cad_a.to_str().unwrap(),
        "--json",
    ]);
    assert!(
        out_png.status.success(),
        "png split-frames+cad failed: {}",
        String::from_utf8_lossy(&out_png.stderr)
    );
    let val_png: Value = serde_json::from_slice(&out_png.stdout).expect("json");
    assert_eq!(val_png["out_dir"], png_out.to_str().unwrap(), "{val_png}");
    let items = json_items(&val_png);
    assert_eq!(items.len(), 2, "{val_png}");
    assert!(
        items
            .iter()
            .all(|it| it["png_path"].as_str().is_some() && it["jpg_path"].is_null()),
        "every frame must be PNG, not JPEG: {items:?}"
    );
    assert!(
        items.iter().all(|it| it["cad_path"].as_str().is_some()),
        "every frame must carry cad_path: {items:?}"
    );
    let pngs = files_with_ext(&png_out, "png");
    assert_eq!(pngs.len(), 2, "expected 2 per-frame PNGs: {pngs:?}");
    for p in &pngs {
        assert_png(p);
    }
    let jpgs = files_with_ext(&png_out, "jpg");
    assert!(jpgs.is_empty(), "PNG mode must not write JPEG files: {jpgs:?}");
    let dwgs = files_with_ext(&cad_a, "dwg");
    assert_eq!(dwgs.len(), 2, "expected 2 per-frame DWGs: {dwgs:?}");
    for p in &dwgs {
        assert_dwg(p);
    }
    // The canonical manifest reflects both artifacts.
    let manifest = manifest_items(&png_out);
    assert!(
        manifest["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|it| it["png_path"].is_string() && it["cad_path"].is_string()),
        "out_dir/frames.json must include cad_path: {manifest}"
    );

    // 2. --format pdf + --export-cad-dir into a non-existent output directory:
    //    out is a directory with per-frame PDFs + frames_all.pdf (not an extension-less file).
    let pdf_out = dir.path().join("pdf-out");
    let cad_b = dir.path().join("cad-b");
    let out_pdf = run_raw(&[
        "render",
        dxf_s,
        "-o",
        pdf_out.to_str().unwrap(),
        "--split-frames",
        "--format",
        "pdf",
        "--export-cad-dir",
        cad_b.to_str().unwrap(),
        "--json",
    ]);
    assert!(
        out_pdf.status.success(),
        "pdf split-frames+cad failed: {}",
        String::from_utf8_lossy(&out_pdf.stderr)
    );
    let val_pdf: Value = serde_json::from_slice(&out_pdf.stdout).expect("json");
    assert!(pdf_out.is_dir(), "out must be a directory: {pdf_out:?}");
    assert_eq!(
        val_pdf["combined_pdf_path"].as_str(),
        Some(pdf_out.join("frames_all.pdf").to_str().unwrap()),
        "{val_pdf}"
    );
    assert_pdf(&pdf_out.join("frames_all.pdf"));
    let items = json_items(&val_pdf);
    assert_eq!(items.len(), 2, "{val_pdf}");
    assert!(
        items.iter().all(|it| it["pdf_path"].as_str().is_some()),
        "every frame must have a per-frame pdf_path: {items:?}"
    );
    assert_eq!(
        files_with_ext(&pdf_out, "pdf").len(),
        3,
        "expected 2 per-frame PDFs + frames_all.pdf"
    );
    assert_eq!(files_with_ext(&cad_b, "dwg").len(), 2);
    for p in files_with_ext(&cad_b, "dwg") {
        assert_dwg(&p);
    }

    // 3. Same PDF plan when the output directory already exists.
    let exists = dir.path().join("exists");
    std::fs::create_dir_all(&exists).expect("pre-create output dir");
    let cad_c = dir.path().join("cad-c");
    let out_pdf2 = run_raw(&[
        "render",
        dxf_s,
        "-o",
        exists.to_str().unwrap(),
        "--split-frames",
        "--format",
        "pdf",
        "--export-cad-dir",
        cad_c.to_str().unwrap(),
        "--json",
    ]);
    assert!(
        out_pdf2.status.success(),
        "existing-dir split-frames+cad failed: {}",
        String::from_utf8_lossy(&out_pdf2.stderr)
    );
    let val_pdf2: Value = serde_json::from_slice(&out_pdf2.stdout).expect("json");
    assert_eq!(
        val_pdf2["combined_pdf_path"].as_str(),
        Some(exists.join("frames_all.pdf").to_str().unwrap()),
        "{val_pdf2}"
    );
    assert_pdf(&exists.join("frames_all.pdf"));
    assert_eq!(
        files_with_ext(&exists, "pdf").len(),
        3,
        "existing dir must get the same 2 per-frame PDFs + frames_all.pdf"
    );
    assert_eq!(files_with_ext(&cad_c, "dwg").len(), 2);
}

/// #918: invalid `--format` / `--cad-format` must be rejected before any output is written,
/// even when `--export-cad-dir` is present.
#[test]
fn split_frames_with_export_cad_dir_rejects_invalid_formats_before_writing() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");
    let dxf = dir.path().join("two-sheets.dxf");
    build_two_sheet_fixture(&dxf);
    let dxf_s = dxf.to_str().expect("utf8 path");

    let invalid_out = dir.path().join("invalid");
    let cad_d = dir.path().join("cad-d");
    let out_bad_fmt = run_raw(&[
        "render",
        dxf_s,
        "-o",
        invalid_out.to_str().unwrap(),
        "--split-frames",
        "--format",
        "bogus",
        "--export-cad-dir",
        cad_d.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(
        out_bad_fmt.status.code(),
        Some(2),
        "invalid --format must exit 2: {}",
        String::from_utf8_lossy(&out_bad_fmt.stderr)
    );
    let err_json: Value = serde_json::from_slice(&out_bad_fmt.stdout).expect("json error");
    assert_eq!(err_json["ok"], false, "{err_json}");
    assert_eq!(err_json["error_code"], "INVALID_ARGS", "{err_json}");
    assert!(!invalid_out.exists(), "no raster output may be written");
    assert!(!cad_d.exists(), "no CAD output may be written");

    let invalid_cad_out = dir.path().join("invalid-cad");
    let cad_e = dir.path().join("cad-e");
    let out_bad_cad = run_raw(&[
        "render",
        dxf_s,
        "-o",
        invalid_cad_out.to_str().unwrap(),
        "--split-frames",
        "--format",
        "png",
        "--export-cad-dir",
        cad_e.to_str().unwrap(),
        "--cad-format",
        "bogus",
        "--json",
    ]);
    assert_eq!(
        out_bad_cad.status.code(),
        Some(2),
        "invalid --cad-format must exit 2: {}",
        String::from_utf8_lossy(&out_bad_cad.stderr)
    );
    let err_json: Value = serde_json::from_slice(&out_bad_cad.stdout).expect("json error");
    assert_eq!(err_json["ok"], false, "{err_json}");
    assert_eq!(err_json["error_code"], "INVALID_ARGS", "{err_json}");
    assert!(!invalid_cad_out.exists(), "no raster output may be written");
    assert!(!cad_e.exists(), "no CAD output may be written");

    let existing_file = dir.path().join("cad-regular-file");
    std::fs::write(&existing_file, b"occupied").expect("write regular file");
    let refused_out = dir.path().join("refused-out");
    let out_bad_dir = run_raw(&[
        "render",
        dxf_s,
        "-o",
        refused_out.to_str().unwrap(),
        "--split-frames",
        "--format",
        "pdf",
        "--export-cad-dir",
        existing_file.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(
        out_bad_dir.status.code(),
        Some(2),
        "non-directory --export-cad-dir must exit 2: {}",
        String::from_utf8_lossy(&out_bad_dir.stderr)
    );
    let err_json: Value = serde_json::from_slice(&out_bad_dir.stdout).expect("json error");
    assert_eq!(err_json["ok"], false, "{err_json}");
    assert_eq!(err_json["error_code"], "INVALID_ARGS", "{err_json}");
    assert!(!refused_out.exists(), "no split output may be written when export-cad-dir fails validation");
}

fn build_paperspace_two_sheet_fixture(path: &Path, oblique_first: bool) {
    use acadrust::entities::{Line, Viewport};

    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;
    for object in doc.objects.values_mut() {
        if let acadrust::objects::ObjectType::Layout(layout) = object {
            layout.plot_paper_units = 1;
        }
    }
    doc.header.show_model_space = false;
    for (idx, ratio) in [100.0_f64, 50.0_f64].into_iter().enumerate() {
        let x = idx as f64 * 1000.0;
        let mx = idx as f64 * 100_000.0;
        let line = Line::from_coords(mx - 10_000.0, 0.0, 0.0, mx + 10_000.0, 0.0, 0.0);
        doc.add_entity(EntityType::Line(line)).unwrap();
        let mut frame = LwPolyline::from_points(vec![
            Vector2::new(x, 0.0),
            Vector2::new(x + 841.0, 0.0),
            Vector2::new(x + 841.0, 594.0),
            Vector2::new(x, 594.0),
        ]);
        frame.close();
        doc.add_entity_to_layout(EntityType::LwPolyline(frame), "Layout1")
            .unwrap();
        for (y, val) in [(20.0, "1:100"), (45.0, "PLAN"), (70.0, "SHEET")] {
            let mut label = Text::new();
            label.insertion_point = Vector3::new(x + 620.0, y, 0.0);
            label.height = 10.0;
            label.value = val.into();
            doc.add_entity_to_layout(EntityType::Text(Box::new(label)), "Layout1")
                .unwrap();
        }
        let mut vp = Viewport::new();
        vp.id = 2 + idx as i16;
        vp.dxf_status = Some(1);
        vp.center = Vector3::new(x + 420.0, 300.0, 0.0);
        vp.height = 400.0;
        vp.width = 600.0;
        vp.view_center = Vector3::ZERO;
        vp.view_target = Vector3::new(mx, 0.0, 0.0);
        vp.view_direction = Vector3::UNIT_Z;
        vp.view_height = vp.height * ratio;
        if oblique_first && idx == 0 {
            vp.view_direction = Vector3::new(1.0, 0.0, 1.0);
        }
        doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), "Layout1")
            .unwrap();
    }
    DxfWriter::new(&doc).write_to_file(path).unwrap();
}

/// #918 + #922: `--split-frames --format pdf --export-cad-dir` preserves isolated PaperSpace
/// viewports/models per DWG, syncs both manifests, and fails non-zero with `"ok": false` on
/// partial CAD failure while retaining valid siblings.
#[test]
fn split_frames_pdf_with_export_cad_dir_isolates_paperspace_and_reports_partial_failures() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");

    // 1. Planar PaperSpace sheets preserve their isolated viewport + model line.
    let ok_dxf = dir.path().join("paper-ok.dxf");
    build_paperspace_two_sheet_fixture(&ok_dxf, false);
    let out_dir = dir.path().join("pdf-ok");
    let cad_dir = dir.path().join("cad-ok");
    let ok_res = run_raw(&[
        "render",
        ok_dxf.to_str().unwrap(),
        "--layout",
        "Layout1",
        "-o",
        out_dir.to_str().unwrap(),
        "--split-frames",
        "--format",
        "pdf",
        "--export-cad-dir",
        cad_dir.to_str().unwrap(),
        "--json",
    ]);
    assert!(
        ok_res.status.success(),
        "paperspace split-frames pdf+cad failed: {}",
        String::from_utf8_lossy(&ok_res.stderr)
    );
    let ok_manifest: Value =
        serde_json::from_slice(&std::fs::read(out_dir.join("frames.json")).unwrap()).unwrap();
    let cad_manifest: Value =
        serde_json::from_slice(&std::fs::read(cad_dir.join("frames.json")).unwrap()).unwrap();
    assert_eq!(ok_manifest["ok"], true);
    assert_eq!(ok_manifest, cad_manifest);
    assert_pdf(&out_dir.join("frames_all.pdf"));
    let items = ok_manifest["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    for (i, item) in items.iter().enumerate() {
        let dwg_p = Path::new(item["cad_path"].as_str().unwrap());
        assert_dwg(dwg_p);
        assert_pdf(Path::new(item["pdf_path"].as_str().unwrap()));
        let doc = acadrust::DwgReader::from_file(dwg_p).unwrap().read().unwrap();
        let views: Vec<_> = doc
            .entities()
            .filter_map(|e| match e {
                EntityType::Viewport(v) if v.id >= 2 => Some(v),
                _ => None,
            })
            .collect();
        assert_eq!(views.len(), 1, "frame {i} should keep 1 floating viewport");
        let model = &doc.block_records.get("*Model_Space").unwrap().entity_handles;
        assert_eq!(model.len(), 1, "frame {i} should keep 1 model entity");
        let Some(EntityType::Line(line)) = doc.get_entity(model[0]) else {
            panic!("missing model line");
        };
        assert_eq!(line.start.x, views[0].view_target.x - 10_000.0);
        assert_eq!(line.start.x, i as f64 * 100_000.0 - 10_000.0);
    }

    // 2. Oblique viewport on frame 0 fails CAD export -> non-zero exit + ok:false in BOTH manifests.
    let fail_dxf = dir.path().join("paper-oblique.dxf");
    build_paperspace_two_sheet_fixture(&fail_dxf, true);
    let fail_out = dir.path().join("pdf-partial");
    let fail_cad = dir.path().join("cad-partial");
    let partial = run_raw(&[
        "render",
        fail_dxf.to_str().unwrap(),
        "--layout",
        "Layout1",
        "-o",
        fail_out.to_str().unwrap(),
        "--split-frames",
        "--format",
        "pdf",
        "--export-cad-dir",
        fail_cad.to_str().unwrap(),
        "--json",
    ]);
    assert!(
        !partial.status.success(),
        "partial CAD failure must exit non-zero"
    );
    let out_m: Value =
        serde_json::from_slice(&std::fs::read(fail_out.join("frames.json")).unwrap()).unwrap();
    let cad_m: Value =
        serde_json::from_slice(&std::fs::read(fail_cad.join("frames.json")).unwrap()).unwrap();
    assert_eq!(out_m["ok"], false, "{out_m}");
    assert_eq!(cad_m["ok"], false, "{cad_m}");
    assert_eq!(out_m, cad_m);
    assert!(out_m["items"][0]["cad_path"].is_null());
    assert!(out_m["items"][0]["error"].as_str().unwrap().contains("viewport"));
    assert_dwg(Path::new(out_m["items"][1]["cad_path"].as_str().unwrap()));
    assert_pdf(&fail_out.join("frames_all.pdf"));
}

/// #1092: a directory in a per-sheet file slot fails at write time, after preflight.
/// Keep successful siblings and finish any requested CAD exports before returning the error.
#[test]
fn split_frame_write_failures_reach_the_manifest_and_cli() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    let dxf = dir.path().join("two-sheets.dxf");
    build_two_sheet_fixture(&dxf);
    let cad = dir.path().join("cad");
    let render = |out: &Path, format: &str, with_cad: bool| {
        let mut args = vec![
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
        ];
        if with_cad {
            args.extend(["--export-cad-dir", cad.to_str().unwrap()]);
        }
        run_raw(&args)
    };

    // Discover the output stems from a successful run, independent of label extraction.
    let base = dir.path().join("base");
    let control = render(&base, "pdf", false);
    assert!(control.status.success(), "{control:?}");
    let reference = manifest_items(&base);
    assert_eq!(reference["ok"], true);
    assert_eq!(json_items(&reference).len(), 2);

    for (format, blocked, with_cad) in [("jpg", 2, false), ("png", 1, true), ("pdf", 1, false)] {
        let out = dir.path().join(format);
        for item in json_items(&reference).iter().take(blocked) {
            let name = Path::new(item["pdf_path"].as_str().unwrap())
                .file_name()
                .unwrap();
            std::fs::create_dir_all(out.join(name).with_extension(format)).unwrap();
        }
        let result = render(&out, format, with_cad);
        let manifest = manifest_items(&out);
        assert_eq!(manifest["ok"], false, "{format}: {manifest}");
        assert_eq!(result.status.code(), Some(1), "{format}: {result:?}");
        let response: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(response["ok"], false);
        assert_eq!(response["error_code"], "RUNTIME_ERROR");
        assert!(response["message"]
            .as_str()
            .unwrap()
            .contains("frames.json"));
        let items = json_items(&manifest);
        assert_eq!(items.len(), 2);
        let key = format!("{format}_path");
        for (i, item) in items.iter().enumerate() {
            if i < blocked {
                assert!(item[&key].is_null());
                assert!(item["error"].as_str().unwrap().contains(format));
            } else {
                assert!(item["error"].is_null());
                assert!(Path::new(item[&key].as_str().unwrap()).is_file());
            }
            if with_cad {
                assert_dwg(Path::new(item["cad_path"].as_str().unwrap()));
            }
        }
        if with_cad {
            assert_eq!(manifest, manifest_items(&cad));
        }
        if format == "pdf" {
            assert_pdf(&out.join("frames_all.pdf"));
        }
    }
}

/// The combined target passes directory preflight but publishing would overwrite
/// the input. Individual sheets are valid and should still be in the manifest.
#[test]
fn required_combined_pdf_failure_preserves_the_source_and_sheets() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    let dxf = dir.path().join("two-sheets.dxf");
    build_two_sheet_fixture(&dxf);
    let pdf = dir.path().join("frames_all.pdf");
    let make_pdf = run_raw(&["render", dxf.to_str().unwrap(), "-o", pdf.to_str().unwrap()]);
    assert!(make_pdf.status.success(), "{make_pdf:?}");
    let original = std::fs::read(&pdf).unwrap();

    let result = run_raw(&[
        "render",
        pdf.to_str().unwrap(),
        "--split-frames",
        "--format",
        "pdf",
        "-o",
        dir.path().to_str().unwrap(),
        "--max-px",
        "300",
        "--json",
    ]);
    assert_eq!(std::fs::read(&pdf).unwrap(), original);
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    let response: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(response["error_code"], "RUNTIME_ERROR");
    assert!(response["message"]
        .as_str()
        .unwrap()
        .contains("frames_all.pdf"));
    let manifest = manifest_items(dir.path());
    assert_eq!(manifest["ok"], false);
    assert!(manifest["combined_pdf_path"].is_null());
    let reason = manifest["pdf_degraded_reasons"][0].as_str().unwrap();
    assert!(
        reason.contains("frames_all.pdf") && reason.contains("overwrite"),
        "{reason}"
    );
    assert!(!json_items(&manifest).is_empty());
    for item in json_items(&manifest) {
        assert!(item["error"].is_null());
        assert_pdf(Path::new(item["pdf_path"].as_str().unwrap()));
    }
}

/// A custom combined destination makes the legacy frames_all.pdf copy optional.
#[test]
fn custom_pdf_does_not_require_a_default_combined_copy() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    let dxf = dir.path().join("two-sheets.dxf");
    build_two_sheet_fixture(&dxf);
    let sheets = dir.path().join("sheets");
    std::fs::create_dir_all(sheets.join("frames_all.pdf")).unwrap();
    let custom = dir.path().join("custom.pdf");
    let outcome = _rust_core::batch_frames::export_frames_unified_rs(
        dxf.to_str().unwrap(),
        "Model",
        false,
        sheets.to_str(),
        custom.to_str(),
        "light",
        300,
        100,
        None,
        None,
        false,
        None,
    )
    .unwrap();
    assert!(outcome.ok);
    assert_eq!(outcome.combined_pdf_path.as_deref(), custom.to_str());
    assert_pdf(&custom);
    assert_eq!(manifest_items(&sheets)["ok"], true);
}

/// #1295: an AC1021 sheet whose viewports show recomposed annotative MTEXT
/// (`is_annotative` set in memory, `AcadAnnotative` XDATA on disk) must split
/// to DXF and DWG. A DXF or pre-R2018 DWG reread has no inline flag, so the
/// verifier has to compare the annotation the file carries, not the bit.
#[test]
fn paper_space_split_keeps_annotative_mtext_in_dxf_and_dwg() {
    use acadrust::{DwgReader, DxfReader, Handle};
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join(
        "../../tests/fixtures/annotations/architectural_-_annotation_scaling_and_multileaders.dwg",
    );
    let source = DwgReader::from_file(&src).unwrap().read().unwrap();
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");
    for format in ["dxf", "dwg"] {
        let out = dir.path().join(format!("out-{format}"));
        let cad = dir.path().join(format!("cad-{format}"));
        let run = run_raw(&[
            "render",
            src.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
            "--split-frames",
            "--layout",
            "SECTIONS AND DETAILS",
            "--export-cad-dir",
            cad.to_str().unwrap(),
            "--cad-format",
            format,
        ]);
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert!(run.status.success(), "{format}: {stderr}");
        assert!(!stderr.contains("LOSSY_WRITE_REFUSED"), "{format}: {stderr}");
        let files = files_with_ext(&cad, format);
        assert_eq!(files.len(), 1, "{format}: {files:?}");
        let saved = if format == "dxf" {
            DxfReader::from_file(&files[0]).unwrap().read().unwrap()
        } else {
            assert_dwg(&files[0]);
            DwgReader::from_file(&files[0]).unwrap().read().unwrap()
        };
        // Every top-level MTEXT in the fixture's model space (`query
        // --layout Model --type MTEXT` lists exactly these five: C25/C27 on
        // `Dim`, 3454/3679/5D32 on `Mleader`). All carry `AcadAnnotative`
        // XDATA, and the SECTIONS AND DETAILS viewports select each one, so
        // each was refused as lost before the fix. Handles are fixed by the
        // sample file; recheck them if the fixture is replaced.
        for id in [0xc25_u64, 0xc27, 0x3454, 0x3679, 0x5d32] {
            let h = Handle::new(id);
            let (Some(EntityType::MText(a)), Some(EntityType::MText(b))) =
                (source.get_entity(h), saved.get_entity(h))
            else {
                panic!("{format}: MTEXT {id:X} missing from the split")
            };
            assert_eq!(a.value, b.value, "{format}: {id:X}");
            assert!(
                b.common.extended_data.get_record("AcadAnnotative").is_some(),
                "{format}: {id:X} lost its annotative XDATA"
            );
        }
    }
}
