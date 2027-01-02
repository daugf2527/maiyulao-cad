use super::{load_pdf_as_cad_document_scoped, tests::build_book_pdf, PdfLoadScope, PT_TO_MM};
use crate::scene_ir::{layout_for_plot, resolve_space_units};
use acadrust::EntityType;

fn book() -> Vec<u8> {
    // A one-inch line on each sheet. The last two have no usable drawing scale.
    let hundred = "10 10 m 82 10 l S BT /F1 10 Tf 30 40 Td (SCALE 1:100) Tj ET";
    build_book_pdf(
        &[
            (400., 300., hundred),
            (300., 500., hundred),
            (
                360.,
                180.,
                "10 10 m 82 10 l S BT /F1 10 Tf 30 40 Td (SCALE 1:50) Tj ET",
            ),
            (200., 150., "10 10 m 82 10 l S"),
            (
                200.,
                150.,
                "10 10 m 82 10 l S BT /F1 10 Tf 30 40 Td (SCALE: NTS) Tj ET",
            ),
        ],
        false,
    )
}

#[test]
fn paper_size_is_unscaled_and_each_page_uses_its_own_ratio() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("book.pdf");
    std::fs::write(&path, book()).unwrap();
    for scope in [PdfLoadScope::SinglePage(2), PdfLoadScope::AllPages] {
        let out = load_pdf_as_cad_document_scoped(&path, scope).unwrap();
        // Even an unrequested page must have its own paper settings in the directory.
        for (name, w, h) in [("Page 2", 300., 500.), ("Page 3", 360., 180.)] {
            let paper = layout_for_plot(&out.doc, name).unwrap();
            let units = resolve_space_units(&out.doc, name);
            assert_eq!(units.to_mm, Some(1.0));
            assert_eq!(units.units_source, "plot_settings");
            assert!((paper.paper_width - w * PT_TO_MM).abs() < 0.001);
            assert!((paper.paper_height - h * PT_TO_MM).abs() < 0.001);
        }
        let mut lengths: Vec<_> = out
            .doc
            .entities()
            .filter_map(|e| match e {
                EntityType::Line(line) => Some(line.length()),
                _ => None,
            })
            .collect();
        lengths.sort_by(f64::total_cmp);
        let expected: &[f64] = match scope {
            PdfLoadScope::SinglePage(_) => &[1270.],
            PdfLoadScope::AllPages => &[25.4, 25.4, 1270., 2540., 2540.],
        };
        assert_eq!(lengths.len(), expected.len());
        for (actual, want) in lengths.iter().zip(expected) {
            assert!((actual - want).abs() < 0.001, "{lengths:?}");
        }
    }
}

#[test]
fn measure_after_opening_the_book_uses_the_requested_page_probe() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mixed.pdf");
    std::fs::write(&path, book()).unwrap();
    let path = path.to_str().unwrap();
    let all = crate::doc_loader::load_cad_doc_for_layout_cached(path, "all").unwrap();
    assert_eq!(all.probe.pdf_scale_ratio, Some(100.));
    for (layout, ratio, reason) in [
        ("Page 2", Some(100.), None),
        ("Page 3", Some(50.), None),
        ("Page 4", None, Some("pdf_uncalibrated_scale")),
        ("Page 5", None, Some("pdf_nts_abstained")),
    ] {
        let report = crate::stats_impl(path, layout, false, None, None).unwrap();
        assert_eq!(report.probe.pdf_scale_ratio, ratio, "{layout}");
        assert_eq!(report.units.name, "Millimeters");
        assert!(
            (report.total_linear_length - 25.4 * ratio.unwrap_or(1.)).abs() < 0.001,
            "{layout}"
        );
        assert_eq!(report.degraded, reason.is_some(), "{layout}");
        if let Some(reason) = reason {
            assert!(
                report.degraded_reasons.iter().any(|r| r == reason),
                "{layout}"
            );
        }
    }
}

#[test]
fn measuring_a_later_sheet_first_does_not_replace_model() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("reverse.pdf");
    std::fs::write(&path, book()).unwrap();
    let path = path.to_str().unwrap();
    for (layout, length) in [("Page 3", 1270.), ("Model", 2540.)] {
        let report = crate::with_request_layout_snapshot(path, layout, || {
            crate::stats_impl(path, layout, false, None, None).unwrap()
        });
        assert!(
            (report.total_linear_length - length).abs() < 0.001,
            "{layout} {}",
            report.total_linear_length
        );
    }
}

#[test]
fn cached_book_does_not_calibrate_an_nts_sheet_from_model() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cache.pdf");
    std::fs::write(&path, book()).unwrap();
    let path = path.to_str().unwrap();
    crate::with_request_layout_snapshot(path, "all", || {
        let scene =
            crate::scene_ir::load_or_build_scene_with_rotate(path, "Page 5", false).unwrap();
        assert!(scene.pdf_scale_provenance.is_none());
        assert!(scene.calibrated_scale.is_none());
        let report = crate::inspect_impl(path, "Page 5", false).unwrap();
        assert!(report.probe.pdf_is_nts);
        assert!(report.probe.pdf_scale_ratio.is_none());
    });
}

/// Keep the scale degradation tags only, so the comparison ignores unrelated render notes.
fn pdf_scale_tags(reasons: &[String]) -> Vec<&str> {
    let mut tags: Vec<&str> = reasons
        .iter()
        .map(String::as_str)
        .filter(|r| matches!(*r, "pdf_uncalibrated_scale" | "pdf_nts_abstained"))
        .collect();
    tags.sort_unstable();
    tags
}

/// `degraded_reasons` of a serialized inspect envelope. The envelope omits the key when nothing
/// degraded (`skip_serializing_if`), so absence reads as no reasons; any other non-array value is
/// a broken envelope and fails loudly instead of passing as empty.
fn envelope_degraded_reasons(envelope: &serde_json::Value, layout: &str) -> Vec<String> {
    match envelope.get("degraded_reasons") {
        None => Vec::new(),
        Some(value) => serde_json::from_value(value.clone())
            .unwrap_or_else(|e| panic!("{layout}: degraded_reasons is not a string list: {e}")),
    }
}

#[test]
fn envelope_degraded_reasons_reads_omitted_key_as_empty_and_rejects_malformed() {
    let omitted = serde_json::json!({ "probe": {} });
    assert!(envelope_degraded_reasons(&omitted, "Model").is_empty());
    let empty = serde_json::json!({ "degraded_reasons": [] });
    assert!(envelope_degraded_reasons(&empty, "Model").is_empty());
    let listed = serde_json::json!({ "degraded_reasons": ["pdf_nts_abstained", "x"] });
    assert_eq!(envelope_degraded_reasons(&listed, "Page 5"), ["pdf_nts_abstained", "x"]);
    for malformed in [
        serde_json::json!({ "degraded_reasons": null }),
        serde_json::json!({ "degraded_reasons": "pdf_nts_abstained" }),
        serde_json::json!({ "degraded_reasons": [1] }),
    ] {
        let caught = std::panic::catch_unwind(|| envelope_degraded_reasons(&malformed, "Page 4"));
        assert!(caught.is_err(), "{malformed}");
    }
}

/// A long-lived host (MCP, web viewer, PyO3) may already hold the whole book when a single
/// sheet is requested. Every entry that reports scale degradation must then read the requested
/// sheet's own evidence, exactly as a cold single-page load does, and never page one's.
#[test]
fn every_sheet_entry_after_opening_the_book_reports_that_sheet_scale() {
    crate::ensure_domain_hooks_registered();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("all-first.pdf");
    std::fs::write(&path, book()).unwrap();
    let path = path.to_str().unwrap();
    let all = crate::doc_loader::load_cad_doc_for_layout_cached(path, "all").unwrap();
    assert_eq!(all.probe.pdf_scale_ratio, Some(100.));
    assert_eq!(all.probe.pdf_layout_scales.len(), 4);
    let pack = cad_plugin_api::RulePack::default();
    let no_layers: &[String] = &[];
    for (layout, ratio, want) in [
        // Negative controls: Model keeps page one's calibration and reports nothing.
        ("Model", Some(100.), &[][..]),
        ("Page 3", Some(50.), &[][..]),
        ("Page 4", None, &["pdf_uncalibrated_scale"][..]),
        ("Page 5", None, &["pdf_nts_abstained"][..]),
    ] {
        // The all-pages entry must be the one serving this sheet, or the test proves nothing.
        let served = crate::doc_loader::load_cad_doc_for_layout_cached(path, layout).unwrap();
        assert!(std::sync::Arc::ptr_eq(&served, &all), "{layout}");

        let (json, _) =
            crate::command_dispatch::pyo3_inspect_json(path, layout, false, false).unwrap();
        let inspect: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(inspect["probe"]["pdf_scale_ratio"].as_f64(), ratio, "pyo3 {layout}");
        let reasons = envelope_degraded_reasons(&inspect, layout);
        assert_eq!(pdf_scale_tags(&reasons), want, "pyo3 inspect {layout}");

        let (svg, _) = crate::svg_labels::export_svg_to_vec(&crate::svg_labels::SvgExportMemOpts {
            path,
            layout,
            auto_rotate: false,
            theme: "color",
            bbox_override: None,
            max_px: 400,
            ctb_path: None,
            layers: None,
            font_path: None,
            shx_dir: None,
        })
        .unwrap();
        assert_eq!(pdf_scale_tags(&svg.degraded_reasons), want, "svg {layout}");

        let (png, _) = crate::render::render_scene_to_png_bytes(&crate::render::RenderMemOpts {
            path,
            layout,
            auto_rotate: false,
            theme: "color",
            bbox_override: None,
            max_px: 400,
            font_path: None,
            ctb_path: None,
            coord_grid: false,
            revcloud_boxes: &[],
            shx_dir: None,
            layers: None,
            renderer: crate::render::RenderBackend::TinySkia,
        })
        .unwrap();
        assert_eq!(pdf_scale_tags(&png.degraded_reasons), want, "render {layout}");

        let (pdf, _) = crate::pdf_export::export_pdf_to_vec(&crate::pdf_export::PdfExportMemOpts {
            path,
            layout,
            auto_rotate: false,
            theme: "color",
            bbox_opt: None,
            font_path: None,
            ctb_path: None,
            coord_grid: false,
            layers: None,
            physical: false,
            stb_layers: None,
            shx_dir: None,
        })
        .unwrap();
        assert_eq!(pdf_scale_tags(&pdf.degraded_reasons), want, "pdf export {layout}");

        let symbols = crate::command_dispatch::execute_measure_symbols(
            &crate::command_dispatch::MeasureSymbolsRequest {
                file: path,
                layout,
                auto_rotate: false,
                layers: no_layers,
                bbox: None,
                limit: 0,
                unit: None,
                scale: None,
                pack: &pack,
            },
        )
        .unwrap();
        assert_eq!(pdf_scale_tags(&symbols.degraded_reasons), want, "symbols {layout}");

        #[cfg(feature = "domain-packs")]
        {
            let rooms = crate::command_dispatch::execute_measure_rooms(
                &crate::command_dispatch::MeasureRoomsRequest {
                    file: path,
                    layout,
                    auto_rotate: false,
                    layers: no_layers,
                    bbox: None,
                    include_vertices: false,
                    limit: 0,
                    unit: None,
                    scale: None,
                    pack: &pack,
                },
            )
            .unwrap();
            assert_eq!(pdf_scale_tags(&rooms.degraded_reasons), want, "rooms {layout}");
        }
    }
    // Exporting the whole book keeps the book-level probe: `all` addresses no single sheet.
    let (book_pdf, _) = crate::pdf_export::export_pdf_to_vec(&crate::pdf_export::PdfExportMemOpts {
        path,
        layout: "all",
        auto_rotate: false,
        theme: "color",
        bbox_opt: None,
        font_path: None,
        ctb_path: None,
        coord_grid: false,
        layers: None,
        physical: false,
        stb_layers: None,
        shx_dir: None,
    })
    .unwrap();
    assert!(pdf_scale_tags(&book_pdf.degraded_reasons).is_empty());
    // The cached book itself was never rewritten by any of the projections above.
    assert_eq!(all.probe.pdf_scale_ratio, Some(100.));
    assert!(!all.probe.pdf_is_nts);
}

/// One sheet whose only scale evidence is two exploded `5000` dimensions drawn 50 mm long
/// (`1:100`), plus a bare 50 mm line: no printed ratio and no scale bar (issue #1733).
fn dimensioned_sheet() -> String {
    let span = 50.0 * 72.0 / 25.4;
    let dim = |y: f64| {
        let (x0, x1) = (50.0, 50.0 + span);
        format!(
            "0 0 0 RG 0 0 0 rg 0.5 w {x0} {} m {x0} {} l S {x1} {} m {x1} {} l S \
             {x0} {y} m {x1} {y} l S {x0} {y} m {} {} l {} {} l h f \
             {x1} {y} m {} {} l {} {} l h f BT /F1 8 Tf {} {} Td (5000) Tj ET\n",
            y - 35.0,
            y + 3.0,
            y - 35.0,
            y + 3.0,
            x0 + 6.0,
            y + 1.2,
            x0 + 6.0,
            y - 1.2,
            x1 - 6.0,
            y + 1.2,
            x1 - 6.0,
            y - 1.2,
            (x0 + x1) / 2.0 - 10.0,
            y + 4.0,
        )
    };
    format!("0.5 w 50 50 m {:.4} 50 l S\n{}{}", 50.0 + span, dim(90.0), dim(140.0))
}

#[test]
fn later_sheet_is_calibrated_by_its_own_dimensions() {
    crate::ensure_domain_hooks_registered();
    let sheet = dimensioned_sheet();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("two_pages.pdf");
    let pages = [(400., 300., sheet.as_str()), (400., 300., sheet.as_str())];
    std::fs::write(&path, build_book_pdf(&pages, false)).unwrap();

    let single = load_pdf_as_cad_document_scoped(&path, PdfLoadScope::SinglePage(1)).unwrap();
    assert_eq!(single.scale_ratio, Some(100.));
    assert_eq!(single.scale_source, "dimension_consensus");
    assert_eq!(single.doc.header.insertion_units, 4);
    let all = load_pdf_as_cad_document_scoped(&path, PdfLoadScope::AllPages).unwrap();
    assert_eq!(all.scale_ratio, Some(100.));
    assert_eq!(all.layout_scales.len(), 1);
    assert_eq!(all.layout_scales[0].ratio, Some(100.));
    assert_eq!(all.layout_scales[0].source, "dimension_consensus");

    // A cold single-sheet request must measure Page 2 exactly like Model.
    let path = path.to_str().unwrap();
    let measure = |layout: &str| {
        crate::with_request_layout_snapshot(path, layout, || {
            crate::stats_impl(path, layout, false, None, None).unwrap()
        })
    };
    let model = measure("Model");
    let page2 = measure("Page 2");
    assert_eq!(model.probe.pdf_scale_ratio, Some(100.));
    assert!(model.total_linear_length > 20_000., "{}", model.total_linear_length);
    for report in [&model, &page2] {
        assert_eq!(report.probe.pdf_scale_ratio, Some(100.));
        assert_eq!(report.probe.pdf_scale_source, Some("dimension_consensus"));
        assert!(!report.degraded_reasons.iter().any(|r| r == "pdf_uncalibrated_scale"));
    }
    assert!(
        (page2.total_linear_length - model.total_linear_length).abs() < 1e-6,
        "Page 2 {} vs Model {}",
        page2.total_linear_length,
        model.total_linear_length
    );
}

#[test]
fn calibrating_a_later_sheet_leaves_other_sheets_alone() {
    let sheet = dimensioned_sheet();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bare_then_dims.pdf");
    let pages = [(400., 300., "10 10 m 82 10 l S"), (400., 300., sheet.as_str())];
    std::fs::write(&path, build_book_pdf(&pages, false)).unwrap();
    let all = load_pdf_as_cad_document_scoped(&path, PdfLoadScope::AllPages).unwrap();
    // Page 1 has no evidence of its own, so it stays uncalibrated paper mm.
    assert_eq!(all.scale_ratio, None);
    assert_eq!(all.scale_source, "uncalibrated");
    assert_eq!(all.doc.header.insertion_units, 0);
    assert_eq!(all.layout_scales[0].ratio, Some(100.));
    let ms = all.doc.header.model_space_block_handle;
    let model_lines: Vec<f64> = all
        .doc
        .entities()
        .filter(|e| e.common().owner_handle == ms)
        .filter_map(|e| match e {
            EntityType::Line(line) => Some(line.length()),
            _ => None,
        })
        .collect();
    assert_eq!(model_lines.len(), 1);
    assert!((model_lines[0] - 25.4).abs() < 0.001, "{model_lines:?}");
    let paper_max = all
        .doc
        .entities()
        .filter(|e| e.common().owner_handle != ms)
        .filter_map(|e| match e {
            EntityType::Line(line) => Some(line.length()),
            _ => None,
        })
        .fold(0.0_f64, f64::max);
    // Page 2's 50 mm line now reads 5000 mm.
    assert!((paper_max - 5000.).abs() < 0.5, "{paper_max}");
}
