#![cfg(feature = "cli")]
//! Files remain usable when rendering hits a path limit, with an explicit warning.
use acadrust::entities::hatch::{BoundaryEdge, BoundaryPath, BoundaryPathFlags, PolylineEdge};
use acadrust::entities::Hatch;
use acadrust::{CadDocument, DxfWriter, EntityType, Vector2};
use serde_json::json;

#[path = "support/bounded_cli.rs"]
mod bounded_cli;
use bounded_cli::{hermetic_tempdir, path_str, run_json};

fn square(i: usize) -> BoundaryPath {
    let x = (i % 64) as f64 * 2.;
    let y = (i / 64) as f64 * 2.;
    let points =
        [(x, y), (x + 1., y), (x + 1., y + 1.), (x, y + 1.)].map(|(u, v)| Vector2::new(u, v));
    let mut path = BoundaryPath::with_flags(BoundaryPathFlags::POLYLINE);
    path.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(
        points.to_vec(),
        true,
    )));
    path
}

#[test]
fn hatch_truncation_is_visible_in_all_render_formats() {
    let dir = hermetic_tempdir();
    for count in [2048, 2049] {
        let mut doc = CadDocument::new();
        let mut hatch = Hatch::solid();
        hatch.paths = (0..count).map(square).collect();
        doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
        let input = dir.path().join(format!("paths-{count}.dxf"));
        DxfWriter::new(&doc).write_to_file(&input).unwrap();
        for ext in ["png", "svg", "pdf"] {
            let output = input.with_extension(ext);
            let result = run_json(
                &[
                    "render",
                    path_str(&input),
                    "-o",
                    path_str(&output),
                    "--max-px",
                    "512",
                    "--json",
                ],
                dir.path(),
                ext,
            );
            assert!(output.metadata().unwrap().len() > 0);
            assert_eq!(result["degraded"], count > 2048, "{ext}: {result}");
            if count > 2048 {
                assert_eq!(
                    result["degraded_reasons"],
                    json!(["hatch_path_limit(1)"]),
                    "{ext}: {result}"
                );
            }
        }
    }
}
