//! A sheet calibrated by its exploded dimensions must be built exactly like the same sheet
//! imported with an explicit `--scale` of that ratio (issue #1721): the scale is resolved before
//! entities are materialized, never by rescaling paper-mm entities in place afterwards.

use super::tests::{build_book_pdf, pdf_from_objects};
use super::{
    load_pdf_as_cad_document_scoped, load_single_pdf_page_for_export_with_mode, PdfCurveMode,
    PdfLoadScope, PdfMaterialization, PdfScaleMode, PT_TO_MM,
};
use acadrust::{CadDocument, EntityType};

/// Two exploded `5000` dimensions drawn 50 mm long on paper (`1:100`), the sheet's only scale
/// evidence.
fn dimensions() -> String {
    let span = 50.0 / PT_TO_MM;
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
    format!("{}{}", dim(90.0), dim(140.0))
}

/// A filled wall `1.2 mm` x `50 mm` on paper: `120 mm` x `5000 mm` at `1:100`.
fn wall_pdf() -> Vec<u8> {
    let stream = format!(
        "0 0 0 rg 50 50 {:.4} {:.4} re f\n{}",
        50.0 / PT_TO_MM,
        1.2 / PT_TO_MM,
        dimensions()
    );
    build_book_pdf(&[(400., 300., stream.as_str())], false)
}

/// A rectangle filled with a one-line `TilingPattern` (10 pt step), plus the dimensions.
fn pattern_pdf() -> Vec<u8> {
    let tile = "0 0 0 RG 0.5 w 0 5 m 10 5 l S";
    let stream = format!(
        "q /Pattern cs /P1 scn 50 20 {:.4} 25 re f Q\n{}",
        50.0 / PT_TO_MM,
        dimensions()
    );
    pdf_from_objects(&[
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [4 0 R] /Count 1 >>".to_string(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Resources << /Font << /F1 3 0 R >> /Pattern << /P1 6 0 R >> >> /Contents 5 0 R >>".to_string(),
        format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()),
        format!(
            "<< /Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 10 10] /XStep 10 /YStep 10 /Resources << >> /Length {} >>\nstream\n{tile}\nendstream",
            tile.len()
        ),
    ])
}

/// What was built in `*Model_Space`, order-free, with the scale-dependent choices spelled out.
fn signature(doc: &CadDocument) -> Vec<String> {
    let ms = doc.header.model_space_block_handle;
    let mut sig: Vec<String> = doc
        .entities()
        .filter(|e| e.common().owner_handle == ms)
        .map(|e| match e {
            EntityType::Hatch(h) => format!("hatch solid={} pattern_scale={:.6}", h.is_solid, h.pattern_scale),
            EntityType::LwPolyline(lp) => {
                format!("lwpolyline width={:.3} vertices={}", lp.constant_width, lp.vertices.len())
            }
            EntityType::Line(_) => "line".to_string(),
            EntityType::Text(t) => format!("text h={:.3}", t.height),
            _ => "other".to_string(),
        })
        .collect();
    sig.sort();
    sig
}

fn export(path: &std::path::Path, mode: PdfScaleMode) -> super::PdfExportOutcome {
    load_single_pdf_page_for_export_with_mode(
        path,
        1,
        mode,
        PdfCurveMode::Native,
        PdfMaterialization::default(),
    )
    .unwrap()
}

fn assert_auto_matches_explicit(pdf: Vec<u8>) -> Vec<String> {
    crate::ensure_domain_hooks_registered();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sheet.pdf");
    std::fs::write(&path, pdf).unwrap();

    let explicit = export(&path, PdfScaleMode::Fixed(100.0));
    let expected = signature(&explicit.doc);
    let auto = export(&path, PdfScaleMode::Auto);
    assert_eq!(auto.scale_source, "dimension_consensus");
    assert_eq!(auto.scale_ratio, Some(100.0));
    assert_eq!(auto.coord_scale, 100.0);
    assert_eq!(auto.doc.header.insertion_units, 4);
    assert_eq!(signature(&auto.doc), expected, "import-pdf auto vs --scale 100");

    for (label, scope) in [("single page", PdfLoadScope::SinglePage(0)), ("all pages", PdfLoadScope::AllPages)] {
        let loaded = load_pdf_as_cad_document_scoped(&path, scope).unwrap();
        assert_eq!(loaded.scale_source, "dimension_consensus");
        assert_eq!(loaded.scale_ratio, Some(100.0));
        assert_eq!(signature(&loaded.doc), expected, "{label} load vs --scale 100");
    }
    expected
}

#[test]
fn dimension_calibrated_wall_stays_a_solid_hatch() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wall.pdf");
    std::fs::write(&path, wall_pdf()).unwrap();
    // In paper mm the 1.2 mm wall is a pen-width ribbon, so the fixture exercises that branch.
    let paper = signature(&export(&path, PdfScaleMode::Paper).doc);
    assert!(paper.iter().any(|s| s.starts_with("lwpolyline width=1.200")), "{paper:?}");

    let sig = assert_auto_matches_explicit(wall_pdf());
    assert!(
        !sig.iter().any(|s| s.starts_with("lwpolyline")),
        "a 120 mm wall must not become a wide polyline: {sig:?}"
    );
    let solids = |s: &[String]| s.iter().filter(|x| x.starts_with("hatch solid=true")).count();
    assert_eq!(solids(&sig), solids(&paper) + 1, "{sig:?}");
}

#[test]
fn dimension_calibrated_tiling_pattern_is_not_scaled_twice() {
    let sig = assert_auto_matches_explicit(pattern_pdf());
    let patterns: Vec<&String> = sig.iter().filter(|s| s.starts_with("hatch solid=false")).collect();
    assert_eq!(patterns.len(), 1, "{sig:?}");
    assert!(patterns[0].ends_with("pattern_scale=1.000000"), "{sig:?}");
}
