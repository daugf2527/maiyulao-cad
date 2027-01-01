#![cfg(feature = "cli")]
//! Custom HATCH patterns with more than 64 families (landscape / vegetation .pat files ship
//! 69..232) must render every family through the shared PNG/SVG/PDF pattern generator (#1442).
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::Path;

#[path = "support/bounded_cli.rs"]
mod bounded_cli;
use bounded_cli::{hermetic_tempdir, path_str, run_json};

const SIDE: f64 = 8.0;

/// One square HATCH whose `n` horizontal families each put exactly one line inside it.
fn build(dir: &Path, n: usize) -> String {
    let lines: Vec<Value> = (0..n)
        .map(|i| {
            json!({
                "angle_deg": 0.0,
                "base": [0.0, (i as f64 + 0.5) * SIDE / n as f64],
                "offset": [0.0, SIDE],
                "dashes": [],
            })
        })
        .collect();
    let name = format!("families-{n}.dxf");
    let code = format!(
        "const w=new cad.Drawing({{units:'mm'}});\
         w.hatch([[0,0],[{SIDE},0],[{SIDE},{SIDE}],[0,{SIDE}]],{{pattern:'USER_MANY',pattern_lines:{}}});\
         return w.save({});",
        Value::Array(lines),
        json!(name),
    );
    let tag = format!("build-{n}");
    run_json(
        &["eval", "--workspace", path_str(dir), "--code", code.as_str(), "--json"],
        dir,
        &tag,
    );
    let out = dir.join(&name);
    assert!(out.is_file(), "{tag}: eval did not save {name}");
    path_str(&out).to_owned()
}

/// Distinct y of every horizontal `M x yH x` run in the SVG path data.
fn horizontal_rows(svg: &str) -> BTreeSet<String> {
    let mut rows = BTreeSet::new();
    for attr in svg.split(" d=\"").skip(1) {
        let data = attr.split('"').next().unwrap_or_default();
        for run in data.split('M').skip(1) {
            if let Some((start, _)) = run.split_once('H') {
                if let Some((_, y)) = start.trim().split_once(' ') {
                    rows.insert(y.trim().to_owned());
                }
            }
        }
    }
    rows
}

#[test]
fn every_custom_pattern_family_is_rendered_past_64() {
    let dir = hermetic_tempdir();
    let bbox = format!("-0.5,-0.5,{},{}", SIDE + 0.5, SIDE + 0.5);
    // 64 is the old silent cut-off and stays the control; 65 and 80 used to lose 1 and 16.
    for n in [64usize, 65, 80] {
        let input = build(dir.path(), n);
        for ext in ["png", "svg", "pdf"] {
            let output = dir.path().join(format!("families-{n}.{ext}"));
            let tag = format!("families-{n}.{ext}");
            let result = run_json(
                &[
                    "render", input.as_str(), "-o", path_str(&output), "--max-px", "1600", "--bbox",
                    bbox.as_str(), "--json",
                ],
                dir.path(),
                &tag,
            );
            assert!(output.metadata().unwrap().len() > 0, "{tag}");
            // Nothing is over any budget here, so nothing may be reported as degraded either.
            assert_eq!(result["degraded"], false, "{tag}: {result}");
            if ext == "svg" {
                let svg = std::fs::read_to_string(&output).unwrap();
                let rows = horizontal_rows(&svg);
                assert_eq!(rows.len(), n, "{tag}: {n} families must draw {n} lines, got {rows:?}");
            }
        }
    }
}
