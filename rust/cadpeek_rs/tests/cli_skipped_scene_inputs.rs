#![cfg(feature = "cli")]
//! A finite source can overflow scene bounds after bulge expansion.
use acadrust::{
    entities::{Line, LwPolyline, LwVertex},
    CadDocument, DxfWriter, EntityType, Vector2,
};
use serde_json::json;
use std::path::Path;

#[path = "support/bounded_cli.rs"]
mod bounded_cli;
use bounded_cli::{hermetic_tempdir, path_str, run_json};

fn write_scene(path: &Path, bulge: f64) {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;
    let line = Line::from_coords(0., 20., 0., 100., 20., 0.);
    doc.add_entity(EntityType::Line(line)).unwrap();
    let mut poly = LwPolyline::new();
    poly.is_closed = true;
    for (x, y) in [(0., 0.), (10., 0.), (10., 10.), (0., 10.)] {
        poly.vertices.push(LwVertex::new(Vector2::new(x, y)));
    }
    poly.vertices[1].bulge = bulge;
    doc.add_entity(EntityType::LwPolyline(poly)).unwrap();
    DxfWriter::new(&doc).write_to_file(path).unwrap();
}

#[test]
fn skipped_derived_geometry_degrades_quantities_and_queries() {
    let dir = hermetic_tempdir();
    let file = dir.path().join("scene.dxf");
    write_scene(&file, 1e15);
    let path = path_str(&file);
    for args in [
        vec!["measure", path, "--json"],
        vec!["measure", path, "--loops", "--json"],
        vec!["audit", path, "--json"],
        vec!["query", path, "--json"],
        vec!["query", path, "--layout", "all", "--json"],
        vec!["query", path, "--instances", "--json"],
    ] {
        let out = run_json(&args, dir.path(), args[0]);
        if args[0] == "measure" && args.len() == 3 {
            assert_eq!(out["invalid_entities_skipped"], 1);
            assert_eq!(out["total_linear_length"], 100.0);
        }
        assert_eq!(out["degraded"], true, "{args:?}");
        assert_eq!(
            out["degraded_reasons"],
            json!(["skipped_scene_inputs(1)"]),
            "{args:?}"
        );
        if args[0] != "query" {
            assert_eq!(out["loops_incomplete"], true, "{args:?}");
            assert_eq!(out["area_certainty"], "unavailable", "{args:?}");
            assert!(out["total_net_area"].is_null());
        }
        if args.contains(&"all") {
            let diagnostic = &out["layout_diagnostics"][0];
            assert_eq!(diagnostic["invalid_entities_skipped"], 1);
            assert_eq!(diagnostic["degraded_reasons"], out["degraded_reasons"]);
        }
    }
}

#[test]
fn retained_geometry_still_has_exact_area() {
    let dir = hermetic_tempdir();
    let file = dir.path().join("intact.dxf");
    write_scene(&file, 0.);
    let out = run_json(
        &["measure", path_str(&file), "--json"],
        dir.path(),
        "measure",
    );
    assert_eq!(out["invalid_entities_skipped"], 0);
    assert_eq!(out["degraded"], false);
    assert_eq!(out["area_certainty"], "exact");
    assert_eq!(out["total_net_area"], 100.0);
}
