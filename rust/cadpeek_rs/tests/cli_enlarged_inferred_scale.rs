#![cfg(feature = "cli")]
//! Regression test for enlargement `inferred_scale` precision (#1610).
#[path = "support/bounded_cli.rs"]
mod bounded_cli;

use acadrust::{
    entities::{Dimension, DimensionLinear, LwPolyline},
    types::{Vector2, Vector3},
    CadDocument, DxfWriter, EntityType,
};
use bounded_cli::{hermetic_tempdir, path_str, run_json};
use serde_json::Value;

fn write_enlarged_dxf(path: &std::path::Path, shown: &[&str]) {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4; // millimeters
    let mut frame = LwPolyline::from_points(vec![
        Vector2::new(0.0, 0.0),
        Vector2::new(1000.0, 0.0),
        Vector2::new(1000.0, 700.0),
        Vector2::new(0.0, 700.0),
    ]);
    frame.close();
    doc.add_entity(EntityType::LwPolyline(frame)).unwrap();

    // Inspect visits dimensions from top to bottom. Keep each span at 500.
    for (index, label) in shown.iter().enumerate() {
        let y = 100.0 + 175.0 * (shown.len() - 1 - index) as f64;
        let mut dim =
            DimensionLinear::horizontal(Vector3::new(100.0, y, 0.0), Vector3::new(600.0, y, 0.0));
        dim.definition_point = Vector3::new(100.0, y + 150.0, 0.0);
        dim.base.actual_measurement = 500.0;
        dim.base.text = (*label).to_string();
        doc.add_entity(EntityType::Dimension(Box::new(Dimension::Linear(dim))))
            .unwrap();
    }
    DxfWriter::new(&doc).write_to_file(path).unwrap();
}

#[test]
fn inspect_and_split_frames_preserve_enlarged_inferred_scale() {
    let ws = hermetic_tempdir();
    let cases: &[(&str, &[&str], f64)] = &[
        ("s05", &["0.5"], 0.001),
        ("s1", &["1"], 0.002),
        ("s15", &["1.5"], 0.003),
        ("s2", &["2"], 0.004),
        ("s25", &["2.5"], 0.005),
        ("s5", &["5"], 0.01),
        // Keep the 1:1 vote first. A split pair ties it, a grouped pair beats it.
        ("near", &["500", "60", "61.22"], 0.12),
        ("near_rev", &["500", "61.22", "60"], 0.12244),
        ("edge", &["500", "2", "1.96"], 0.004),
        ("edge_rev", &["500", "1.96", "2"], 0.00392),
        ("outside", &["500", "2", "1.959999"], 1.0),
        ("outside_rev", &["500", "1.959999", "2"], 1.0),
    ];
    for &(name, shown, expected) in cases {
        let dxf = ws.path().join(format!("{name}.dxf"));
        write_enlarged_dxf(&dxf, shown);
        let input = path_str(&dxf);
        let inspect = run_json(
            &["inspect", input, "--layout", "Model", "--json"],
            ws.path(),
            "inspect",
        )["inspect"]
            .clone();
        let got_inspect = inspect["frames"]["frames"][0]["inferred_scale"]
            .as_f64()
            .unwrap_or_else(|| {
                panic!(
                    "{name} inspect missing inferred_scale: {}",
                    inspect["frames"]
                )
            });
        assert!(
            (got_inspect - expected).abs() <= 1e-12,
            "{name} inspect: expected {expected}, got {got_inspect}"
        );

        let sheets = ws.path().join(format!("sheets_{name}"));
        let _render = run_json(
            &[
                "render",
                input,
                "--layout",
                "Model",
                "--split-frames",
                "--max-px",
                "450",
                "-o",
                path_str(&sheets),
                "--json",
            ],
            ws.path(),
            "render split-frames",
        );
        let manifest: Value = serde_json::from_slice(
            &std::fs::read(sheets.join("frames.json")).expect("frames.json"),
        )
        .expect("parse frames.json");
        let got_manifest = manifest["items"][0]["frame"]["inferred_scale"]
            .as_f64()
            .unwrap_or_else(|| panic!("{name} frames.json missing inferred_scale: {manifest}"));
        assert!(
            (got_manifest - expected).abs() <= 1e-12,
            "{name} frames.json: expected {expected}, got {got_manifest}"
        );
    }
}
