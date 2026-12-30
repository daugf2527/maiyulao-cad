//! `ProbeInfo::for_layout` sits on every inspect/measure/scene request. These tests pin that it
//! stays a zero-copy borrow for DWG/DXF and single-sheet PDFs (the giant-drawing hot path), and
//! that a PDF book projects exactly the requested sheet's scale while sharing its page table.
use super::{PdfLoadScope, ProbeInfo};
use crate::scale_consensus::PdfScaleResolution;
use std::borrow::Cow;
use std::sync::Arc;

const MODEL_SOURCE: &str = "model_printed_ratio";

fn sheet(ratio: Option<f64>, is_nts: bool, source: &'static str) -> PdfScaleResolution {
    PdfScaleResolution {
        ratio,
        is_nts,
        source,
    }
}

/// A four-sheet book: Model 1:100, Page 2 1:50, Page 3 NTS, Page 4 without scale evidence.
fn book_probe() -> ProbeInfo {
    ProbeInfo {
        pdf_page_count: 4,
        pdf_scale_ratio: Some(100.0),
        pdf_scale_source: Some(MODEL_SOURCE),
        pdf_layout_scales: Arc::from(vec![
            sheet(Some(50.0), false, "page2_ratio"),
            sheet(None, true, "page3_nts"),
            sheet(None, false, "page4_uncalibrated"),
        ]),
        ..ProbeInfo::default()
    }
}

fn assert_borrows_self(probe: &ProbeInfo, layout: &str) {
    let projected = probe.for_layout(layout);
    assert!(
        matches!(projected, Cow::Borrowed(_)),
        "{layout:?} must not clone the probe"
    );
    assert!(std::ptr::eq(&*projected, probe), "{layout:?}");
}

/// Layout arguments that never address a later PDF sheet, including malformed and overflowing
/// page numbers, which `PdfLoadScope::from_layout_arg` maps to the first page.
const NON_SHEET_LAYOUTS: &[&str] = &[
    "",
    "   ",
    "Model",
    "MODEL",
    "auto",
    "all",
    "*",
    "Layout1",
    "Page 1",
    "1",
    "Page 0",
    "0",
    "Page 18446744073709551616",
];

#[test]
fn non_pdf_and_single_sheet_probes_are_borrowed_for_every_layout() {
    let dwg = ProbeInfo {
        file_size_bytes: 40 << 20,
        ..ProbeInfo::default()
    };
    let single_sheet_pdf = ProbeInfo {
        pdf_page_count: 1,
        pdf_scale_ratio: Some(100.0),
        pdf_scale_source: Some(MODEL_SOURCE),
        ..ProbeInfo::default()
    };
    for probe in [&dwg, &single_sheet_pdf] {
        assert!(probe.pdf_layout_scales.is_empty());
        for layout in NON_SHEET_LAYOUTS.iter().chain(&["Page 2", "page_3", "4", "Page 999"]) {
            assert_borrows_self(probe, layout);
        }
    }
}

#[test]
fn book_keeps_model_scale_for_model_all_and_unaddressable_pages() {
    let probe = book_probe();
    for layout in NON_SHEET_LAYOUTS {
        assert_borrows_self(&probe, layout);
        let projected = probe.for_layout(layout);
        assert_eq!(projected.pdf_scale_ratio, Some(100.0), "{layout:?}");
    }
    // One past the last sheet, and far beyond it, must not index out of bounds or borrow a
    // neighbouring sheet's scale.
    let far = format!("Page {}", usize::MAX);
    for (layout, index) in [
        ("Page 5", 4),
        ("5", 4),
        ("Page 4096", 4095),
        (far.as_str(), usize::MAX - 1),
    ] {
        assert_eq!(PdfLoadScope::from_layout_arg(layout), PdfLoadScope::SinglePage(index));
        assert_borrows_self(&probe, layout);
    }
}

#[test]
fn book_projects_each_sheet_scale_and_shares_the_page_table() {
    let probe = book_probe();
    for (layout, ratio, is_nts, source) in [
        ("Page 2", Some(50.0), false, "page2_ratio"),
        (" PAGE_2 ", Some(50.0), false, "page2_ratio"),
        ("page-3", None, true, "page3_nts"),
        ("3", None, true, "page3_nts"),
        ("Page 4", None, false, "page4_uncalibrated"),
    ] {
        let projected = probe.for_layout(layout);
        let Cow::Owned(owned) = projected else {
            panic!("{layout:?} must project its own sheet scale");
        };
        assert_eq!(owned.pdf_scale_ratio, ratio, "{layout:?}");
        assert_eq!(owned.pdf_is_nts, is_nts, "{layout:?}");
        assert_eq!(owned.pdf_scale_source, Some(source), "{layout:?}");
        assert_eq!(owned.pdf_page_count, 4, "{layout:?}");
        // The projection is O(1) in the page count: the page table is shared, never copied.
        assert!(
            Arc::ptr_eq(&owned.pdf_layout_scales, &probe.pdf_layout_scales),
            "{layout:?}"
        );
    }
    // Projecting never mutates the cached all-pages probe that other requests read.
    assert_eq!(probe.pdf_scale_ratio, Some(100.0));
    assert_eq!(probe.pdf_scale_source, Some(MODEL_SOURCE));
    assert!(!probe.pdf_is_nts);
}

#[test]
fn in_place_projection_matches_the_borrowing_projection() {
    let book = book_probe();
    let dwg = ProbeInfo {
        file_size_bytes: 40 << 20,
        ..ProbeInfo::default()
    };
    let layouts = NON_SHEET_LAYOUTS
        .iter()
        .chain(&["Page 2", " PAGE_2 ", "page-3", "3", "Page 4", "Page 5", "Page 999"]);
    for layout in layouts {
        for probe in [&book, &dwg] {
            let expected = probe.for_layout(layout).into_owned();
            let mut owned = probe.clone();
            owned.project_layout(layout);
            assert_eq!(owned.pdf_scale_ratio, expected.pdf_scale_ratio, "{layout:?}");
            assert_eq!(owned.pdf_scale_source, expected.pdf_scale_source, "{layout:?}");
            assert_eq!(owned.pdf_is_nts, expected.pdf_is_nts, "{layout:?}");
            assert!(Arc::ptr_eq(&owned.pdf_layout_scales, &probe.pdf_layout_scales));
            // Projecting the same sheet again changes nothing.
            owned.project_layout(layout);
            assert_eq!(owned.pdf_scale_ratio, expected.pdf_scale_ratio, "{layout:?}");
            assert_eq!(owned.pdf_scale_source, expected.pdf_scale_source, "{layout:?}");
            assert_eq!(owned.pdf_is_nts, expected.pdf_is_nts, "{layout:?}");
        }
    }
}

#[test]
fn in_place_projection_leaves_dwg_and_book_level_requests_untouched() {
    let dwg = ProbeInfo {
        file_size_bytes: 40 << 20,
        pdf_scale_ratio: None,
        ..ProbeInfo::default()
    };
    let mut projected = dwg.clone();
    for layout in ["Page 2", "Layout1", "all"] {
        projected.project_layout(layout);
        assert_eq!(projected.pdf_scale_ratio, None, "{layout}");
        assert_eq!(projected.pdf_scale_source, None, "{layout}");
        assert!(!projected.pdf_is_nts, "{layout}");
    }
    let mut book = book_probe();
    for layout in ["all", "*", "Model", "auto", "Page 5"] {
        book.project_layout(layout);
        assert_eq!(book.pdf_scale_ratio, Some(100.0), "{layout}");
        assert_eq!(book.pdf_scale_source, Some(MODEL_SOURCE), "{layout}");
        assert!(!book.pdf_is_nts, "{layout}");
    }
}

#[test]
fn truncated_book_does_not_inherit_model_scale_for_unscanned_pages() {
    for scales in [vec![], vec![sheet(Some(50.0), false, "page2_ratio")]] {
        let probe = ProbeInfo {
            pdf_page_count: 4,
            pdf_scale_ratio: Some(100.0),
            pdf_scale_source: Some(MODEL_SOURCE),
            pdf_is_nts: true,
            pdf_truncated_pages: true,
            pdf_layout_scales: Arc::from(scales.clone()),
            ..ProbeInfo::default()
        };
        for layout in ["Model", "Page 1", "all"] {
            let p = probe.for_layout(layout);
            assert_eq!(p.pdf_scale_ratio, Some(100.0), "{layout}");
            assert!(p.pdf_is_nts, "{layout}");
        }
        if !scales.is_empty() {
            let p2 = probe.for_layout("Page 2");
            assert_eq!(p2.pdf_scale_ratio, Some(50.0));
            assert_eq!(p2.pdf_scale_source, Some("page2_ratio"));
            assert!(!p2.pdf_is_nts);
        } else {
            let p2 = probe.for_layout("Page 2");
            assert_eq!(p2.pdf_scale_ratio, None);
            assert_eq!(p2.pdf_scale_source, Some("uncalibrated"));
            assert!(!p2.pdf_is_nts);
        }
        for layout in ["Page 3", "Page 4"] {
            let borrowed = probe.for_layout(layout);
            assert_eq!(borrowed.pdf_scale_ratio, None, "{layout}");
            assert_eq!(borrowed.pdf_scale_source, Some("uncalibrated"), "{layout}");
            assert!(!borrowed.pdf_is_nts, "{layout}");
            let mut owned = probe.clone();
            owned.project_layout(layout);
            assert_eq!(owned.pdf_scale_ratio, None, "{layout}");
            assert_eq!(owned.pdf_scale_source, Some("uncalibrated"), "{layout}");
            assert!(!owned.pdf_is_nts, "{layout}");
        }
    }
}
