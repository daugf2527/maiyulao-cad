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
