#![cfg(feature = "cli")]

use acadrust::{
    entities::{Circle, LwPolyline, LwVertex, Text},
    types::{Vector2, Vector3},
    CadDocument, DxfReader, DxfWriter, EntityType,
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
        doc.add_entity(EntityType::Text(Box::new(label))).expect("add label");
    }
    DxfWriter::new(&doc).write_to_file(path).expect("write dxf");
}

/// Issue #917 fixture: three identical A1 frames whose text counts follow `counts`.
fn build_sheet_row_fixture(path: &Path, counts: &[usize]) {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;
    for (i, &n) in counts.iter().enumerate() {
        let x0 = i as f64 * 1000.0;
        let mut frame = LwPolyline::new();
        frame.is_closed = true;
        frame.add_vertex(LwVertex::new(Vector2::new(x0, 0.0)));
        frame.add_vertex(LwVertex::new(Vector2::new(x0 + 841.0, 0.0)));
        frame.add_vertex(LwVertex::new(Vector2::new(x0 + 841.0, 594.0)));
        frame.add_vertex(LwVertex::new(Vector2::new(x0, 594.0)));
        doc.add_entity(EntityType::LwPolyline(frame)).expect("add frame");
        doc.add_entity(EntityType::Circle(Circle::from_coords(
            x0 + 350.0,
            150.0,
            0.0,
            25.0 * (i as f64 + 1.0),
        )))
        .expect("add circle");
        for j in 0..n {
            let mut label = Text::new();
            label.value = if j == 0 {
                format!("SHEET-0{}", i + 1)
            } else {
                format!("PLAN-{j}")
            };
            label.insertion_point = Vector3::new(x0 + 100.0, 300.0 + j as f64 * 45.0, 0.0);
            label.height = 24.0;
            label.common.layer = "0".to_string();
            doc.add_entity(EntityType::Text(Box::new(label))).expect("add label");
        }
    }
    DxfWriter::new(&doc).write_to_file(path).expect("write dxf");
}

#[test]
fn split_frames_keeps_sparse_sheets_in_pdf_and_standalone_cad() {
    for counts in [[3usize, 2, 3], [2, 3, 2], [1, 1, 1]] {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");
        let dxf = dir.path().join("three.dxf");
        build_sheet_row_fixture(&dxf, &counts);
        let sheets = dir.path().join("sheets");
        let cad = dir.path().join("cad");
        let out = run_raw(&[
            "render",
            dxf.to_str().unwrap(),
            "--split-frames",
            "--format",
            "pdf",
            "-o",
            sheets.to_str().unwrap(),
            "--json",
        ]);
        assert!(
            out.status.success(),
            "{counts:?}: split failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let val: Value = serde_json::from_slice(&out.stdout).expect("json");
        assert_eq!(val["frame_count"], 3, "{counts:?}: {val}");
        assert_eq!(val["total_frames_detected"], 3, "{counts:?}: {val}");
        assert!(val.get("frame_review_candidates").is_none(), "{counts:?}: {val}");
        let items = val["items"].as_array().expect("items array");
        assert_eq!(items.len(), 3, "{counts:?}");
        for (i, item) in items.iter().enumerate() {
            let bbox = item["bbox"].as_array().expect("bbox");
            assert_eq!(bbox[0].as_f64().unwrap(), i as f64 * 1000.0, "{counts:?}: {item}");
            assert_eq!(item["text_count"], counts[i], "{counts:?}: {item}");
            assert!(item["pdf_path"].as_str().is_some(), "{counts:?}: {item}");
        }
        assert!(sheets.join("frames_all.pdf").is_file(), "{counts:?}");

        // `render` always requires `-o`; a pure CAD split writes into that directory.
        let out_cad = run_raw(&[
            "render",
            dxf.to_str().unwrap(),
            "-o",
            cad.to_str().unwrap(),
            "--export-cad-dir",
            cad.to_str().unwrap(),
            "--cad-format",
            "dxf",
            "--json",
        ]);
        assert!(
            out_cad.status.success(),
            "{counts:?}: export-cad-dir failed: {}",
            String::from_utf8_lossy(&out_cad.stderr)
        );
        let val_cad: Value = serde_json::from_slice(&out_cad.stdout).expect("cad json");
        assert_eq!(val_cad["frame_count"], 3, "{counts:?}: {val_cad}");

        // Each standalone CAD sheet re-opens with exactly its own label at its own place.
        let mut seen: Vec<String> = Vec::new();
        for entry in std::fs::read_dir(&cad).expect("cad dir") {
            let p = entry.unwrap().path();
            if !p.extension().is_some_and(|e| e == "dxf") {
                continue;
            }
            let doc = DxfReader::from_file(&p).unwrap().read().unwrap();
            let labels: Vec<(String, f64)> = doc
                .entities()
                .filter_map(|e| match e {
                    EntityType::Text(t) if t.value.starts_with("SHEET-") => {
                        Some((t.value.clone(), t.insertion_point.x))
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(labels.len(), 1, "{counts:?}: {p:?} labels {labels:?}");
            let (label, x) = &labels[0];
            let n: f64 = label["SHEET-0".len()..].parse().expect("sheet number");
            assert_eq!(*x, (n - 1.0) * 1000.0 + 100.0, "{counts:?}: {p:?}");
            seen.push(label.clone());
        }
        seen.sort();
        assert_eq!(seen, ["SHEET-01", "SHEET-02", "SHEET-03"], "{counts:?}");
    }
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

fn split_into(input: &Path, out: &Path, format: &str) -> Value {
    run_json(&[
        "render",
        input.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
        "--split-frames",
        "--format",
        format,
        "--max-px",
        "300",
        "--json",
    ])
}

#[test]
fn split_frames_reexport_removes_only_superseded_outputs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join(".git")).unwrap();
    let two = root.join("two.dxf");
    let one = root.join("one.dxf");
    build_sheet_row_fixture(&two, &[3, 3]);
    build_sheet_row_fixture(&one, &[3]);
    let out = root.join("sheets");
    let pdf = split_into(&two, &out, "pdf");
    assert_eq!(pdf["frame_count"], 2);
    let mut stale = vec![out.join("frames_all.pdf")];
    for item in pdf["items"].as_array().unwrap() {
        stale.push(Path::new(item["pdf_path"].as_str().unwrap()).to_owned());
    }
    stale.push(Path::new(pdf["items"][1]["jpg_path"].as_str().unwrap()).to_owned());
    assert!(stale.iter().all(|p| p.is_file()));
    let keep = out.join("frame_02_notes.pdf");
    std::fs::write(&keep, b"user").unwrap();

    let jpg = split_into(&one, &out, "jpg");
    assert_eq!(jpg["frame_count"], 1);
    assert!(stale.iter().all(|p| !p.exists()), "{stale:?}");
    let raster = Path::new(jpg["items"][0]["jpg_path"].as_str().unwrap());
    assert!(raster.is_file());
    for _ in 0..2 {
        let png = split_into(&one, &out, "png");
        assert!(!raster.exists());
        assert!(Path::new(png["items"][0]["png_path"].as_str().unwrap()).is_file());
    }
    assert_eq!(std::fs::read(keep).unwrap(), b"user");
}

#[test]
fn split_frames_reexport_recognizes_the_same_directory_through_dot_dot() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join(".git")).unwrap();
    std::fs::create_dir(root.join("parent")).unwrap();
    let input = root.join("sheet.dxf");
    build_sheet_row_fixture(&input, &[3]);
    let out = root.join("sheets");
    let first = split_into(&input, &root.join("parent/../sheets"), "pdf");
    let stale = Path::new(first["items"][0]["pdf_path"].as_str().unwrap());
    assert!(stale.is_file());
    let next = split_into(&input, &out, "jpg");
    assert!(!stale.exists() && !out.join("frames_all.pdf").exists());
    assert!(Path::new(next["items"][0]["jpg_path"].as_str().unwrap()).is_file());
    assert!(next.get("previous_outputs").is_none(), "{next}");
}

#[cfg(unix)]
#[test]
fn split_frames_reexport_distinguishes_case_only_names_by_file_identity() {
    use std::fs;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join(".git")).unwrap();
    let input = root.join("sheet.dxf");
    build_sheet_row_fixture(&input, &[3]);
    let out = root.join("sheets");
    let first = split_into(&input, &out, "jpg");
    let current = Path::new(first["items"][0]["jpg_path"].as_str().unwrap());
    let upper = out.join("frame_01_SHEET.jpg");
    assert_eq!(current, out.join("frame_01_sheet.jpg"));
    let case_sensitive = !upper.exists();
    // Model an earlier sheet numbered SHEET, then export the unnumbered sheet again.
    if case_sensitive {
        fs::rename(current, &upper).unwrap();
    }
    let manifest = out.join("frames.json");
    let mut old: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    old["items"][0]["drawing_no"] = "SHEET".into();
    old["items"][0]["jpg_path"] = serde_json::json!(upper);
    fs::write(&manifest, serde_json::to_vec(&old).unwrap()).unwrap();
    let next = split_into(&input, &out, "jpg");
    assert!(current.is_file());
    assert_eq!(upper.exists(), !case_sensitive);
    assert!(next.get("previous_outputs").is_none(), "{next}");
}

#[test]
fn split_frames_reexport_preserves_foreign_paths_and_reports_blocked_cleanup() {
    use std::fs;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join(".git")).unwrap();
    let input = root.join("two.dxf");
    build_sheet_row_fixture(&input, &[3, 3]);
    let out = root.join("sheets");
    split_into(&input, &out, "jpg");
    let manifest = out.join("frames.json");
    let mut old: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    let local = Path::new(old["items"][0]["jpg_path"].as_str().unwrap()).to_owned();
    let foreign = root.join(local.file_name().unwrap());
    fs::write(&foreign, b"user").unwrap();
    old["items"][0]["jpg_path"] = serde_json::json!(foreign);
    fs::write(&manifest, serde_json::to_vec(&old).unwrap()).unwrap();

    let blocked = Path::new(old["items"][1]["jpg_path"].as_str().unwrap());
    fs::rename(blocked, root.join("saved.jpg")).unwrap();
    fs::create_dir(blocked).unwrap();
    let result = split_into(&input, &out, "png");
    assert_eq!(fs::read(foreign).unwrap(), b"user");
    assert!(local.is_file(), "a foreign path must not authorize deleting its local namesake");
    assert!(blocked.is_dir());
    let saved: Value = serde_json::from_slice(&fs::read(manifest).unwrap()).unwrap();
    for report in [&result, &saved] {
        let previous = &report["previous_outputs"];
        assert_eq!(previous["unverified"], true, "{report}");
        assert_eq!(previous["retained"], serde_json::json!([blocked]), "{report}");
    }
}

fn retained_set(report: &Value) -> std::collections::BTreeSet<String> {
    report["previous_outputs"]["retained"]
        .as_array()
        .map(|paths| paths.iter().map(|p| p.as_str().unwrap().to_owned()).collect())
        .unwrap_or_default()
}

#[test]
fn split_frames_failed_reexport_keeps_previous_outputs_until_a_later_success() {
    use std::fs;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join(".git")).unwrap();
    let input = root.join("two.dxf");
    build_sheet_row_fixture(&input, &[3, 3]);
    let out = root.join("sheets");
    let first = split_into(&input, &out, "pdf");
    let mut previous: Vec<String> = vec![first["combined_pdf_path"].as_str().unwrap().to_owned()];
    for item in first["items"].as_array().unwrap() {
        for key in ["jpg_path", "png_path", "pdf_path"] {
            previous.extend(item[key].as_str().map(str::to_owned));
        }
    }
    assert!(previous.len() >= 3, "{first}");

    // Frame 2 cannot be rasterized: a directory occupies its PNG name.
    let frame2 = Path::new(first["items"][1]["pdf_path"].as_str().unwrap());
    let blocker = out.join(format!("{}.png", frame2.file_stem().unwrap().to_str().unwrap()));
    fs::create_dir(&blocker).unwrap();
    let failed = run_raw(&[
        "render",
        input.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
        "--split-frames",
        "--format",
        "png",
        "--max-px",
        "300",
        "--json",
    ]);
    assert!(!failed.status.success(), "{failed:?}");
    let saved: Value = serde_json::from_slice(&fs::read(out.join("frames.json")).unwrap()).unwrap();
    assert_eq!(saved["ok"], false, "{saved}");
    assert!(saved["items"][0]["error"].is_null(), "{saved}");
    assert!(saved["items"][1]["error"].is_string(), "{saved}");
    assert!(Path::new(saved["items"][0]["png_path"].as_str().unwrap()).is_file());
    // Neither the failed frame's last good file nor any other previous output is retired.
    assert!(previous.iter().all(|p| Path::new(p).is_file()), "{previous:?}");
    assert_eq!(retained_set(&saved), previous.iter().cloned().collect(), "{saved}");
    assert!(saved["previous_outputs"].get("unverified").is_none(), "{saved}");

    // The carried-forward list lets the next successful export retire what it supersedes.
    fs::remove_dir(&blocker).unwrap();
    let next = split_into(&input, &out, "png");
    assert_eq!(next["ok"], true, "{next}");
    assert!(previous.iter().all(|p| !Path::new(p).exists()), "{previous:?}");
    assert!(next.get("previous_outputs").is_none(), "{next}");
    for item in next["items"].as_array().unwrap() {
        assert!(Path::new(item["png_path"].as_str().unwrap()).is_file());
    }
}

#[test]
fn split_frames_reexport_retires_only_carried_names_the_exporter_writes() {
    use std::fs;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join(".git")).unwrap();
    let input = root.join("sheet.dxf");
    build_sheet_row_fixture(&input, &[3]);
    let out = root.join("sheets");
    split_into(&input, &out, "jpg");
    let manifest = out.join("frames.json");
    let mut old: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    let ours = out.join("frame_07_old_plan.png");
    let theirs = [
        out.join("notes.txt"),
        out.join("frame_07_old_plan.dwg"),
        out.join("frame_7_old_plan.png"),
        out.join("frame_07_Old Plan.png"),
    ];
    for path in theirs.iter().chain([&ours]) {
        fs::write(path, b"x").unwrap();
    }
    let carried: Vec<_> = theirs.iter().chain([&ours]).collect();
    old["previous_outputs"] = serde_json::json!({ "retained": carried });
    fs::write(&manifest, serde_json::to_vec(&old).unwrap()).unwrap();

    let next = split_into(&input, &out, "jpg");
    assert!(!ours.exists());
    assert!(theirs.iter().all(|p| p.is_file()), "{theirs:?}");
    assert_eq!(next["previous_outputs"]["unverified"], true, "{next}");
    assert!(next["previous_outputs"].get("retained").is_none(), "{next}");
}

#[test]
fn split_frames_cad_export_with_custom_pdf_keeps_frames_all_pdf_owned_for_the_next_reexport() {
    use _rust_core::batch_frames::export_frames_unified_with_cad_rs;
    use std::fs;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join(".git")).unwrap();
    let input = root.join("sheet.dxf");
    build_sheet_row_fixture(&input, &[3]);
    let out = root.join("sheets");
    let custom = root.join("bundle.pdf");
    // The CAD directory is the split directory, so the CAD sync rewrites the primary manifest.
    let res = export_frames_unified_with_cad_rs(
        input.to_str().unwrap(),
        "Model",
        false,
        Some(out.to_str().unwrap()),
        Some(custom.to_str().unwrap()),
        Some(out.to_str().unwrap()),
        "dxf",
        "color",
        300,
        500,
        None,
        None,
        false,
        None,
    )
    .unwrap();
    let all_pdf = out.join("frames_all.pdf");
    assert_eq!(res.combined_pdf_path.as_deref(), custom.to_str());
    assert!(custom.is_file() && all_pdf.is_file());
    let manifest = out.join("frames.json");
    let saved: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    // The out_dir manifest still names the split's own combined PDF as its owner record.
    assert_eq!(saved["combined_pdf_path"].as_str(), all_pdf.to_str(), "{saved}");
    assert!(saved["items"][0]["cad_path"].is_string(), "{saved}");
    let frame_pdf = Path::new(saved["items"][0]["pdf_path"].as_str().unwrap()).to_owned();
    assert!(frame_pdf.is_file());
    let leftovers: Vec<_> = fs::read_dir(&out)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "temp staging files leaked: {leftovers:?}");

    // A raster-only re-export retires frames_all.pdf and never touches the caller's PDF.
    let next = split_into(&input, &out, "jpg");
    assert_eq!(next["ok"], true, "{next}");
    assert!(next.get("previous_outputs").is_none(), "{next}");
    assert!(!all_pdf.exists() && !frame_pdf.exists());
    assert!(custom.is_file());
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

#[derive(PartialEq)]
enum Views {
    Separate,
    Mixed,
    Oblique,
}

fn paper_fixture(path: &Path, views: Views, units: i16) {
    use acadrust::entities::{Line, Viewport};
    let mut doc = CadDocument::new();
    doc.header.insertion_units = units;
    for object in doc.objects.values_mut() {
        if let acadrust::objects::ObjectType::Layout(layout) = object {
            layout.plot_paper_units = 1;
        }
    }
    doc.header.show_model_space = false;
    for (idx, ratio) in [100., 50.].into_iter().enumerate() {
        let x = idx as f64 * 1000.;
        let mx = idx as f64 * 100_000.;
        let line = Line::from_coords(mx - 10000., 0., 0., mx + 10000., 0., 0.);
        doc.add_entity(EntityType::Line(line)).unwrap();
        let mut frame = LwPolyline::from_points(vec![
            Vector2::new(x, 0.),
            Vector2::new(x + 841., 0.),
            Vector2::new(x + 841., 594.),
            Vector2::new(x, 594.),
        ]);
        frame.close();
        doc.add_entity_to_layout(EntityType::LwPolyline(frame), "Layout1")
            .unwrap();
        for (y, val) in [(20., "1:100"), (45., "PLAN"), (70., "SHEET")] {
            let mut text = Text::new();
            text.insertion_point = Vector3::new(x + 620., y, 0.);
            text.height = 10.;
            text.value = val.into();
            doc.add_entity_to_layout(EntityType::Text(Box::new(text)), "Layout1")
                .unwrap();
        }
        let mut vp = Viewport::new();
        vp.id = 2 + idx as i16;
        vp.dxf_status = Some(1);
        vp.center = Vector3::new(x + 420., 300., 0.);
        vp.height = 400.;
        vp.width = 600.;
        vp.view_center = Vector3::ZERO;
        vp.view_target = Vector3::new(mx, 0., 0.);
        vp.view_direction = Vector3::UNIT_Z;
        // A nominal 1:100 label is rounded. Keep the actual fitted transform.
        vp.view_height = vp.height * ratio + if units == 0 { 0.025 } else { 0. };
        if views == Views::Oblique && idx == 0 {
            vp.view_direction = Vector3::new(1., 0., 1.);
        }
        if views == Views::Mixed && idx == 0 {
            let mut detail = vp.clone();
            detail.id = 4;
            detail.view_height /= 2.;
            detail.width /= 2.;
            doc.add_entity_to_layout(EntityType::Viewport(Box::new(detail)), "Layout1")
                .unwrap();
        }
        doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), "Layout1")
            .unwrap();
    }
    DxfWriter::new(&doc).write_to_file(path).unwrap();
}

fn run_json(args: &[&str]) -> Value {
    let out = run_raw(args);
    assert!(
        out.status.success(),
        "{:?}: {} {}",
        args,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn paper_frames_reopen_with_only_their_model_and_pdf_scale() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join(".git")).unwrap();
    let input = root.join("paper.dxf");
    paper_fixture(&input, Views::Separate, 4);
    let split = run_json(&[
        "render",
        input.to_str().unwrap(),
        "--layout",
        "Layout1",
        "--split-frames",
        "-o",
        root.join("pdf").to_str().unwrap(),
        "--format",
        "pdf",
        "--json",
    ]);
    let cad = run_json(&[
        "render",
        input.to_str().unwrap(),
        "--layout",
        "Layout1",
        "--split-frames",
        "-o",
        root.join("thumbs").to_str().unwrap(),
        "--export-cad-dir",
        root.join("cad").to_str().unwrap(),
        "--json",
    ]);
    let items = split["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    for (i, item) in items.iter().enumerate() {
        assert!(item["error"].is_null(), "{item}");
        assert!(cad["items"][i]["error"].is_null(), "{cad}");
        let doc = acadrust::DwgReader::from_file(cad["items"][i]["cad_path"].as_str().unwrap())
            .unwrap()
            .read()
            .unwrap();
        let views: Vec<_> = doc
            .entities()
            .filter_map(|e| match e {
                EntityType::Viewport(v) if v.id >= 2 => Some(v),
                _ => None,
            })
            .collect();
        assert_eq!(views.len(), 1);
        let model = &doc
            .block_records
            .get("*Model_Space")
            .unwrap()
            .entity_handles;
        assert_eq!(model.len(), 1);
        let Some(EntityType::Line(line)) = doc.get_entity(model[0]) else {
            panic!("missing model line")
        };
        assert_eq!(line.start.x, views[0].view_target.x - 10000.);
        assert_eq!(line.start.x, i as f64 * 100000. - 10000.);
        for (kind, path, page) in [
            ("single", &item["pdf_path"], 1),
            ("combined", &split["combined_pdf_path"], i + 1),
        ] {
            let output = root.join(format!("{kind}-{i}.dwg"));
            let imported = run_json(&[
                "import-pdf",
                path.as_str().unwrap(),
                "--layout",
                &format!("Page {page}"),
                "-o",
                output.to_str().unwrap(),
                "--json",
            ]);
            assert_eq!(imported["scale_source"], "pdf_vp_measure", "{imported}");
            let back = acadrust::DwgReader::from_file(output)
                .unwrap()
                .read()
                .unwrap();
            assert!(back.entities().any(|e| matches!(e, EntityType::Line(l) if ((l.end.x-l.start.x).abs()-20000.).abs()<1.)), "{imported}");
        }
    }
}

#[test]
fn mixed_viewports_do_not_reuse_printed_ratio() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join(".git")).unwrap();
    let input = root.join("mixed.dxf");
    paper_fixture(&input, Views::Mixed, 4);
    let split = run_json(&[
        "render",
        input.to_str().unwrap(),
        "--layout",
        "Layout1",
        "--split-frames",
        "-o",
        root.join("pdf").to_str().unwrap(),
        "--format",
        "pdf",
        "--json",
    ]);
    let imported = run_json(&[
        "import-pdf",
        split["items"][0]["pdf_path"].as_str().unwrap(),
        "-o",
        root.join("back.dwg").to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(
        imported["scale_source"], "frame_viewport_uncalibrated",
        "{imported}"
    );
    assert_eq!(imported["insertion_units"], 0);
    assert!(imported["scale_ratio"].is_null());
}

#[test]
fn unitless_paper_scale_requires_a_matching_viewport() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join(".git")).unwrap();
    let input = root.join("unitless.dxf");
    paper_fixture(&input, Views::Separate, 0);
    let split = run_json(&[
        "render",
        input.to_str().unwrap(),
        "--layout",
        "Layout1",
        "--split-frames",
        "-o",
        root.join("pdf").to_str().unwrap(),
        "--format",
        "pdf",
        "--json",
    ]);
    for (i, expected) in ["pdf_vp_measure", "frame_viewport_uncalibrated"]
        .iter()
        .enumerate()
    {
        let imported = run_json(&[
            "import-pdf",
            split["items"][i]["pdf_path"].as_str().unwrap(),
            "-o",
            root.join(format!("back-{i}.dwg")).to_str().unwrap(),
            "--json",
        ]);
        assert_eq!(imported["scale_source"], *expected, "{imported}");
        assert_eq!(imported["insertion_units"], if i == 0 { 4 } else { 0 });
    }
}

#[test]
fn unsupported_view_fails_the_batch_and_keeps_the_valid_sibling() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join(".git")).unwrap();
    let input = root.join("oblique.dxf");
    let output = root.join("cad");
    paper_fixture(&input, Views::Oblique, 4);
    let result = run_raw(&[
        "render",
        input.to_str().unwrap(),
        "--layout",
        "Layout1",
        "--split-frames",
        "-o",
        root.join("thumbs").to_str().unwrap(),
        "--export-cad-dir",
        output.to_str().unwrap(),
        "--json",
    ]);
    assert!(!result.status.success());
    let bytes = std::fs::read(output.join("frames.json")).unwrap();
    let manifest: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(manifest["ok"], false);
    let frames = &manifest["items"];
    assert!(frames[0]["cad_path"].is_null());
    assert!(frames[0]["error"].as_str().unwrap().contains("viewport"));
    assert!(Path::new(frames[1]["cad_path"].as_str().unwrap()).is_file());
}

