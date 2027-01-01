use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_maiyulao-cad")
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

fn eval_js(workspace: &Path, code: &str) -> Value {
    let out = Command::new(bin())
        .args([
            "eval",
            "--workspace",
            &workspace.to_string_lossy(),
            "--code",
            code,
        ])
        .output()
        .expect("run eval");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "eval failed:\nstdout: {stdout}\nstderr: {stderr}"
    );
    serde_json::from_str(&stdout).expect("parse eval json")
}

/// Build a minimal valid PDF 1.6 single-page file with custom `/VP` entries and a text line.
fn write_synthetic_vp_pdf(out_path: &Path, vp_array_pdf: &str, text_line: &str) {
    let stream = format!(
        "0 0 0 RG 1 w 50 50 200 100 re S BT /F1 12 Tf 60 180 Td ({text_line}) Tj ET"
    );
    let viewport = if vp_array_pdf.is_empty() {
        String::new()
    } else {
        format!(" /VP {vp_array_pdf}")
    };
    write_single_page_pdf(out_path, "0 0 595 842", &stream, &viewport);
}

/// Write one Helvetica-resourced page with the given `/MediaBox`, content stream and extra keys.
fn write_single_page_pdf(out_path: &Path, media_box: &str, stream: &str, extra_page_keys: &str) {
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [{media_box}] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R{extra_page_keys} >>"
        ),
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
    pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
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
    fs::write(out_path, pdf).expect("write synthetic pdf");
}

#[test]
fn pdf_scale_lists_handle_spacing_and_full_width_commas() {
    use _rust_core::scale_consensus::{resolve_pdf_paper_scale, PdfScaleText};
    let resolve = |text: &str| {
        let vote = resolve_pdf_paper_scale(&[PdfScaleText {
            text, cx_mm: 50.0, cy_mm: 10.0, height_mm: 3.0,
        }]);
        (vote.ratio, vote.source)
    };
    for separator in [",", " ,", " , ", "，", " ， ", "\u{a0},\u{a0}"] {
        let mixed = format!("比例 1：50{separator}20：10");
        assert_eq!(resolve(&mixed), (None, "multi_scale_pdf_uncalibrated"), "{mixed}");
        let same = format!("比例 1：50{separator}1：50");
        assert_eq!(resolve(&same), (Some(50.0), "printed_scale"), "{same}");
    }
    for label in ["SCALE 1,2:1", "SCALE 1:1,000", "SCALE 1:50.20:10"] {
        assert_eq!(resolve(label), (None, "uncalibrated"), "{label}");
    }
    assert_eq!(resolve("比例 1:50   日期，12:30"), (Some(50.0), "printed_scale"));
}

#[test]
fn printed_scale_respects_enlargements_and_conflicting_votes_on_reopened_geometry() {
    let td = tempfile::tempdir().expect("workspace");
    // The PDF contains a 200 pt rectangle. Reopen the DXF to check the actual model width.
    for (i, (label, expected, source)) in [
        ("SCALE 20:1", Some(0.05), "printed_scale"),
        ("SCALE: 2 : 1", Some(0.5), "printed_scale"),
        ("SCALE 1:100 SCALE 1:5", None, "multi_scale_pdf_uncalibrated"),
        ("SCALE 1:50 , 20:10", None, "multi_scale_pdf_uncalibrated"),
        ("SCALE 1:50 ,1:50", Some(50.0), "printed_scale"),
        ("SCALE 1:50, 20:10", None, "multi_scale_pdf_uncalibrated"),
        ("SCALE 1:50 12:30", Some(50.0), "printed_scale"),
        ("SCALE 1:1 2:1", None, "multi_scale_pdf_uncalibrated"),
        (r#"SCALE 20:1 SCALE 1/4" = 1'-0""#, None, "multi_scale_pdf_uncalibrated"),
        ("SCALE 1:50 SCALE 1:100", None, "multi_scale_pdf_uncalibrated"),
        ("SCALE 1:100", Some(100.0), "printed_scale"),
        ("SCALE 20:1 20:1", Some(0.05), "printed_scale"),
        ("SCALE 20:1 NTS", None, "nts_abstained"),
        ("2:1", None, "uncalibrated"),
        ("SCALE 2.5:1", None, "uncalibrated"),
        ("SCALE 20:10", None, "uncalibrated"),
        ("SCALE 1:100.5", None, "uncalibrated"),
        ("SCALE 1:100.", Some(100.0), "printed_scale"),
        ("SCALE 20:1:50", None, "uncalibrated"),
        // `scale` inside another word is not a tag, so N:1 there never enlarges the sheet.
        ("GRAYSCALE 20:1", None, "uncalibrated"),
        ("UPSCALE 2:1", None, "uncalibrated"),
        ("SCALE1:100", Some(100.0), "printed_scale"),
        // Fraction fragments and off-list tagged ratios are explicit conflicts, not skipped.
        ("SCALE 1/2:1", None, "uncalibrated"),
        ("SCALE 1:100 1/2:1", None, "multi_scale_pdf_uncalibrated"),
        ("SCALE 1:100 SCALE 1:37", None, "multi_scale_pdf_uncalibrated"),
        ("SCALE 1:100 SCALE 3:1", None, "multi_scale_pdf_uncalibrated"),
    ].into_iter().enumerate() {
        write_synthetic_vp_pdf(&td.path().join(format!("{i}.pdf")), "", label);
        let out = eval_js(td.path(), &format!(r#"
            const imp = cad.importPdf("{i}.pdf", "{i}.dxf");
            const poly = cad.query("{i}.dxf", {{ type: "LWPOLYLINE" }}).entities[0];
            return {{ imp, width: poly.bbox[2] - poly.bbox[0] }};
        "#));
        let result = &out["result"];
        let imp = &result["imp"];
        assert_eq!(imp["scale_source"], source, "{label}");
        assert_eq!(imp["scale_ratio"].as_f64(), expected, "{label}");
        assert_eq!(imp["insertion_units"], if expected.is_some() { 4 } else { 0 }, "{label}");
        let width = result["width"].as_f64().expect("reopened rectangle width");
        let model_mm = 200.0 * 25.4 / 72.0 * expected.unwrap_or(1.0);
        assert!((width / model_mm - 1.0).abs() < 1e-6, "{label}: {width} vs {model_mm}");
    }
}

#[test]
fn printed_scale_conflicts_block_dimension_calibration_and_sheet_alternatives_follow_the_page() {
    // Two exploded dimensions drawn in paper millimetres at 1:100: 50 mm reads `5000`, 60 mm
    // reads `6000`. Without printed text the dimension probe calibrates the sheet at 1:100.
    const DIMENSIONS: &str = "q 2.834645669 0 0 2.834645669 0 0 cm 0 0 0 RG 0 0 0 rg 0.25 w \
        10 22 m 10 32 l S 60 22 m 60 32 l S 10 30 m 13 30.5 l 13 29.5 l h f \
        60 30 m 57 30.5 l 57 29.5 l h f 13 30 m 57 30 l S BT /F1 4 Tf 31 31.5 Td (5000) Tj ET \
        80 22 m 80 32 l S 140 22 m 140 32 l S 80 30 m 83 30.5 l 83 29.5 l h f \
        140 30 m 137 30.5 l 137 29.5 l h f 83 30 m 137 30 l S BT /F1 4 Tf 106 31.5 Td (6000) Tj ET ";
    const A4: &str = "0 0 595 842";
    const A3: &str = "0 0 842 1191";
    const A1: &str = "0 0 2384 1684";
    let td = tempfile::tempdir().expect("workspace");
    for (i, (media_box, label, expected, source)) in [
        (A4, "", Some(100.0), "dimension_consensus"),
        // A sheet that prints both 1:100 and 1:5 stays multi-scale even though its dimensions
        // agree with one of them: the conflict must not hand calibration to the probe.
        (A4, "SCALE 1:100 SCALE 1:5", None, "multi_scale_pdf_uncalibrated"),
        (A4, "SCALE 1:100 @ A1 / 1:50 @ A3", None, "multi_scale_pdf_uncalibrated"),
        // One drawing listed per plot size: the page picks its ratio.
        (A3, "SCALE 1:100 @ A1 / 1:200 @ A3", Some(200.0), "printed_scale"),
        (A1, "SCALE 1:100 @A1/1:200 @A3", Some(100.0), "printed_scale"),
        // Printed on neither listed sheet, the text abstains and the dimensions decide.
        (A4, "SCALE 1:100 @ A1 / 1:200 @ A3", Some(100.0), "dimension_consensus"),
        // Locale-ambiguous `.` / `,` separators abstain instead of guessing 1000x or dropping prefix digits.
        (A4, "SCALE 1:1,000", Some(100.0), "dimension_consensus"),
        (A4, "SCALE 1:2.500", Some(100.0), "dimension_consensus"),
        (A4, "SCALE 1,2:1", Some(100.0), "dimension_consensus"),
        // Non-unit ratio directly tagged by SCALE conflicts with an existing vote.
        (A4, "SCALE 1:100 SCALE 20:10", None, "multi_scale_pdf_uncalibrated"),
        // A single sheet-bound ratio abstains on a non-matching sheet so dimensions decide.
        (A3, "SCALE 1:100 @ A1", Some(100.0), "dimension_consensus"),
        (A1, "SCALE 1:100 @ A1", Some(100.0), "printed_scale"),
        // An ordinary space leaves `1:1` and `1:1000` both open: the text abstains, never reads
        // either, and the dimensions decide as on an unlisted sheet.
        (A4, "SCALE 1:1 000", Some(100.0), "dimension_consensus"),
        (A4, "SCALE 1:1 250", Some(100.0), "dimension_consensus"),
    ]
    .into_iter()
    .enumerate()
    {
        let text = if label.is_empty() {
            String::new()
        } else {
            format!("BT /F1 3.5 Tf 10 100 Td ({label}) Tj ET ")
        };
        let stream = format!("{DIMENSIONS}{text}Q");
        write_single_page_pdf(&td.path().join(format!("dim{i}.pdf")), media_box, &stream, "");
        let out = eval_js(td.path(), &format!(r#"
            const imp = cad.importPdf("dim{i}.pdf", "dim{i}.dxf");
            return {{ imp }};
        "#));
        let imp = &out["result"]["imp"];
        assert_eq!(imp["scale_source"], source, "{label} on [{media_box}]: {imp}");
        let ratio = imp["scale_ratio"].as_f64();
        match expected {
            Some(want) => assert!(
                ratio.is_some_and(|r| (r / want - 1.0).abs() < 1e-6),
                "{label} on [{media_box}]: {ratio:?} vs {want}"
            ),
            None => assert_eq!(ratio, None, "{label} on [{media_box}]"),
        }
        assert_eq!(imp["insertion_units"], if expected.is_some() { 4 } else { 0 }, "{label}");
    }
}

#[test]
fn model_pdf_embeds_iso32000_vp_and_auto_calibrates_metric_and_imperial_roundtrip() {
    let td = tempfile::tempdir().expect("tempdir");
    let sample = repo_root().join("examples/apartment.json");
    let apt_dwg = td.path().join("apartment.dwg");

    let cp = Command::new(bin())
        .args([
            "annotate",
            "--create",
            &sample.to_string_lossy(),
            "-o",
            &apt_dwg.to_string_lossy(),
            "--json",
        ])
        .output()
        .expect("create apartment.dwg");
    assert!(cp.status.success());

    let res = eval_js(
        td.path(),
        r#"
        // 1) Metric apartment (72.000 m^2) -> PDF -> DWG with ZERO explicit scale argument
        cad.render("apartment.dwg", "apartment.pdf");
        const impApt = cad.importPdf("apartment.pdf", "apartment_back.dwg");
        const areaApt = cad.measure("apartment_back.dwg", { layer: "AREA", loops: true });

        // 2) Imperial drawing (200 in x 100 in = 5.08 m x 2.54 m = 12.9032 m^2)
        const dIn = new cad.Drawing({ units: "in" });
        dIn.layer("FOOTPRINT", { color: 3 });
        dIn.rect(0, 0, 200, 100, { layer: "FOOTPRINT" });
        dIn.save("imperial_box.dwg");
        cad.render("imperial_box.dwg", "imperial_box.pdf");
        const impIn = cad.importPdf("imperial_box.pdf", "imperial_back.dwg");
        const areaIn = cad.measure("imperial_back.dwg", { layer: "FOOTPRINT", loops: true });

        return {
            apt_source: impApt.scale_source,
            apt_units: impApt.insertion_units,
            apt_area_m2: areaApt.total_net_area_m2,
            in_source: impIn.scale_source,
            in_units: impIn.insertion_units,
            in_area_m2: areaIn.total_net_area_m2,
        };
        "#,
    )["result"]
        .clone();

    assert_eq!(res["apt_source"], "pdf_vp_measure");
    assert_eq!(res["apt_units"], 4);
    let apt_area = res["apt_area_m2"].as_f64().expect("apt_area_m2");
    assert!(
        (apt_area - 72.0).abs() < 0.01,
        "expected ~72.000 m^2, got {apt_area}"
    );

    assert_eq!(res["in_source"], "pdf_vp_measure");
    assert_eq!(res["in_units"], 4);
    let in_area = res["in_area_m2"].as_f64().expect("in_area_m2");
    assert!(
        (in_area - 12.9032).abs() < 0.01,
        "expected ~12.9032 m^2, got {in_area}"
    );
}

#[test]
fn title_block_iso_wide_polylines_shadings_and_tiling_patterns_roundtrip_cleanly() {
    let td = tempfile::tempdir().expect("tempdir");
    let tb_src = repo_root().join("tests/fixtures/public_dwgs/title_block-iso.dwg");
    let ac1018_src = repo_root().join("tests/fixtures/public_dwgs/sample_AC1018.dwg");
    let has_tb = tb_src.is_file();
    let has_1018 = ac1018_src.is_file();
    if has_tb {
        fs::copy(&tb_src, td.path().join("tb.dwg")).expect("copy tb.dwg");
    }
    if has_1018 {
        fs::copy(&ac1018_src, td.path().join("ac1018.dwg")).expect("copy ac1018.dwg");
    }

    let res = eval_js(
        td.path(),
        &format!(
            r#"
            // Synthetic gradient + crosshatch tiling pattern roundtrip
            const dPat = new cad.Drawing({{ units: "mm" }});
            dPat.layer("PAT", {{ color: 1 }});
            dPat.hatch([[0, 0], [400, 0], [400, 300], [0, 300]], {{
                layer: "PAT",
                pattern: "ANSI37",
                scale: 10
            }});
            dPat.hatch([[500, 0], [900, 0], [900, 300], [500, 300]], {{
                layer: "PAT",
                gradient: {{
                    name: "LINEAR",
                    angle_deg: 30,
                    colors: [
                        {{ pos: 0.0, rgb: [240, 40, 40] }},
                        {{ pos: 1.0, rgb: [40, 80, 240] }}
                    ]
                }}
            }});
            dPat.save("pat_grad.dwg");
            cad.render("pat_grad.dwg", "pat_grad.pdf");
            const impPat = cad.importPdf("pat_grad.pdf", "pat_grad_back.dwg");
            const qPat = cad.query("pat_grad_back.dwg", {{ type: "HATCH" }});

            let tb = null;
            if ({has_tb}) {{
                const m0 = cad.measure("tb.dwg", {{ loops: true, unit: "mm" }});
                const l0 = cad.measure("tb.dwg", {{ length: true, unit: "mm" }});
                cad.render("tb.dwg", "tb.pdf");
                const impTb = cad.importPdf("tb.pdf", "tb_back.dwg", {{ scale: 2.1334348046676813 }});
                // Also verify automatic /VP import without passing scale!
                const impTbAuto = cad.importPdf("tb.pdf", "tb_auto.dwg");
                const m1 = cad.measure("tb_auto.dwg", {{ loops: true }});
                const l1 = cad.measure("tb_auto.dwg", {{ length: true }});
                tb = {{
                    a0: m0.total_net_area_m2,
                    a1: m1.total_net_area_m2,
                    loops0: m0.loops.length,
                    loops1: m1.loops.length,
                    len0: l0.total_linear_length * l0.meters_per_scaled_unit,
                    len1: l1.total_linear_length * l1.meters_per_scaled_unit,
                    auto_src: impTbAuto.scale_source,
                    imp_ok: impTb.ok,
                }};
            }}

            let s1018 = null;
            if ({has_1018}) {{
                cad.render("ac1018.dwg", "ac1018.pdf");
                s1018 = cad.importPdf("ac1018.pdf", "ac1018_back.dwg");
            }}

            return {{ impPat, hatch_count: qPat.entities.length, tb, s1018 }};
            "#
        ),
    )["result"]
        .clone();

    assert_eq!(res["impPat"]["unsupported_shadings"], 0);
    assert_eq!(res["impPat"]["unsupported_patterns"], 0);
    assert_eq!(res["hatch_count"], 2, "expected 1 fused crosshatch + 1 gradient hatch");

    if has_tb {
        let a0 = res["tb"]["a0"].as_f64().expect("tb a0");
        let a1 = res["tb"]["a1"].as_f64().expect("tb a1");
        let rel_area = ((a1 - a0) / a0).abs();
        assert!(
            rel_area < 0.01,
            "title_block-iso roundtrip area drifted > 1%: a0={a0}, a1={a1} (rel={rel_area})"
        );
        let len0 = res["tb"]["len0"].as_f64().expect("tb len0");
        let len1 = res["tb"]["len1"].as_f64().expect("tb len1");
        let rel_len = ((len1 - len0) / len0).abs();
        assert!(
            rel_len < 0.01,
            "title_block-iso roundtrip length drifted > 1%: len0={len0}, len1={len1} (rel={rel_len})"
        );
        assert_eq!(res["tb"]["auto_src"], "pdf_vp_measure");
    }

    if has_1018 {
        assert_eq!(
            res["s1018"]["unsupported_shadings"], 0,
            "sample_AC1018 gradient shadings should convert to native HATCH: {:?}",
            res["s1018"]
        );
    }
}

#[test]
fn negative_falsification_unitless_paperspace_and_conflicting_multi_vp_stay_uncalibrated() {
    let td = tempfile::tempdir().expect("tempdir");

    // A) Unitless DXF ($INSUNITS = 0) must NOT fabricate /VP -> /Measure scale
    let unitless_dxf = "0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n0\n0\nENDSEC\n\
        0\nSECTION\n2\nENTITIES\n0\nLINE\n8\n0\n10\n0.0\n20\n0.0\n11\n500.0\n21\n300.0\n0\nENDSEC\n0\nEOF\n";
    fs::write(td.path().join("unitless.dxf"), unitless_dxf).expect("write unitless.dxf");

    // B) Third-party PDF with two conflicting /VP viewports (1:50 vs 1:200) + "SCALE 1:50" text
    let multi_vp = "[ \
        << /Type /Viewport /BBox [0 0 295 842] /Measure << /Type /Measure /Subtype /RL /R (1:50) /X [<< /Type /NumberFormat /U (mm) /C 17.638889 >>] >> >> \
        << /Type /Viewport /BBox [300 0 595 842] /Measure << /Type /Measure /Subtype /RL /R (1:200) /X [<< /Type /NumberFormat /U (mm) /C 70.555556 >>] >> >> \
    ]";
    write_synthetic_vp_pdf(&td.path().join("multi_vp.pdf"), multi_vp, "SCALE 1:50");

    let ps_fixture = repo_root()
        .join("tests/fixtures/public_dwgs/blocks_and_tables_-_metric.dwg");
    let has_ps = ps_fixture.is_file();
    if has_ps {
        fs::copy(&ps_fixture, td.path().join("ps_sheet.dwg")).expect("copy ps_sheet.dwg");
    }

    let res = eval_js(
        td.path(),
        &format!(
            r#"
            cad.render("unitless.dxf", "unitless.pdf");
            const impUnitless = cad.importPdf("unitless.pdf", "unitless_back.dxf");
            const impMulti = cad.importPdf("multi_vp.pdf", "multi_back.dxf");
            let ps = null;
            if ({has_ps}) {{
                // The whole sheet (no --bbox) is fitted to the PDF page exactly like a --bbox
                // crop of it, so both must carry the same viewport calibration (#1308).
                const sheet = cad.render("ps_sheet.dwg", "ps_sheet.pdf");
                const bbox = sheet.pages[0].bbox;
                const crop = cad.render("ps_sheet.dwg", "ps_crop.pdf", {{ bbox }});
                ps = {{
                    sheet: sheet.pages[0],
                    crop: crop.pages[0],
                    imp: cad.importPdf("ps_sheet.pdf", "ps_back.dwg"),
                    impCrop: cad.importPdf("ps_crop.pdf", "ps_crop_back.dwg"),
                }};
            }}
            return {{ impUnitless, impMulti, ps }};
            "#
        ),
    )["result"]
        .clone();

    assert!(res["impUnitless"]["scale_ratio"].is_null());
    assert_eq!(res["impUnitless"]["insertion_units"], 0);

    assert_eq!(res["impMulti"]["scale_source"], "multi_viewport_uncalibrated");
    assert!(res["impMulti"]["scale_ratio"].is_null());
    assert_eq!(res["impMulti"]["insertion_units"], 0);

    if has_ps {
        // "ISO A1" has one viewport at its own ratio while its title block prints 1/4"=1'
        // (1:48). The fitted sheet page must be calibrated by that viewport, never by the
        // printed 1:N, and must import exactly like a --bbox crop of the same sheet.
        let ps = &res["ps"];
        let ratio = ps["sheet"]["model_mm_per_paper_mm"]
            .as_f64()
            .unwrap_or_else(|| panic!("whole sheet page must report its viewport ratio: {ps}"));
        assert_eq!(ps["crop"]["model_mm_per_paper_mm"].as_f64(), Some(ratio), "{ps}");
        for imp in [&ps["imp"], &ps["impCrop"]] {
            assert_eq!(imp["scale_source"], "pdf_vp_measure", "{ps}");
            assert_eq!(imp["scale_ratio"].as_f64(), Some(ratio), "{ps}");
            assert_eq!(imp["insertion_units"], 4, "{ps}");
            assert_eq!(imp["is_nts"], false, "{ps}");
        }
    }
}

#[test]
fn pruned_3d_zbuf_and_vello_src_over_compositing_match_tiny_skia() {
    let td = tempfile::tempdir().expect("tempdir");
    #[cfg(feature = "vello-experimental")]
    {
        // 1) Verify Vello native `SrcOver` compositing on a clean multi-entity drawing (zero fallback)
        let sample = repo_root().join("examples/apartment.json");
        let apt_dwg = td.path().join("apt.dwg");
        let cp = Command::new(bin())
            .args([
                "annotate",
                "--create",
                &sample.to_string_lossy(),
                "-o",
                &apt_dwg.to_string_lossy(),
                "--json",
            ])
            .output()
            .expect("create apt.dwg");
        assert!(cp.status.success());

        let run_apt_render = |dwg: &Path, backend: &str, out: &Path| -> Value {
            let cp = Command::new(bin())
                .args([
                    "render",
                    &dwg.to_string_lossy(),
                    "-o",
                    &out.to_string_lossy(),
                    "--renderer",
                    backend,
                    "--json",
                ])
                .output()
                .expect("run render");
            assert!(
                cp.status.success(),
                "render {backend} failed: {}",
                String::from_utf8_lossy(&cp.stderr)
            );
            serde_json::from_slice(&cp.stdout).expect("parse render json")
        };

        let sk_apt = run_apt_render(&apt_dwg, "tiny-skia", &td.path().join("apt_skia.png"));
        let ve_apt = run_apt_render(&apt_dwg, "vello", &td.path().join("apt_vello.png"));
        assert_eq!(sk_apt["render_backend"], "tiny-skia");
        assert_eq!(ve_apt["render_backend"], "vello");
        assert!(
            ve_apt["render_backend_fallback"].is_null(),
            "expected native vello render, got fallback: {:?}",
            ve_apt["render_backend_fallback"]
        );
        assert_eq!(sk_apt["drawn_primitives"], ve_apt["drawn_primitives"]);
    }

    let run_render = |dwg: &Path, backend: &str, out: &Path| -> Value {
        let cp = Command::new(bin())
            .args([
                "render",
                &dwg.to_string_lossy(),
                "-o",
                &out.to_string_lossy(),
                "--renderer",
                backend,
                "--json",
            ])
            .output()
            .expect("run render");
        assert!(
            cp.status.success(),
            "render {backend} failed: {}",
            String::from_utf8_lossy(&cp.stderr)
        );
        serde_json::from_slice(&cp.stdout).expect("parse render json")
    };

    // 2) Verify pruned 3D ACIS solid document compilation on `canteen.dwg` (204 embedded 3DSOLIDs)
    let canteen = repo_root().join("tests/fixtures/public_dwgs/canteen.dwg");
    if canteen.is_file() {
        let sk_canteen = run_render(&canteen, "tiny-skia", &td.path().join("canteen_skia.png"));
        assert_eq!(sk_canteen["render_backend"], "tiny-skia");
        assert!(
            sk_canteen["drawn_primitives"].as_u64().unwrap_or(0) > 20_000,
            "expected full 2D+3D primitive count on canteen.dwg"
        );
    }
}
