#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! The code from `decompile()` draws the hatches of the drawing again. One hatch can fill several
//! separate areas, and islands inside its holes, which `d.hatch` does not take as `holes`.

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use acadrust::{
    entities::{
        hatch::{
            BoundaryEdge, BoundaryPath, BoundaryPathFlags, HatchPattern, HatchStyleType,
            PolylineEdge,
        },
        Hatch, Line,
    },
    types::Vector2,
    CadDocument, DxfWriter, EntityType,
};
use serde_json::{json, Value};
use std::path::Path;

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

fn polygon(points: &[(f64, f64)]) -> BoundaryPath {
    let points = points.iter().map(|&(x, y)| Vector2::new(x, y)).collect();
    let mut path = BoundaryPath::with_flags(BoundaryPathFlags::POLYLINE);
    path.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(points, true)));
    path
}

fn square(x: f64, y: f64, size: f64) -> BoundaryPath {
    polygon(&[(x, y), (x + size, y), (x + size, y + size), (x, y + size)])
}

fn write_hatches(path: &Path, hatches: Vec<Vec<BoundaryPath>>) {
    let mut doc = CadDocument::new();
    doc.add_entity(EntityType::Line(Line::from_coords(0.0, -10.0, 0.0, 100.0, -10.0, 0.0)))
        .expect("add line");
    for loops in hatches {
        let mut hatch = Hatch::new();
        hatch.is_solid = true;
        hatch.style = HatchStyleType::Normal;
        hatch.pattern = HatchPattern::new("SOLID");
        for boundary in loops {
            hatch.add_path(boundary);
        }
        doc.add_entity(EntityType::Hatch(Box::new(hatch))).expect("add hatch");
    }
    DxfWriter::new(&doc).write_to_file(path).expect("write dxf");
}

fn eval(ws: &Path, script: &str) -> Value {
    let opts = CompilerEvalOpts {
        workspace: Some(ws.to_path_buf()),
        filename: "decompile_hatch.js".to_owned(),
        ..CompilerEvalOpts::default()
    };
    let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("{e}\n{script}"));
    out["result"].clone()
}

/// Role and area of every boundary loop, hatch by hatch. Sorted, because `query` lists the
/// hatches by position.
fn loops(file: &Path) -> Value {
    let args = ["query", path_str(file), "--layout", "Model", "--no-rotate", "--type", "HATCH"];
    let out = hermetic_cmd().args(args).args(["--include-points", "--json"]).output().expect("query");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let found: Value = serde_json::from_slice(&out.stdout).expect("JSON");
    let describe = |l: &Value| {
        format!("{} {:.0}", l["role"].as_str().expect("role"), l["area"].as_f64().expect("area"))
    };
    let mut hatches: Vec<Vec<String>> = found["entities"]
        .as_array()
        .expect("entities")
        .iter()
        .map(|row| row["hatch"]["boundary_loops"].as_array().expect("loops"))
        .map(|loops| loops.iter().map(describe).collect())
        .collect();
    hatches.sort();
    json!(hatches)
}

#[test]
fn hatches_with_separate_areas_and_islands_are_drawn_again() {
    let ws = hermetic_tempdir();
    let source = ws.path().join("areas.dxf");
    let repeated = [(400.0, 0.0), (400.0, 0.0), (450.0, 0.0), (450.0, 50.0), (400.0, 0.0)];
    write_hatches(
        &source,
        vec![
            vec![square(0.0, 0.0, 100.0), square(200.0, 0.0, 50.0)],
            vec![square(0.0, 200.0, 100.0), square(10.0, 210.0, 60.0), square(20.0, 220.0, 30.0)],
            // A point given twice in a row must not become an edge without a length.
            vec![square(300.0, 0.0, 40.0), polygon(&repeated)],
            vec![square(0.0, 400.0, 100.0), square(10.0, 410.0, 60.0)],
        ],
    );
    let got = eval(ws.path(), r#"return cad.open("areas.dxf").decompile();"#);
    assert_eq!(got["loss_report"]["skipped_count"], 0, "{}", got["loss_report"]);
    let code = got["code"].as_str().expect("code");
    let saved = eval(ws.path(), &format!("{code}\nreturn d.save(\"again.dxf\").ok;"));
    assert_eq!(saved, true);

    let before = loops(&source);
    let expected = json!([
        ["outer 10000", "disjoint 2500"],
        ["outer 10000", "hole 3600"],
        ["outer 10000", "hole 3600", "island 900"],
        ["outer 1600", "disjoint 1250"],
    ]);
    assert_eq!(before, expected);
    assert_eq!(loops(&ws.path().join("again.dxf")), before);

    // A hole inside its outline keeps the shorter form.
    let hatches: Vec<&Value> = got["entities"]
        .as_array()
        .expect("entities")
        .iter()
        .filter(|e| e["type"] == "hatch")
        .collect();
    assert!(hatches[..3].iter().all(|h| h["hole_edges"].is_array() && h["points"].is_null()));
    assert_eq!(hatches[3]["holes"][0].as_array().map(Vec::len), Some(4));
    assert!(hatches[3]["edges"].is_null());
}

#[test]
fn a_hatch_that_cannot_be_drawn_again_is_reported() {
    let ws = hermetic_tempdir();
    let round: Vec<(f64, f64)> = (0..5000)
        .map(|i| (f64::from(i) * std::f64::consts::TAU / 5000.0).sin_cos())
        .map(|(sin, cos)| (100.0 * cos, 100.0 * sin))
        .collect();
    // `d.hatch` takes at most 4096 vertices.
    let hatches = vec![vec![polygon(&round)], vec![square(200.0, 0.0, 50.0)]];
    write_hatches(&ws.path().join("large.dxf"), hatches);
    let got = eval(ws.path(), r#"return cad.open("large.dxf").decompile();"#);
    assert_eq!(got["loss_report"]["lossy"], true);
    assert_eq!(got["loss_report"]["skipped_by_type"], json!({ "Hatch(unsupported)": 1 }));
    let code = got["code"].as_str().expect("code");
    let saved = eval(ws.path(), &format!("{code}\nreturn d.save(\"again.dxf\").ok;"));
    assert_eq!(saved, true);
}
