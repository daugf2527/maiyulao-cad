#![cfg(feature = "cli")]
//! Tapered polylines retain their complete outline if dash cutting fails (#1072).
#[path = "support/bounded_cli.rs"]
mod bounded_cli;

use acadrust::entities::{polyline::Vertex2D, LwPolyline, Point, Polyline2D};
use acadrust::tables::{LineType, LineTypeElement};
use acadrust::{CadDocument, DxfWriter, EntityType, Vector2, Vector3};
use bounded_cli::{hermetic_tempdir, path_str, run_json};
use std::path::Path;

fn write_drawing(path: &Path, turns: usize, length: f64) {
    let mut doc = CadDocument::new();
    let mut pattern = LineType::new("CUSTOM_WIDE");
    pattern.add_element(LineTypeElement::dash(length));
    pattern.add_element(LineTypeElement::space(length));
    doc.line_types.add(pattern).unwrap();
    // Fold the path so each dash remains resolvable at the output scale.
    let points = (0..=turns)
        .map(|i| Vector2::new((i % 2) as f64 * 1000., i as f64 * 8.))
        .collect();
    let mut lp = LwPolyline::from_points(points);
    lp.common.linetype = "CUSTOM_WIDE".into();
    for v in &mut lp.vertices {
        v.start_width = 2.;
        v.end_width = 5.;
    }
    doc.add_entity(EntityType::LwPolyline(lp)).unwrap();
    DxfWriter::new(&doc).write_to_file(path).unwrap();
}

#[test]
fn wide_dash_fallback_is_visible_in_each_render_format() {
    let ws = hermetic_tempdir();
    for (case, turns, length, expected) in [
        ("budget", 80, 2., Some("wide_dash_cut_budget")),
        (
            "unresolved",
            1,
            0.00001,
            Some("wide_dash_pattern_unresolved"),
        ),
        ("normal", 1, 2., None),
    ] {
        let input = ws.path().join(format!("{case}.dxf"));
        write_drawing(&input, turns, length);
        for ext in ["png", "svg", "pdf"] {
            let out = input.with_extension(ext);
            let result = run_json(
                &["render", path_str(&input), "-o", path_str(&out), "--json"],
                ws.path(),
                &format!("{case}-{ext}"),
            );
            let reasons = &result["degraded_reasons"];
            let wide: Vec<_> = reasons
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| r.as_str())
                .filter(|r| r.starts_with("wide_dash_"))
                .collect();
            assert_eq!(wide, expected.as_slice(), "{case}-{ext}: {reasons}");
            assert_eq!(
                result["degraded"],
                expected.is_some(),
                "{case}-{ext}: {reasons}"
            );
            assert!(out.metadata().unwrap().len() > 0);
        }
    }
}

#[test]
fn wide_dash_loss_reaches_tile_metadata() {
    let ws = hermetic_tempdir();
    let input = ws.path().join("tiles.dxf");
    write_drawing(&input, 1, 0.00001);
    for format in ["geojson", "png"] {
        let out = ws.path().join(format);
        let result = run_json(
            &[
                "render",
                path_str(&input),
                "--tiles",
                "--max-zoom",
                "1",
                "--format",
                format,
                "-o",
                path_str(&out),
                "--json",
            ],
            ws.path(),
            format,
        );
        let meta: serde_json::Value =
            serde_json::from_slice(&std::fs::read(out.join("tilemap.json")).unwrap()).unwrap();
        for report in [&result, &meta] {
            assert_eq!(report["degraded"], true, "{format}: {report}");
            assert_eq!(
                report["degraded_reasons"],
                serde_json::json!(["wide_dash_pattern_unresolved"])
            );
        }
    }
}

/// One 1000-unit line with a 12/8 pattern, in one of the three uniform width encodings.
fn write_uniform(path: &Path, encoding: &str, width: f64) {
    let mut doc = CadDocument::new();
    let mut pattern = LineType::new("WIDE_12_8");
    pattern.add_element(LineTypeElement::dash(12.));
    pattern.add_element(LineTypeElement::space(8.));
    doc.line_types.add(pattern).unwrap();
    let ends = [0., 1000.];
    let mut entity = match encoding {
        "constant" => {
            let mut lp = LwPolyline::from_points(ends.map(|x| Vector2::new(x, 0.)).to_vec());
            lp.constant_width = width;
            EntityType::LwPolyline(lp)
        }
        "vertex" => {
            let mut lp = LwPolyline::from_points(ends.map(|x| Vector2::new(x, 0.)).to_vec());
            lp.vertices[0].start_width = width;
            lp.vertices[0].end_width = width;
            EntityType::LwPolyline(lp)
        }
        _ => {
            let mut p = Polyline2D::new();
            for x in ends {
                let mut v = Vertex2D::new(Vector3::new(x, 0., 0.));
                v.start_width = width;
                v.end_width = width;
                p.vertices.push(v);
            }
            EntityType::Polyline2D(Box::new(p))
        }
    };
    entity.common_mut().linetype = "WIDE_12_8".into();
    doc.add_entity(entity).unwrap();
    // Fix the extents so every width is drawn at the same page scale.
    for (x, y) in [(-500., -1500.), (1500., 1500.)] {
        doc.add_entity(EntityType::Point(Point::from_coords(x, y, 0.))).unwrap();
    }
    DxfWriter::new(&doc).write_to_file(path).unwrap();
}

fn pdf_dash_arrays(path: &Path) -> Vec<Vec<f32>> {
    let parsed = lopdf::Document::load(path).unwrap();
    let page = parsed.get_pages()[&1];
    let ops = parsed.get_and_decode_page_content(page).unwrap();
    ops.operations
        .iter()
        .filter(|op| op.operator == "d")
        .filter_map(|op| op.operands.first()?.as_array().ok())
        .map(|arr| arr.iter().map(|v| v.as_float().unwrap()).collect::<Vec<f32>>())
        .filter(|arr| !arr.is_empty())
        .collect()
}

fn svg_dash_arrays(path: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(path).unwrap();
    text.split("stroke-dasharray=\"")
        .skip(1)
        .filter_map(|rest| rest.split('"').next().map(str::to_owned))
        .collect()
}

/// The page scale is the same in every case, so the dash pattern must not depend
/// on how the width is written or on how wide it is (#1046). A gap is judged
/// by the lineweight because a dashed pen has butt caps.
#[test]
fn uniform_wide_dashes_match_for_every_encoding_and_width() {
    let ws = hermetic_tempdir();
    let mut pdf = Vec::new();
    let mut svg = Vec::new();
    for encoding in ["constant", "vertex", "classic"] {
        for width in [5., 30., 300.] {
            let input = ws.path().join(format!("{encoding}_{width}.dxf"));
            write_uniform(&input, encoding, width);
            for ext in ["pdf", "svg"] {
                let out = input.with_extension(ext);
                let result = run_json(
                    &["render", path_str(&input), "-o", path_str(&out), "--json"],
                    ws.path(),
                    &format!("{encoding}-{width}-{ext}"),
                );
                assert_eq!(result["degraded"], false, "{encoding}-{width}-{ext}: {result}");
                if ext == "pdf" {
                    pdf.push((encoding, width, pdf_dash_arrays(&out)));
                } else {
                    svg.push((encoding, width, svg_dash_arrays(&out)));
                }
            }
        }
    }
    let (_, _, first) = &pdf[0];
    assert_eq!(first.len(), 1, "{pdf:?}");
    assert_eq!(first[0].len(), 2, "{pdf:?}");
    assert!((first[0][0] / first[0][1] - 1.5).abs() < 1e-3, "{pdf:?}");
    for (encoding, width, arrays) in &pdf {
        assert_eq!(arrays, first, "pdf {encoding} width {width}");
    }
    let (_, _, first) = &svg[0];
    assert_eq!(first.len(), 1, "{svg:?}");
    for (encoding, width, arrays) in &svg {
        assert_eq!(arrays, first, "svg {encoding} width {width}");
    }
}
