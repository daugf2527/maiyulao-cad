#![cfg(feature = "cli")]
//! Tapered polylines retain their complete outline if dash cutting fails (#1072).
#[path = "support/bounded_cli.rs"]
mod bounded_cli;

use acadrust::entities::LwPolyline;
use acadrust::tables::{LineType, LineTypeElement};
use acadrust::{CadDocument, DxfWriter, EntityType, Vector2};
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
